//! Map lookups, and direct hashes, written the way a user of ahash writes them, for `check.py` to inspect in the built
//! binary.
//!
//! Every map type is used from several functions, so no function on the hashing path has a single caller. (LLVM
//! inlines a function with one caller whatever its size, which would hide a hash that is too big to inline.)
use std::hint::black_box;

macro_rules! sites {
    ($m:ident, $Map:ident, $K:ty, $Q:ty) => {
        pub mod $m {
            pub type M = $Map<$K, u32, ahash::RandomState<$K>>;
            use super::*;
            #[inline(never)]
            pub fn get(m: &M, k: &$Q) -> Option<u32> {
                m.get(k).copied()
            }
            #[inline(never)]
            pub fn get_or(m: &M, k: &$Q) -> u32 {
                m.get(k).copied().unwrap_or(7)
            }
            #[inline(never)]
            pub fn contains(m: &M, k: &$Q) -> bool {
                m.contains_key(k)
            }
            #[inline(never)]
            pub fn get_mut(m: &mut M, k: &$Q) -> bool {
                m.get_mut(k).map(|v| *v += 1).is_some()
            }
            #[inline(never)]
            pub fn insert(m: &mut M, k: $K, v: u32) -> Option<u32> {
                m.insert(k, v)
            }
            #[inline(never)]
            pub fn remove(m: &mut M, k: &$Q) -> Option<u32> {
                m.remove(k)
            }
            pub fn keep() {
                black_box((
                    get as fn(&M, &$Q) -> Option<u32>,
                    get_or as fn(&M, &$Q) -> u32,
                    contains as fn(&M, &$Q) -> bool,
                    get_mut as fn(&mut M, &$Q) -> bool,
                    insert as fn(&mut M, $K, u32) -> Option<u32>,
                    remove as fn(&mut M, &$Q) -> Option<u32>,
                ));
            }
        }
    };
}

use hashbrown::HashMap as Hb;
use std::collections::HashMap as Std;

sites!(std_u64, Std, u64, u64);
sites!(std_u32, Std, u32, u32);
sites!(std_pair, Std, (u64, u32), (u64, u32));
sites!(std_str, Std, String, str);
sites!(std_bytes, Std, Vec<u8>, [u8]);
sites!(std_str_u32, Std, (String, u32), (String, u32));
sites!(hb_u64, Hb, u64, u64);
sites!(hb_u32, Hb, u32, u32);
sites!(hb_pair, Hb, (u64, u32), (u64, u32));
sites!(hb_str, Hb, String, str);
sites!(hb_bytes, Hb, Vec<u8>, [u8]);
sites!(hb_str_u32, Hb, (String, u32), (String, u32));

/// Hashes made by application code calling `hash_one` itself, with no map around it.
pub mod direct {
    use ahash::RandomState;
    use std::hash::BuildHasher;
    use std::hint::black_box;

    // Each state's type parameter is the owned key type of the map it would be used for, as in the maps above: `str`
    // is hashed with `RandomState<String>`, and `[u8]` with `RandomState<Vec<u8>>`.
    #[inline(never)]
    pub fn hash_u64(s: &RandomState<u64>, k: &u64) -> u64 {
        s.hash_one(k)
    }
    #[inline(never)]
    pub fn hash_u32(s: &RandomState<u32>, k: &u32) -> u64 {
        s.hash_one(k)
    }
    #[inline(never)]
    pub fn hash_pair(s: &RandomState<(u64, u32)>, k: &(u64, u32)) -> u64 {
        s.hash_one(k)
    }
    #[inline(never)]
    pub fn hash_str(s: &RandomState<String>, k: &str) -> u64 {
        s.hash_one(k)
    }
    #[inline(never)]
    pub fn hash_bytes(s: &RandomState<Vec<u8>>, k: &[u8]) -> u64 {
        s.hash_one(k)
    }
    #[inline(never)]
    pub fn hash_str_u32(s: &RandomState<(String, u32)>, k: &(String, u32)) -> u64 {
        s.hash_one(k)
    }
    pub fn keep() {
        black_box((
            hash_u64 as fn(&RandomState<u64>, &u64) -> u64,
            hash_u32 as fn(&RandomState<u32>, &u32) -> u64,
            hash_pair as fn(&RandomState<(u64, u32)>, &(u64, u32)) -> u64,
            hash_str as fn(&RandomState<String>, &str) -> u64,
            hash_bytes as fn(&RandomState<Vec<u8>>, &[u8]) -> u64,
            hash_str_u32 as fn(&RandomState<(String, u32)>, &(String, u32)) -> u64,
        ));
    }
}

fn main() {
    // Taking every site's address keeps them all, so none is removed as unused.
    std_u64::keep();
    std_u32::keep();
    std_pair::keep();
    std_str::keep();
    std_bytes::keep();
    std_str_u32::keep();
    hb_u64::keep();
    hb_u32::keep();
    hb_pair::keep();
    hb_str::keep();
    hb_bytes::keep();
    hb_str_u32::keep();
    direct::keep();
}
