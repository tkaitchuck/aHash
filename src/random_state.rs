use core::hash::Hash;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

cfg_if::cfg_if! {
    if #[cfg(aes_hash)] {
        use crate::aes_hash::*;
    } else {
        use crate::fallback_hash::*;
    }
}
cfg_if::cfg_if! {
    if #[cfg(feature = "std")] {
        extern crate std as alloc;
    } else {
        extern crate alloc;
    }
}

#[cfg(not(feature = "atomic-polyfill"))]
use core::sync::atomic;
#[cfg(feature = "atomic-polyfill")]
use portable_atomic as atomic;

use crate::operations::folded_multiply;
#[cfg(atomic_cas)]
use alloc::boxed::Box;
use atomic::{AtomicUsize, Ordering};
use core::any::TypeId;
use core::fmt;
use core::hash::BuildHasher;
use core::hash::Hasher;
use core::marker::PhantomData;

pub(crate) const PI_U64X4: [u64; 4] = [
    0x243f_6a88_85a3_08d3,
    0x1319_8a2e_0370_7344,
    0xa409_3822_299f_31d0,
    0x082e_fa98_ec4e_6c89,
];

// Used by the AES finish, and by `new_with_keys` in tests.
#[cfg(any(aes_hash, test))]
pub(crate) const PI_U128X2: [u128; 2] = [
    0x1319_8a2e_0370_7344_243f_6a88_85a3_08d3,
    0x082e_fa98_ec4e_6c89_a409_3822_299f_31d0,
];

pub(crate) const PI2: [u64; 4] = [
    0x4528_21e6_38d0_1377,
    0xbe54_66cf_34e9_0c6c,
    0xc0ac_29b7_c97c_50dd,
    0x3f84_d5b5_b547_0917,
];

cfg_if::cfg_if! {
    if #[cfg(all(feature = "compile-time-rng", any(test, fuzzing)))] {
        #[inline]
        fn get_fixed_seeds() -> &'static [[u64; 4]; 2] {
            use const_random::const_random;

            const RAND: [[u64; 4]; 2] = [
                [
                    const_random!(u64),
                    const_random!(u64),
                    const_random!(u64),
                    const_random!(u64),
                ], [
                    const_random!(u64),
                    const_random!(u64),
                    const_random!(u64),
                    const_random!(u64),
                ]
            ];
            &RAND
        }
    } else if #[cfg(all(feature = "runtime-rng", not(fuzzing)))] {
        #[cfg(not(atomic_cas))]
        compile_error!("`runtime-rng` needs atomic compare-and-swap. On this target enable `atomic-polyfill`.");

        #[inline]
        fn get_fixed_seeds() -> &'static [[u64; 4]; 2] {
            use crate::convert::Convert;

            static SEEDS: crate::once::OnceLock<[[u64; 4]; 2]> = crate::once::OnceLock::new();

            SEEDS.get_or_init(|| {
                let mut result: [u8; 64] = [0; 64];
                getrandom::fill(&mut result).expect("getrandom::fill() failed.");
                result.convert()
            })
        }
    } else if #[cfg(feature = "compile-time-rng")] {
        #[inline]
        fn get_fixed_seeds() -> &'static [[u64; 4]; 2] {
            use const_random::const_random;

            const RAND: [[u64; 4]; 2] = [
                [
                    const_random!(u64),
                    const_random!(u64),
                    const_random!(u64),
                    const_random!(u64),
                ], [
                    const_random!(u64),
                    const_random!(u64),
                    const_random!(u64),
                    const_random!(u64),
                ]
            ];
            &RAND
        }
    } else {
        #[inline]
        fn get_fixed_seeds() -> &'static [[u64; 4]; 2] {
            &[PI_U64X4, PI2]
        }
    }
}

/// The source used by [RandomState::new]: set by [set_random_source], or the default once a [RandomState] is created.
#[cfg(atomic_cas)]
enum Source {
    // Boxed because the default source mixes in its own address, and the heap is randomized separately from the
    // static `PI_U64X4` that its counter starts from.
    Default(Box<DefaultRandomSource>),
    Custom(Box<dyn RandomSource + Send + Sync>),
}

#[cfg(atomic_cas)]
static RAND_SOURCE: crate::once::OnceLock<Source> = crate::once::OnceLock::new();

/// A supplier of Randomness used for different hashers.
/// See [set_random_source].
///
/// If [set_random_source] aHash will default to the best available source of randomness.
/// In order this is:
/// 1. OS provided random number generator (available if the `runtime-rng` flag is enabled which it is by default) - This should be very strong.
/// 2. Strong compile time random numbers used to permute a static "counter". (available if `compile-time-rng` is enabled.
///    __Enabling this is recommended if `runtime-rng` is not possible__)
/// 3. A static counter that adds the memory address of each [RandomState] created permuted with fixed constants.
///    (Similar to above but with fixed keys) - This is the weakest option. The strength of this heavily depends on whether or not ASLR is enabled.
///    (Rust enables ASLR by default)
pub trait RandomSource {
    fn gen_hasher_seed(&self) -> usize;
}

struct DefaultRandomSource {
    counter: AtomicUsize,
}

impl DefaultRandomSource {
    #[cfg(atomic_cas)]
    fn new() -> DefaultRandomSource {
        DefaultRandomSource {
            counter: AtomicUsize::new(&PI_U64X4 as *const _ as usize),
        }
    }

    #[cfg(not(atomic_cas))]
    const fn default() -> DefaultRandomSource {
        DefaultRandomSource {
            counter: AtomicUsize::new(PI_U64X4[3] as usize),
        }
    }
}

impl RandomSource for DefaultRandomSource {
    cfg_if::cfg_if! {
        if #[cfg(not(atomic_cas))] {
            fn gen_hasher_seed(&self) -> usize {
                // The load and store are not one operation, so a caller which preempts another can read the same
                // count. They run at different stack addresses, which mostly keeps their seeds apart.
                // (Not `black_box`, which needs a newer compiler than the minimum supported one.)
                let local = 0_u8;
                let stack = &local as *const u8 as usize;
                let previous = self.counter.load(Ordering::Relaxed);
                let new = previous.wrapping_add(stack | 1);
                self.counter.store(new, Ordering::Relaxed);
                new
            }
        } else {
            fn gen_hasher_seed(&self) -> usize {
                let stack = self as *const _ as usize;
                self.counter.fetch_add(stack | 1, Ordering::Relaxed)
            }
        }
    }
}

cfg_if::cfg_if! {
        if #[cfg(not(atomic_cas))] {
            #[inline]
            fn get_src() -> &'static dyn RandomSource {
                static RAND_SOURCE: DefaultRandomSource = DefaultRandomSource::default();
                &RAND_SOURCE
            }
        } else {
            /// Provides an optional way to manually supply a source of randomness for Hasher keys.
            ///
            /// The provided [RandomSource] will be used to be used as a source of randomness by [RandomState] to generate new states.
            /// If this method is not invoked the standard source of randomness is used as described in the Readme.
            ///
            /// The source of randomness can only be set once, and must be set before the first RandomState is created.
            /// If the source has already been specified `Err` is returned with a `bool` indicating if the set failed because
            /// method was previously invoked (true) or if the default source is already being used (false).
            ///
            /// This is not available on targets without atomic compare-and-swap, unless `atomic-polyfill` is enabled.
            pub fn set_random_source(source: impl RandomSource + Send + Sync + 'static) -> Result<(), bool> {
                RAND_SOURCE
                    .set(Source::Custom(Box::new(source)))
                    .map_err(|_| matches!(RAND_SOURCE.get(), Some(Source::Custom(_))))
            }

            #[inline]
            fn get_src() -> &'static dyn RandomSource {
                match RAND_SOURCE.get_or_init(|| Source::Default(Box::new(DefaultRandomSource::new()))) {
                    Source::Default(source) => source.as_ref(),
                    Source::Custom(source) => source.as_ref(),
                }
            }
        }
}

/// Provides a [Hasher] factory. This is typically used (e.g. by [HashMap]) to create
/// [AHasher]s in order to hash the keys of the map. See `build_hasher` below.
///
/// [Hasher]: std::hash::Hasher
/// [BuildHasher]: std::hash::BuildHasher
/// [HashMap]: std::collections::HashMap
///
/// # Type parameter
/// `RandomState<T>` takes the type of the items to be hashed, `T`.
/// This selects the algorithm that is used for hashing. The item passed to `hash_one` does
/// not have to be this exact type, but must hash similarly. For example:
/// * `T` can be `String` and any of `&str`, `Box<str>`, `Rc<str>` and `Arc<str>` etc. could be hashed.
/// * `T` could be `Vec<u8>` and any of  `&[u8]`, `Box<[u8]>`, `Rc<[u8]>` and `Arc<[u8]>` or their references could be passed.
///
/// Using `T` as a different type is useful for avoiding the need to declare lifetimes.
///
/// ```
/// use std::hash::BuildHasher;
/// use ahash::RandomState;
///
/// let state = RandomState::<String>::new();
/// let v1 = state.hash_one("foo");
/// let v2 = state.hash_one(&Box::new("foo"));
/// assert_eq!(v1, v2);
/// ```
///
/// If the value passed to the hasher does not hash similarly to `T`, the resulting hash may be
/// computed slower than a matching type, or be of lower quality. But it will not panic.
///
/// If you wish to hash items of heterogeneous types use `RandomState<()>`. This will use a generic
/// algorithm which will work well for any type.
/// ```
/// use std::hash::BuildHasher;
/// use ahash::RandomState;
///
/// let state = RandomState::<()>::new();
/// let foo_hash = state.hash_one("foo");
/// let num_hash = state.hash_one(1234);
/// ```
///
/// # Constructors
/// There are multiple constructors each is documented in more detail below:
///
/// | Constructor   | Dynamically random? | Seed |
/// |---------------|---------------------|------|
/// |`new`          | Each instance unique|_[RandomSource]_|
/// |`generate_with`| Each instance unique|`u64` x 4 + [RandomSource]|
/// |`with_seed`    | Fixed per process   |`u64` + static random number|
/// |`with_seeds`   | Fixed               |`u64` x 4|
///
#[cfg_attr(feature = "serde", derive(Deserialize, Serialize))]
#[cfg_attr(feature = "serde", serde(bound = ""))]
pub struct RandomState<T: ?Sized> {
    pub(crate) k0: u64,
    pub(crate) k1: u64,
    pub(crate) k2: u64,
    pub(crate) k3: u64,
    #[cfg_attr(feature = "serde", serde(skip))]
    _h: PhantomData<fn() -> T>,
}

/// Provides a Hasher factory similar to [RandomState] that uses less memory at the cost
/// of a slower `build_hasher` function. (Which is generally called once per item hashed)
/// In general [RandomState] should be preferred unless there is a need for reduced memory use.
#[cfg_attr(feature = "serde", derive(Deserialize, Serialize))]
#[cfg_attr(feature = "serde", serde(bound = ""))]
pub struct SmallState<T: ?Sized> {
    key: u64,
    #[cfg_attr(feature = "serde", serde(skip))]
    _h: PhantomData<fn() -> T>,
}

impl<T: ?Sized> Clone for RandomState<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self::from_raw_keys(self.k0, self.k1, self.k2, self.k3)
    }
}

impl<T: ?Sized> Clone for SmallState<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            key: self.key,
            _h: PhantomData,
        }
    }
}

impl<T: ?Sized> fmt::Debug for RandomState<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad("RandomState { .. }")
    }
}

impl<T: ?Sized> fmt::Debug for SmallState<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad("SmallState { .. }")
    }
}

impl<T: ?Sized> RandomState<T> {
    /// Create a new `RandomState` `BuildHasher` using random keys.
    ///
    /// Each instance will have a unique set of keys derived from [RandomSource].
    ///
    #[inline]
    pub fn new() -> RandomState<T> {
        let src = get_src();
        let fixed = get_fixed_seeds();
        Self::from_keys(&fixed[0], &fixed[1], src.gen_hasher_seed())
    }

    /// Create a new `RandomState` `BuildHasher` based on the provided seeds, but in such a way
    /// that each time it is called the resulting state will be different and of high quality.
    /// This allows fixed constant or poor quality seeds to be provided without the problem of different
    /// `BuildHasher`s being identical or weak.
    ///
    /// This is done via permuting the provided values with the value of a static counter and memory address.
    /// (This makes this method somewhat more expensive than `with_seeds` below which does not do this).
    ///
    /// The provided values (k0-k3) do not need to be of high quality but they should not all be the same value.
    #[inline]
    pub fn generate_with(k0: u64, k1: u64, k2: u64, k3: u64) -> RandomState<T> {
        let src = get_src();
        let fixed = get_fixed_seeds();
        RandomState::from_keys(&fixed[0], &[k0, k1, k2, k3], src.gen_hasher_seed())
    }

    fn from_keys(a: &[u64; 4], b: &[u64; 4], c: usize) -> RandomState<T> {
        let &[k0, k1, k2, k3] = a;
        let mut hasher = AHasher::from_random_state(&RandomState::<()>::from_raw_keys(k0, k1, k2, k3));
        hasher.write_usize(c);
        let mix = |l: u64, r: u64| {
            let mut h = hasher.clone();
            h.write_u64(l);
            h.write_u64(r);
            h.finish()
        };
        RandomState::from_raw_keys(mix(b[0], b[2]), mix(b[1], b[3]), mix(b[2], b[1]), mix(b[3], b[0]))
    }

    #[inline]
    pub(crate) const fn from_raw_keys(k0: u64, k1: u64, k2: u64, k3: u64) -> RandomState<T> {
        RandomState {
            k0,
            k1,
            k2,
            k3,
            _h: PhantomData,
        }
    }

    /// Internal. Used by Default.
    #[inline]
    pub(crate) fn with_fixed_keys() -> RandomState<T> {
        let [k0, k1, k2, k3] = get_fixed_seeds()[0];
        RandomState::from_raw_keys(k0, k1, k2, k3)
    }

    /// Build a `RandomState` from a single key. The provided key does not need to be of high quality,
    /// but all `RandomState`s created from the same key will produce identical hashers.
    /// (In contrast to `generate_with` above)
    ///
    /// This allows for explicitly setting the seed to be used.
    ///
    /// Note: This method does not require the provided seed to be strong.
    #[inline]
    pub fn with_seed(key: usize) -> RandomState<T> {
        let fixed = get_fixed_seeds();
        RandomState::from_keys(&fixed[0], &fixed[1], key)
    }

    /// Allows for explicitly setting the seeds to be used.
    /// All `RandomState`s created with the same set of keys will produce identical hashers.
    /// (In contrast to `generate_with` above)
    ///
    /// Note: If DOS resistance is desired one of these should be a decent quality random number.
    /// If 4 high quality random numbers are not cheaply available this method is robust against 0s being passed for
    /// one or more of the parameters or the same value being passed for more than one parameter.
    /// It is recommended to pass numbers in order from highest to lowest quality (if there is any difference).
    #[inline]
    pub const fn with_seeds(k0: u64, k1: u64, k2: u64, k3: u64) -> RandomState<T> {
        RandomState::from_raw_keys(k0 ^ PI2[0], k1 ^ PI2[1], k2 ^ PI2[2], k3 ^ PI2[3])
    }
}

impl<T: ?Sized> SmallState<T> {
    /// Create a new `SmallState` `BuildHasher` using random keys.
    ///
    /// Each instance will have a unique set of keys derived from [RandomSource].
    ///
    #[inline]
    pub fn new() -> SmallState<T> {
        let fixed = get_fixed_seeds();
        SmallState {
            key: Self::pre_mix_key(&fixed[0], get_src().gen_hasher_seed()),
            _h: PhantomData,
        }
    }

    /// Build a `SmallState` from a single key. The provided key does not need to be of high quality,
    /// but all `SmallState`s created from the same key will produce identical hashers.
    /// (In contrast to `new` above)
    ///
    /// This allows for explicitly setting the seed to be used.
    ///
    /// Note: This method does not require the provided seed to be strong.
    #[inline]
    pub fn with_seed(key: usize) -> SmallState<T> {
        let fixed = get_fixed_seeds();
        SmallState {
            key: Self::pre_mix_key(&fixed[0], key),
            _h: PhantomData,
        }
    }

    #[inline]
    fn pre_mix_key(a: &[u64; 4], c: usize) -> u64 {
        let &[k0, k1, _k2, _k3] = a;
        folded_multiply(k0 ^ c as u64, k1)
    }

    /// The state this stands for. It is rebuilt for every hasher, so it is derived with two multiplies rather than
    /// with [RandomState]'s mixing.
    #[inline]
    fn random_state(&self) -> RandomState<T> {
        let [a, b] = get_fixed_seeds();
        let c1 = folded_multiply(self.key, a[2]);
        let c2 = folded_multiply(self.key, a[3]);
        RandomState::from_raw_keys(
            (c1 ^ b[0]).wrapping_add(b[2]),
            (c1 ^ b[1]).wrapping_add(b[3]),
            (c2 ^ b[2]).wrapping_add(b[1]),
            (c2 ^ b[3]).wrapping_add(b[0]),
        )
    }
}

/// Creates an instance of RandomState using keys obtained from the random number generator.
/// Each instance created in this way will have a unique set of keys. (But the resulting instance
/// can be used to create many hashers each or which will have the same keys.)
///
/// This is the same as [RandomState::new()]
///
/// NOTE: For safety this trait impl is only available if either of the flags `runtime-rng` (on by default) or
/// `compile-time-rng` are enabled. This is to prevent weakly keyed maps from being accidentally created. Instead one of
/// constructors for [RandomState] must be used.
#[cfg(any(feature = "compile-time-rng", feature = "runtime-rng", feature = "no-rng"))]
impl<T: ?Sized> Default for RandomState<T> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

/// Creates an instance of SmallState using keys obtained from the random number generator.
/// Each instance created in this way will have a unique set of keys. (But the resulting instance
/// can be used to create many hashers each or which will have the same keys.)
///
/// This is the same as [SmallState::new()]
#[cfg(any(feature = "compile-time-rng", feature = "runtime-rng", feature = "no-rng"))]
impl<T: ?Sized> Default for SmallState<T> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<T: ?Sized> BuildHasher for RandomState<T> {
    type Hasher = AHasher;

    /// Constructs a new [AHasher] with keys based on this [RandomState] object.
    /// This means that two different [RandomState]s will generate
    /// [AHasher]s that will return different hashcodes, but [Hasher]s created from the same [BuildHasher]
    /// will generate the same hashes for the same input data.
    ///
    #[cfg_attr(
        feature = "std",
        doc = r##" # Examples
```
        use ahash::RandomState;
        use std::hash::{Hasher, BuildHasher};
    
        let build_hasher = RandomState::<u32>::new();
        let mut hasher_1 = build_hasher.build_hasher();
        let mut hasher_2 = build_hasher.build_hasher();

        hasher_1.write_u32(1234);
        hasher_2.write_u32(1234);

        assert_eq!(hasher_1.finish(), hasher_2.finish());
    
        let other_build_hasher = RandomState::<u32>::new();
        let mut different_hasher = other_build_hasher.build_hasher();
        different_hasher.write_u32(1234);
        assert_ne!(different_hasher.finish(), hasher_1.finish());
```
    "##
    )]
    /// [Hasher]: std::hash::Hasher
    /// [BuildHasher]: std::hash::BuildHasher
    /// [HashMap]: std::collections::HashMap
    #[inline]
    fn build_hasher(&self) -> AHasher {
        AHasher::from_random_state(self)
    }

    /// Calculates the hash of a single value. This provides a more convenient (and faster) way to obtain a hash:
    /// For example:
    #[cfg_attr(
        feature = "std",
        doc = r##" # Examples
```
    use std::hash::BuildHasher;
    use ahash::RandomState;

    let hash_builder = RandomState::<String>::new();
    let hash = hash_builder.hash_one("Some Data");
```
    "##
    )]
    /// This is similar to:
    #[cfg_attr(
        feature = "std",
        doc = r##" # Examples
```
    use std::hash::{BuildHasher, Hash, Hasher};
    use ahash::RandomState;

    let hash_builder = RandomState::<String>::new();
    let mut hasher = hash_builder.build_hasher();
    "Some Data".hash(&mut hasher);
    let hash = hasher.finish();
```
    "##
    )]
    /// `hash_one` picks the hashing algorithm based on `T`, as [RandomState] describes above.
    ///
    /// This is intended as a convenience for code which *consumes* hashes, such
    /// as the implementation of a hash table or in unit tests that check
    /// whether a custom [`Hash`] implementation behaves as expected.
    ///
    /// This must not be used in any code which *creates* hashes, such as in an
    /// implementation of [`Hash`].  The way to create a combined hash of
    /// multiple values is to call [`Hash::hash`] multiple times using the same
    /// [`Hasher`], not to call this method repeatedly and combine the results.
    #[inline(always)]
    fn hash_one<V: Hash>(&self, x: V) -> u64 {
        crate::specialize::hash_one(self, &x)
    }
}

impl<T: ?Sized> BuildHasher for SmallState<T> {
    type Hasher = AHasher;

    /// Constructs a new [AHasher] with keys based on this [SmallState] object.
    /// This means that two different [SmallState]s will generate
    /// [AHasher]s that will return different hashcodes, but [Hasher]s created from the same [BuildHasher]
    /// will generate the same hashes for the same input data.
    ///
    #[cfg_attr(
        feature = "std",
        doc = r##" # Examples
```
        use ahash::SmallState;
        use std::hash::{Hasher, BuildHasher};

        let build_hasher = SmallState::<u32>::new();
        let mut hasher_1 = build_hasher.build_hasher();
        let mut hasher_2 = build_hasher.build_hasher();

        hasher_1.write_u32(1234);
        hasher_2.write_u32(1234);

        assert_eq!(hasher_1.finish(), hasher_2.finish());

        let other_build_hasher = SmallState::<u32>::new();
        let mut different_hasher = other_build_hasher.build_hasher();
        different_hasher.write_u32(1234);
        assert_ne!(different_hasher.finish(), hasher_1.finish());
```
    "##
    )]
    /// [Hasher]: std::hash::Hasher
    /// [BuildHasher]: std::hash::BuildHasher
    /// [HashMap]: std::collections::HashMap
    #[inline(always)]
    fn build_hasher(&self) -> AHasher {
        AHasher::from_random_state(&self.random_state())
    }

    /// Calculates the hash of a single value. This provides a more convenient (and faster) way to obtain a hash:
    /// For example:
    #[cfg_attr(
        feature = "std",
        doc = r##" # Examples
```
    use std::hash::BuildHasher;
    use ahash::SmallState;

    let hash_builder = SmallState::<String>::new();
    let hash = hash_builder.hash_one("Some Data");
```
    "##
    )]
    /// This is similar to:
    #[cfg_attr(
        feature = "std",
        doc = r##" # Examples
```
    use std::hash::{BuildHasher, Hash, Hasher};
    use ahash::SmallState;

    let hash_builder = SmallState::<String>::new();
    let mut hasher = hash_builder.build_hasher();
    "Some Data".hash(&mut hasher);
    let hash = hasher.finish();
```
    "##
    )]
    /// `hash_one` picks the hashing algorithm based on `T`, as [RandomState] describes above.
    ///
    /// This is intended as a convenience for code which *consumes* hashes, such
    /// as the implementation of a hash table or in unit tests that check
    /// whether a custom [`Hash`] implementation behaves as expected.
    ///
    /// This must not be used in any code which *creates* hashes, such as in an
    /// implementation of [`Hash`].  The way to create a combined hash of
    /// multiple values is to call [`Hash::hash`] multiple times using the same
    /// [`Hasher`], not to call this method repeatedly and combine the results.
    #[inline(always)]
    fn hash_one<V: Hash>(&self, x: V) -> u64 {
        crate::specialize::hash_one(&self.random_state(), &x)
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_unique() {
        let a = RandomState::<()>::generate_with(1, 2, 3, 4);
        let b = RandomState::<()>::generate_with(1, 2, 3, 4);
        assert_ne!(a.build_hasher().finish(), b.build_hasher().finish());
    }

    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    #[test]
    fn test_set_random_source_detects_default() {
        struct TestSource;

        impl RandomSource for TestSource {
            fn gen_hasher_seed(&self) -> usize {
                0
            }
        }

        // Creating a RandomState initializes the default source. A later
        // setter must report false, meaning the default is already in use.
        RandomState::new();
        assert_eq!(set_random_source(TestSource), Err(false));
    }

    #[cfg(all(feature = "runtime-rng", not(all(feature = "compile-time-rng", test))))]
    #[test]
    fn test_not_pi() {
        assert_ne!(PI_U64X4, get_fixed_seeds()[0]);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn test_serialize() {
        let rs = RandomState::<u64>::new();

        let serialized = serde_json::to_string(&rs).expect("failed to serialize");
        let deserialized: RandomState<u64> = serde_json::from_str(&serialized).expect("failed to deserialize");

        assert_eq!(rs.k0, deserialized.k0);
        assert_eq!(rs.k1, deserialized.k1);
        assert_eq!(rs.k2, deserialized.k2);
        assert_eq!(rs.k3, deserialized.k3);
        assert_eq!(rs.hash_one(1234_u64), deserialized.hash_one(1234_u64));

        // The type parameter does not need to be serializable itself.
        struct NotSerializable;
        let rs = RandomState::<NotSerializable>::with_seeds(1, 2, 3, 4);
        let serialized = serde_json::to_string(&rs).expect("failed to serialize");
        let deserialized: RandomState<NotSerializable> =
            serde_json::from_str(&serialized).expect("failed to deserialize");
        assert_eq!(rs.k0, deserialized.k0);

        let ss = SmallState::<u64>::new();
        let serialized = serde_json::to_string(&ss).expect("failed to serialize");
        let deserialized: SmallState<u64> = serde_json::from_str(&serialized).expect("failed to deserialize");
        assert_eq!(ss.key, deserialized.key);
        assert_eq!(ss.hash_one(1234_u64), deserialized.hash_one(1234_u64));

        let ss = SmallState::<NotSerializable>::with_seed(42);
        let serialized = serde_json::to_string(&ss).expect("failed to serialize");
        let deserialized: SmallState<NotSerializable> =
            serde_json::from_str(&serialized).expect("failed to deserialize");
        assert_eq!(ss.key, deserialized.key);

        let ss = SmallState::<str>::with_seed(42);
        let serialized = serde_json::to_string(&ss).expect("failed to serialize");
        let deserialized: SmallState<str> = serde_json::from_str(&serialized).expect("failed to deserialize");
        assert_eq!(ss.hash_one("hello"), deserialized.hash_one("hello"));
    }

    #[cfg(atomic_cas)]
    #[test]
    fn set_random_source_fails_once_the_default_is_in_use() {
        struct Zero;
        impl RandomSource for Zero {
            fn gen_hasher_seed(&self) -> usize {
                0
            }
        }
        RandomState::<u64>::new();
        assert_eq!(set_random_source(Zero), Err(false));
    }

    #[cfg(all(feature = "compile-time-rng", any(not(feature = "runtime-rng"), test)))]
    #[test]
    fn test_not_pi_const() {
        assert_ne!(PI_U64X4, get_fixed_seeds()[0]);
    }

    #[cfg(all(not(feature = "runtime-rng"), not(feature = "compile-time-rng")))]
    #[test]
    fn test_pi() {
        assert_eq!(PI_U64X4, get_fixed_seeds()[0]);
    }

    #[test]
    fn test_with_seeds_const() {
        const _CONST_RANDOM_STATE: RandomState<String> = RandomState::with_seeds(17, 19, 21, 23);
    }

    #[test]
    fn test_state_bounds() {
        fn assert_traits<S: Clone + Send + Sync>() {}

        struct NotCloneOrSend(PhantomData<*const u8>);

        assert_traits::<RandomState<NotCloneOrSend>>();
        assert_traits::<RandomState<alloc::rc::Rc<str>>>();
        assert_traits::<RandomState<str>>();
        assert_traits::<RandomState<[u8]>>();

        assert_traits::<SmallState<NotCloneOrSend>>();
        assert_traits::<SmallState<alloc::rc::Rc<str>>>();
        assert_traits::<SmallState<str>>();
        assert_traits::<SmallState<[u8]>>();

        assert_eq!(core::mem::size_of::<RandomState<()>>(), 32);
        assert_eq!(core::mem::size_of::<SmallState<()>>(), 8);

        let rs = RandomState::<NotCloneOrSend>::with_seeds(1, 2, 3, 4);
        let rs_cloned = rs.clone();
        assert_eq!(rs.hash_one(42_u64), rs_cloned.hash_one(42_u64));

        let ss = SmallState::<NotCloneOrSend>::with_seed(7);
        let ss_cloned = ss.clone();
        assert_eq!(ss.hash_one(42_u64), ss_cloned.hash_one(42_u64));
    }

    #[test]
    fn test_small_state() {
        let a = SmallState::<()>::new();
        let b = SmallState::<()>::new();
        assert_ne!(a.hash_one(1234_u64), b.hash_one(1234_u64));

        let s1 = SmallState::<String>::with_seed(42);
        let s2 = SmallState::<String>::with_seed(42);
        let s3 = SmallState::<str>::with_seed(42);
        assert_eq!(s1.hash_one("hello"), s2.hash_one("hello"));
        assert_eq!(s1.hash_one("hello"), s3.hash_one("hello"));

        let mut h1 = s1.build_hasher();
        let mut h2 = s2.build_hasher();
        h1.write_u64(99);
        h2.write_u64(99);
        assert_eq!(h1.finish(), h2.finish());

        let other = SmallState::<String>::with_seed(43);
        assert_ne!(s1.hash_one("hello"), other.hash_one("hello"));
    }

    #[cfg(any(feature = "compile-time-rng", feature = "runtime-rng", feature = "no-rng"))]
    #[test]
    fn test_small_state_default() {
        let a = SmallState::<u64>::default();
        let b = SmallState::<u64>::default();
        assert_ne!(a.hash_one(1234_u64), b.hash_one(1234_u64));
    }
}
