//! Picks the hasher for [`RandomState::hash_one`] and [`RandomState::build_hasher`] from the type parameter of the
//! state, on stable Rust.
//!
//! The choice compares `TypeId`s, which are constants, so it folds away wherever it is inlined: Each caller is left
//! with only the hasher for its type.
//!
//! [`RandomState::hash_one`]: core::hash::BuildHasher::hash_one
//! [`RandomState::build_hasher`]: core::hash::BuildHasher::build_hasher

use crate::RandomState;
#[cfg(aes_hash)]
use crate::aes_hash::{AHasher as Core, AHasherBytes, AHasherStr};
#[cfg(not(aes_hash))]
use crate::fallback_hash::{AHasher as Core, AHasherBytes, AHasherStr};
use crate::int_hash::AHasherInt;
use core::any::TypeId;
use core::hash::{Hash, Hasher};
#[cfg(not(debug_assertions))]
use core::hint::assert_unchecked;
use core::marker::PhantomData;
use core::num::NonZero;

#[cfg(not(feature = "std"))]
extern crate alloc;
#[cfg(feature = "std")]
extern crate std as alloc;

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
#[cfg(target_has_atomic = "ptr")]
use alloc::sync::Arc;
use alloc::vec::Vec;

trait NonStaticAny {
    fn get_type_id(&self) -> TypeId
    where
        Self: 'static;
}

impl<T: ?Sized> NonStaticAny for PhantomData<T> {
    #[inline(always)]
    fn get_type_id(&self) -> TypeId
    where
        Self: 'static,
    {
        TypeId::of::<T>()
    }
}

/// The `TypeId` of `T` with its lifetimes erased, so `&'a str` has the id of `&'static str`.
#[inline(always)]
fn type_id_of<T: ?Sized>() -> TypeId {
    let phantom = PhantomData::<T>;
    let erased: &dyn NonStaticAny = &phantom;
    // SAFETY: Only the lifetime of the trait object changes. `TypeId` does not depend on lifetimes, and nothing but
    // the id is used.
    let erased: &(dyn NonStaticAny + 'static) = unsafe { core::mem::transmute(erased) };
    erased.get_type_id()
}

/// Whether `id` is that of `U` or `&U`.
#[inline(always)]
fn is<U: ?Sized + 'static>(id: TypeId) -> bool {
    // (Constants, so that without optimization each is not a call.)
    id == const { TypeId::of::<U>() } || id == const { TypeId::of::<&'static U>() }
}

/// Types whose `Hash` is that of `str`.
#[inline(always)]
fn is_string_like(id: TypeId) -> bool {
    #[cfg(target_has_atomic = "ptr")]
    if is::<Arc<str>>(id) || is::<Arc<String>>(id) {
        return true;
    }
    is::<str>(id) || is::<String>(id) || is::<&'static str>(id) || is::<Box<str>>(id) || is::<Rc<str>>(id)
}

/// Types whose `Hash` is that of `[u8]`.
#[inline(always)]
fn is_bytes_like(id: TypeId) -> bool {
    #[cfg(target_has_atomic = "ptr")]
    if is::<Arc<[u8]>>(id) {
        return true;
    }
    is::<[u8]>(id) || is::<Vec<u8>>(id) || is::<&'static [u8]>(id) || is::<Box<[u8]>>(id) || is::<Rc<[u8]>>(id)
}

/// Types whose `Hash` is that of an integer of at most 64 bits.
#[inline(always)]
fn is_integer_like(id: TypeId) -> bool {
    macro_rules! is_any {
        ($($integer:ty)*) => { $(is::<$integer>(id) || is::<NonZero<$integer>>(id))||* };
    }
    is_any!(u8 u16 u32 u64 usize i8 i16 i32 i64 isize) || is::<char>(id) || is::<bool>(id)
}

/// A keyed [Hasher] whose algorithm is the one [RandomState] picks for the key type `T`.
///
/// Where `T`'s `Hash` is that of `str`, `[u8]` or an integer, the hasher is made for such values: For any other value
/// it promises only not to panic. Every other `T`, including the default `()`, gets a hasher for values of any type.
/// (See [RandomState].)
///
/// [RandomState]`<T>::build_hasher` returns the hasher that [RandomState]`<T>::hash_one` uses, so hashing a value
/// through it gives the same hash. A clone continues from the same state, for hashing several values that start with
/// the same data.
///
/// ```
/// use ahash::RandomState;
/// use core::hash::{BuildHasher, Hash, Hasher};
///
/// let state = RandomState::<String>::with_seeds(1, 2, 3, 4);
/// let mut hasher = state.build_hasher();
/// "key".hash(&mut hasher);
/// assert_eq!(hasher.finish(), state.hash_one("key"));
/// ```
pub struct AHasher<T: ?Sized = ()> {
    /// Always the variant [build_hasher] picks for `T`.
    hasher: Kind,
    _type: PhantomData<fn() -> T>,
}

/// The hasher an [AHasher] is.
#[derive(Debug, Clone)]
enum Kind {
    Generic(Core),
    Str(AHasherStr),
    Bytes(AHasherBytes),
    Int(AHasherInt),
}

impl<T: ?Sized> AHasher<T> {
    /// Returns the hasher, telling the optimizer it is the variant [build_hasher] picks for `T`.
    #[inline(always)]
    fn hasher(&self) -> &Kind {
        // So that the match on the variant folds away even where `self` was not built inline. Not without
        // optimization: There the `TypeId`s would be compared on every call, which costs more than matching the tag.
        // (`test_build_hasher_picks_the_hasher_for_the_type` checks the variant instead.)
        #[cfg(not(debug_assertions))]
        {
            let id = type_id_of::<T>();
            // SAFETY: `hasher` is private, and set only by `build_hasher` (and `new_with_keys` for `()`), which pick
            // the variant by these same tests. (Each a positive fact: LLVM does little with the tag being *not* a
            // variant.)
            unsafe {
                if is_string_like(id) {
                    assert_unchecked(matches!(self.hasher, Kind::Str(_)))
                } else if is_bytes_like(id) {
                    assert_unchecked(matches!(self.hasher, Kind::Bytes(_)))
                } else if is_integer_like(id) {
                    assert_unchecked(matches!(self.hasher, Kind::Int(_)))
                } else {
                    assert_unchecked(matches!(self.hasher, Kind::Generic(_)))
                }
            }
        }
        &self.hasher
    }

    /// [Self::hasher], mutable.
    #[inline(always)]
    fn hasher_mut(&mut self) -> &mut Kind {
        self.hasher();
        &mut self.hasher
    }
}

/// Calls `$method` on the hasher that `$kind` is.
macro_rules! dispatch {
    ($kind:expr, $method:ident($($arg:expr),*)) => {
        match $kind {
            Kind::Generic(hasher) => hasher.$method($($arg),*),
            Kind::Str(hasher) => hasher.$method($($arg),*),
            Kind::Bytes(hasher) => hasher.$method($($arg),*),
            Kind::Int(hasher) => hasher.$method($($arg),*),
        }
    };
}

impl<T: ?Sized> Hasher for AHasher<T> {
    #[inline(always)]
    fn finish(&self) -> u64 {
        dispatch!(self.hasher(), finish())
    }

    #[inline(always)]
    fn write(&mut self, bytes: &[u8]) {
        dispatch!(self.hasher_mut(), write(bytes))
    }

    #[inline(always)]
    fn write_u8(&mut self, i: u8) {
        dispatch!(self.hasher_mut(), write_u8(i))
    }

    #[inline(always)]
    fn write_u16(&mut self, i: u16) {
        dispatch!(self.hasher_mut(), write_u16(i))
    }

    #[inline(always)]
    fn write_u32(&mut self, i: u32) {
        dispatch!(self.hasher_mut(), write_u32(i))
    }

    #[inline(always)]
    fn write_u64(&mut self, i: u64) {
        dispatch!(self.hasher_mut(), write_u64(i))
    }

    #[inline(always)]
    fn write_u128(&mut self, i: u128) {
        dispatch!(self.hasher_mut(), write_u128(i))
    }

    #[inline(always)]
    fn write_usize(&mut self, i: usize) {
        dispatch!(self.hasher_mut(), write_usize(i))
    }
}

// (By hand: Derived, they would require `T: Clone` and `T: Debug`.)
impl<T: ?Sized> Clone for AHasher<T> {
    #[inline(always)]
    fn clone(&self) -> Self {
        AHasher {
            hasher: self.hasher.clone(),
            _type: PhantomData,
        }
    }
}

impl<T: ?Sized> core::fmt::Debug for AHasher<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("AHasher").field(&self.hasher).finish()
    }
}

/// `RandomState::hash_one`: Returns the hash of `value` by the hasher [build_hasher] returns.
#[inline(always)]
pub(crate) fn hash_one<T: ?Sized, V: Hash + ?Sized>(state: &RandomState<T>, value: &V) -> u64 {
    let mut hasher = build_hasher(state);
    value.hash(&mut hasher);
    hasher.finish()
}

/// `RandomState::build_hasher`: Returns the [AHasher] for `T`, keyed by `state`.
#[inline(always)]
pub(crate) fn build_hasher<T: ?Sized>(state: &RandomState<T>) -> AHasher<T> {
    let core = Core::from_random_state(state);
    // (Once: Its cost is compile time, and speed without optimization.)
    let id = type_id_of::<T>();
    let hasher = if is_string_like(id) {
        Kind::Str(AHasherStr(core))
    } else if is_bytes_like(id) {
        Kind::Bytes(AHasherBytes::new(core))
    } else if is_integer_like(id) {
        Kind::Int(AHasherInt::new(core))
    } else {
        Kind::Generic(core)
    };
    AHasher {
        hasher,
        _type: PhantomData,
    }
}

/// Returns the hasher for values of any type, with `key1` and `key2` given to [Core::new_with_keys].
#[cfg(test)]
impl AHasher {
    pub(crate) fn new_with_keys(key1: u128, key2: u128) -> AHasher {
        AHasher {
            hasher: Kind::Generic(Core::new_with_keys(key1, key2)),
            _type: PhantomData,
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use alloc::borrow::ToOwned;
    use alloc::string::ToString;
    use core::hash::BuildHasher;

    /// A pointer from outside the standard library, whose `Hash` forwards.
    struct Pointer<T: ?Sized>(Box<T>);

    impl<T: Hash + ?Sized> Hash for Pointer<T> {
        fn hash<H: Hasher>(&self, state: &mut H) {
            (*self.0).hash(state)
        }
    }

    fn state<T: ?Sized>() -> RandomState<T> {
        RandomState::with_seeds(1, 2, 3, 4)
    }

    /// The hashes under one state of a string through every pointer to it.
    fn string_hashes<T: ?Sized>(state: &RandomState<T>, s: &str) -> [u64; 9] {
        let string = s.to_string();
        [
            state.hash_one(s),
            state.hash_one(&s),
            state.hash_one(&&s),
            state.hash_one(&string),
            state.hash_one(string.clone()),
            state.hash_one(Box::<str>::from(s)),
            state.hash_one(Rc::<str>::from(s)),
            state.hash_one(Pointer::<str>(s.into())),
            state.hash_one(Pointer(Box::new(string))),
        ]
    }

    fn bytes_hashes<T: ?Sized>(state: &RandomState<T>, b: &[u8]) -> [u64; 9] {
        let vec = b.to_owned();
        [
            state.hash_one(b),
            state.hash_one(&b),
            state.hash_one(&&b),
            state.hash_one(&vec),
            state.hash_one(vec.clone()),
            state.hash_one(Box::<[u8]>::from(b)),
            state.hash_one(Rc::<[u8]>::from(b)),
            state.hash_one(Pointer::<[u8]>(b.into())),
            state.hash_one(Pointer(Box::new(vec))),
        ]
    }

    /// A value hashes the same through any pointer to it, and under any state for its kind of key, so a map keyed
    /// by one can be searched with another.
    #[test]
    fn test_pointers_hash_alike() {
        for s in [
            "",
            "a",
            "test",
            "a string longer than sixteen bytes",
            &"long".repeat(50),
        ] {
            let expected = state::<String>().hash_one(s);
            let states = [
                string_hashes(&state::<str>(), s),
                string_hashes(&state::<String>(), s),
                string_hashes(&state::<&str>(), s),
                string_hashes(&state::<&String>(), s),
                string_hashes(&state::<Box<str>>(), s),
                string_hashes(&state::<Rc<str>>(), s),
                #[cfg(target_has_atomic = "ptr")]
                string_hashes(&state::<Arc<str>>(), s),
            ];
            for hashes in states {
                assert_eq!(hashes, [expected; 9], "{:?}", s);
            }
            let b = s.as_bytes();
            let expected = state::<Vec<u8>>().hash_one(b);
            let states = [
                bytes_hashes(&state::<[u8]>(), b),
                bytes_hashes(&state::<Vec<u8>>(), b),
                bytes_hashes(&state::<&[u8]>(), b),
                bytes_hashes(&state::<&Vec<u8>>(), b),
                bytes_hashes(&state::<Box<[u8]>>(), b),
                bytes_hashes(&state::<Rc<[u8]>>(), b),
                #[cfg(target_has_atomic = "ptr")]
                bytes_hashes(&state::<Arc<[u8]>>(), b),
            ];
            for hashes in states {
                assert_eq!(hashes, [expected; 9], "{:?}", s);
            }
        }
    }

    /// An integer hashes the same through any pointer to it, and under the state of a reference to one.
    #[test]
    fn test_integers_hash_alike() {
        macro_rules! check {
            ($($value:expr => $T:ty),* $(,)?) => { $({
                let value: $T = $value;
                let expected = state::<$T>().hash_one(value);
                let by_reference = state::<&$T>();
                assert_eq!(expected, state::<$T>().hash_one(&value));
                assert_eq!(expected, state::<$T>().hash_one(&&value));
                assert_eq!(expected, state::<$T>().hash_one(Box::new(value)));
                assert_eq!(expected, state::<$T>().hash_one(Pointer(Box::new(value))));
                assert_eq!(expected, by_reference.hash_one(value));
                assert_eq!(expected, by_reference.hash_one(&value));
            })* };
        }
        check!(
            7 => u8, 7 => u16, 7 => u32, 7 => u64, 7 => usize, -7 => i8, -7 => i16, -7 => i32, -7 => i64,
            -7 => isize, 'a' => char, true => bool, NonZero::new(7).unwrap() => NonZero<u64>,
            NonZero::new(-7).unwrap() => NonZero<i32>,
        );
        // `NonZero` is no different from what it holds.
        let number = NonZero::new(7_u64).unwrap();
        assert_eq!(state::<u64>().hash_one(7_u64), state::<NonZero<u64>>().hash_one(number));
    }

    /// `build_hasher` gives the hasher `hash_one` uses, so hashing through it gives the same hash.
    #[test]
    fn test_build_hasher_is_hash_one() {
        #[allow(clippy::manual_hash_one)] // What is tested.
        fn built<T: ?Sized, V: Hash>(state: &RandomState<T>, value: V) -> u64 {
            let mut hasher = state.build_hasher();
            value.hash(&mut hasher);
            hasher.finish()
        }
        assert_eq!(built(&state::<u64>(), 7_u64), state::<u64>().hash_one(7_u64));
        assert_eq!(built(&state::<char>(), 'a'), state::<char>().hash_one('a'));
        assert_eq!(
            built(&state::<(u64, u32)>(), (7_u64, 8_u32)),
            state::<(u64, u32)>().hash_one((7_u64, 8_u32))
        );
        for s in [
            "",
            "a",
            "test",
            "a string longer than sixteen bytes",
            &"long".repeat(50),
        ] {
            assert_eq!(built(&state::<String>(), s), state::<String>().hash_one(s), "{:?}", s);
            assert_eq!(built(&state::<&str>(), s), state::<&str>().hash_one(s), "{:?}", s);
            let b = s.as_bytes();
            assert_eq!(built(&state::<Vec<u8>>(), b), state::<Vec<u8>>().hash_one(b), "{:?}", s);
            assert_eq!(built(&state::<[u8]>(), b), state::<[u8]>().hash_one(b), "{:?}", s);
        }
    }

    /// `build_hasher` picks the variant for the key type that `AHasher::hasher` tells the optimizer it is.
    #[test]
    fn test_build_hasher_picks_the_hasher_for_the_type() {
        fn kind<T: ?Sized>() -> &'static str {
            match state::<T>().build_hasher().hasher {
                Kind::Generic(_) => "generic",
                Kind::Str(_) => "str",
                Kind::Bytes(_) => "bytes",
                Kind::Int(_) => "int",
            }
        }
        assert_eq!(
            [
                kind::<String>(),
                kind::<&str>(),
                kind::<str>(),
                kind::<Box<str>>(),
                kind::<&String>(),
                kind::<&&str>()
            ],
            ["str"; 6]
        );
        assert_eq!(
            [kind::<Vec<u8>>(), kind::<&[u8]>(), kind::<[u8]>(), kind::<Rc<[u8]>>()],
            ["bytes"; 4]
        );
        assert_eq!(
            [
                kind::<u64>(),
                kind::<&u32>(),
                kind::<i8>(),
                kind::<char>(),
                kind::<bool>(),
                kind::<NonZero<usize>>()
            ],
            ["int"; 6]
        );
        assert_eq!(
            [
                kind::<()>(),
                kind::<(u64, u32)>(),
                kind::<u128>(),
                kind::<Vec<u32>>(),
                kind::<Option<String>>()
            ],
            ["generic"; 5]
        );
    }

    #[test]
    fn test_non_static_type_param() {
        fn check<'a>(s: &'a str, b: &'a [u8]) -> (RandomState<&'a str>, RandomState<&'a [u8]>) {
            let str_state = RandomState::<&'a str>::with_seeds(1, 2, 3, 4);
            let bytes_state = RandomState::<&'a [u8]>::with_seeds(1, 2, 3, 4);
            assert_eq!(str_state.hash_one(s), state::<str>().hash_one(s));
            assert_eq!(bytes_state.hash_one(b), state::<[u8]>().hash_one(b));
            (str_state, bytes_state)
        }

        let owned = "hello world".to_string();
        let bytes = owned.as_bytes().to_vec();
        let (_str_state, _bytes_state) = check(&owned, &bytes);
        drop(owned);
        drop(bytes);
    }

    /// Asserts that the values all hash differently.
    fn assert_distinct<V: Hash, T: ?Sized>(state: &RandomState<T>, values: impl IntoIterator<Item = V>, what: &str) {
        let mut seen = std::collections::HashMap::new();
        for (i, value) in values.into_iter().enumerate() {
            if let Some(j) = seen.insert(state.hash_one(&value), i) {
                panic!("{}: values {} and {} collide", what, j, i);
            }
        }
    }

    /// Strings of up to 8 bytes that differ little: Every string of up to 5 bytes of `a` and `` ` `` (`a` with its low
    /// bit flipped), and `a` repeated up to 8 times.
    fn short_strings() -> Vec<String> {
        let mut strings: Vec<String> = (6..=8).map(|n| "a".repeat(n)).collect();
        for len in 0..=5 {
            for bits in 0..1_u32 << len {
                strings.push((0..len).map(|i| if bits >> i & 1 == 1 { '`' } else { 'a' }).collect());
            }
        }
        strings
    }

    /// Different keys of one type get distinct hashes, even where they are made of the same parts, in another order or
    /// split at another place.
    #[test]
    fn test_composite_keys_are_separated() {
        fn pairs<T: Clone>(parts: &[T]) -> Vec<(T, T)> {
            let pair = |a: &T| parts.iter().map(|b| (a.clone(), b.clone())).collect::<Vec<_>>();
            parts.iter().flat_map(pair).collect()
        }

        // Lengths on both sides of each at which the hashers change how they read: 8, 16, 32, 64 and 128 bytes.
        let lengths = [
            0, 1, 2, 3, 4, 5, 7, 8, 9, 12, 15, 16, 17, 24, 31, 32, 33, 63, 64, 65, 127, 128, 129, 200,
        ];

        let mut strings = short_strings();
        strings.extend(lengths.iter().filter(|&&n| n > 8).map(|&n| "a".repeat(n)));
        assert_distinct(&state::<(String, String)>(), pairs(&strings), "(String, String)");

        // Zeros, which could be mistaken for padding, and a value with every bit set.
        let mut bytes: Vec<Vec<u8>> = strings.into_iter().map(String::into_bytes).collect();
        // (`strings` has the empty one.)
        for &n in lengths.iter().filter(|&&n| n > 0) {
            bytes.extend([vec![0; n], vec![0xff; n]]);
        }
        assert_distinct(&state::<(Vec<u8>, Vec<u8>)>(), pairs(&bytes), "(Vec<u8>, Vec<u8>)");

        let mut words: Vec<Vec<u32>> = (0..=40).map(|n| vec![0; n]).collect();
        words.extend((1..=40).map(|n| vec![1; n]));
        words.extend((1..=40).map(|n| (1..=n).collect()));
        // (`[1]` is in both of the last two.)
        words.sort();
        words.dedup();
        assert_distinct(&state::<(Vec<u32>, Vec<u32>)>(), pairs(&words), "(Vec<u32>, Vec<u32>)");

        // Every list of up to 4 parts, empty ones included: `[]`, `[[]]` and `[[], []]` are different keys.
        let parts: [Vec<u32>; 5] = [vec![], vec![0], vec![1], vec![0, 0], vec![0, 1]];
        let mut nested: Vec<Vec<Vec<u32>>> = vec![vec![]];
        let mut longest = nested.clone();
        for _ in 0..4 {
            longest = longest
                .iter()
                .flat_map(|list| {
                    parts
                        .iter()
                        .map(move |part| [&list[..], std::slice::from_ref(part)].concat())
                })
                .collect();
            nested.extend(longest.iter().cloned());
        }
        assert_distinct(&state::<Vec<Vec<u32>>>(), nested, "Vec<Vec<u32>>");
    }

    /// A `Hash` which writes a `usize` only if there is one, and its bytes without their length.
    struct MaybeSized {
        size: Option<usize>,
        data: Vec<u8>,
    }

    impl Hash for MaybeSized {
        fn hash<H: Hasher>(&self, state: &mut H) {
            if let Some(size) = self.size {
                state.write_usize(size);
            }
            state.write(&self.data);
        }
    }

    /// Values that do not hash the same as the type of the state still get distinct hashes. (Not a promise:
    /// [RandomState] makes none for them but that they do not panic.)
    #[test]
    fn test_other_values_are_separated() {
        let strings = state::<String>();
        let text = "a string of some length, to be split";
        assert_distinct(&strings, (0..1000_u64).map(|n| ("a", n)), "(str, u64)");
        assert_distinct(&strings, (0..1000_usize).map(|n| (n, "a")), "(usize, str)");
        // (All but 0xff, which ends a `str`.)
        assert_distinct(&strings, (0..0xff_u8).map(|n| ("a", n)), "(str, u8)");
        assert_distinct(
            &strings,
            (0..=text.len()).map(|i| [text[..i].to_string(), text[i..].to_string()]),
            "splits of a string",
        );
        // Values of several short strings: Their order and their lengths count, not only the total length.
        let short = short_strings();
        let pairs = || short.iter().flat_map(|a| short.iter().map(move |b| (a, b)));
        assert_distinct(&strings, pairs(), "pairs of short strings");
        let bytes = state::<Vec<u8>>();
        assert_distinct(
            &bytes,
            pairs().map(|(a, b)| (a.as_bytes(), b.as_bytes())),
            "pairs of short byte slices",
        );
        assert_distinct(&bytes, (0..200_u32).map(|n| (0..n).collect::<Vec<u32>>()), "[u32]");
        assert_distinct(&bytes, (0..=255_u8).map(|n| (b"some bytes", n)), "(bytes, u8)");
        // `usize`s that are not lengths, and text that comes without one.
        let sizes = || (0..40_usize).chain([1 << 20, usize::MAX]);
        let size_pairs = || sizes().flat_map(|a| sizes().map(move |b| (a, b)));
        assert_distinct(&bytes, size_pairs(), "(usize, usize)");
        assert_distinct(&bytes, size_pairs().map(|(a, b)| (a, 7_u64, b)), "(usize, u64, usize)");
        let repeated = || (0..40).map(|n| "a".repeat(n));
        assert_distinct(&bytes, repeated(), "repeated text");
        assert_distinct(
            &bytes,
            sizes().flat_map(|n| repeated().map(move |s| (n, s))),
            "(usize, str)",
        );
        assert_distinct(
            &bytes,
            repeated().flat_map(|a| repeated().map(move |b| [a.clone(), b])),
            "[str; 2]",
        );
        // A `usize` which happens to be the length of what follows it is still a value.
        let sized = |n: usize, with: bool| MaybeSized {
            size: with.then_some(n),
            data: vec![b'a'; n],
        };
        assert_distinct(
            &bytes,
            (0..40).flat_map(|n| [sized(n, false), sized(n, true)]),
            "MaybeSized",
        );
        let texts = ["", "a", "a\0\0\0", "aa\0\0"];
        assert_distinct(
            &bytes,
            sizes()
                .flat_map(|n| texts.map(|t| [None, Some(0_usize), Some(1)].map(|o| (n, t, o))))
                .flatten(),
            "(usize, str, Option<usize>)",
        );
        assert_distinct(&bytes, (0..1000_u64).map(|n| (n, b"a")), "(u64, bytes)");
        assert_distinct(
            &bytes,
            (0..=text.len()).map(|i| [text.as_bytes()[..i].to_vec(), text.as_bytes()[i..].to_vec()]),
            "splits of bytes",
        );
    }
}
