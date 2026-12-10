//! `set_random_source` is process global, so it is tested in its own binary where nothing has created a `RandomState`.
#![cfg(feature = "std")]

use ahash::RandomState;
use ahash::random_state::{RandomSource, set_random_source};
use std::hash::BuildHasher;

struct Constant;

impl RandomSource for Constant {
    fn gen_hasher_seed(&self) -> usize {
        42
    }
}

#[test]
fn set_random_source_is_used_and_can_only_be_set_once() {
    assert_eq!(set_random_source(Constant), Ok(()));
    // A second call reports that a custom source was already set.
    assert_eq!(set_random_source(Constant), Err(true));
    // With a constant source, every new state has the same keys.
    let (a, b) = (RandomState::<u64>::new(), RandomState::<u64>::new());
    assert_eq!(a.hash_one(1_u64), b.hash_one(1_u64));
}
