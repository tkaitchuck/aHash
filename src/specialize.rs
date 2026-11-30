//! Picks the hasher for [RandomState::hash_one] from the type parameter of the state, on stable Rust.
//!
//! The choice compares `TypeId`s, which are constants, so it folds away wherever `hash_one` is inlined: Each caller
//! is left with only the hasher for its type.

use crate::RandomState;
#[cfg(aes_hash)]
use crate::aes_hash::{AHasherBytes, AHasherStr};
#[cfg(not(aes_hash))]
use crate::fallback_hash::{AHasherBytes, AHasherStr};
use core::any::TypeId;
use core::hash::{BuildHasher, Hash, Hasher};
use core::marker::PhantomData;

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

/// Whether `T` is `U` or `&U`, ignoring lifetimes.
#[inline(always)]
fn is<T: ?Sized, U: ?Sized + 'static>() -> bool {
    type_id_of::<T>() == TypeId::of::<U>() || type_id_of::<T>() == TypeId::of::<&'static U>()
}

/// Types whose `Hash` is that of `str`.
#[inline(always)]
fn is_string_like<T: ?Sized>() -> bool {
    #[cfg(target_has_atomic = "ptr")]
    if is::<T, Arc<str>>() {
        return true;
    }
    is::<T, str>() || is::<T, String>() || is::<T, &'static str>() || is::<T, Box<str>>() || is::<T, Rc<str>>()
}

/// Types whose `Hash` is that of `[u8]`.
#[inline(always)]
fn is_bytes_like<T: ?Sized>() -> bool {
    #[cfg(target_has_atomic = "ptr")]
    if is::<T, Arc<[u8]>>() {
        return true;
    }
    is::<T, [u8]>() || is::<T, Vec<u8>>() || is::<T, &'static [u8]>() || is::<T, Box<[u8]>>() || is::<T, Rc<[u8]>>()
}

// Not `state.hash_one(value)`: `RandomState::hash_one` dispatches here, so that would recurse.
#[allow(clippy::manual_hash_one)]
#[inline(always)]
fn hash_generic<T: ?Sized, V: Hash + ?Sized>(state: &RandomState<T>, value: &V) -> u64 {
    let mut hasher = state.build_hasher();
    value.hash(&mut hasher);
    hasher.finish()
}

/// [RandomState::hash_one], with the hasher for `T`.
#[inline(always)]
pub(crate) fn hash_one<T: ?Sized, V: Hash + ?Sized>(state: &RandomState<T>, value: &V) -> u64 {
    if is_string_like::<T>() {
        state.hash_as_str(value)
    } else if is_bytes_like::<T>() {
        state.hash_as_bytes(value)
    } else {
        hash_generic(state, value)
    }
}

impl<T: ?Sized> RandomState<T> {
    #[inline(always)]
    fn hash_as_str<V: Hash + ?Sized>(&self, value: &V) -> u64 {
        let mut hasher = AHasherStr(self.build_hasher());
        value.hash(&mut hasher);
        hasher.finish()
    }

    #[inline(always)]
    fn hash_as_bytes<V: Hash + ?Sized>(&self, value: &V) -> u64 {
        let mut hasher = AHasherBytes::new(self.build_hasher());
        value.hash(&mut hasher);
        hasher.finish()
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use alloc::borrow::ToOwned;
    use alloc::string::ToString;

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
