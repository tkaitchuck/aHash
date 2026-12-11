#[cfg(aes_hash)]
use crate::aes_hash::AHasher;
#[cfg(not(aes_hash))]
use crate::fallback_hash::AHasher;
use crate::operations::multiply_halves;
use core::hash::Hasher;

/// Do you need multipliers? Why yes, we have bespoke artisanal multipliers hewn for this very niche:
///
/// Our number have all the properties:
/// * Both are odd, so the lower 64 output is a bijection of the input.
/// * Both are at least `2^63` so it will always overflow .
/// * Neither shares a factor with the other or with `2^64 - 1`, so multiplication is also invertible modulo `2^64 - 1`.
/// * Both are prime
/// * `m * 2^64 - 1` is prime for both.
/// * Each is a multiplier of a full-period lag-1 multiply-with-carry generator (`2^64` has the largest order it can have: `m * 2^63 - 1`)
/// * They good lattices in 2 through 8 dimensions modulo `m * 2^63 - 1` and in `2^64`, and for `m^2` and `m^3`.
/// * One is 3 modulo 8 and the other 5. (Making them compatable MCGs)
/// * They differ in their leading hex digit, and have no byte repeats within either.
/// * They have 31 and 34 bits are set, and differ in 33.
/// * Given two values that differ in the same one or two bits multiplied by them, the result rarely change the products in the same way reguardless of how one is roated realtive to the other. (By this metric they are in the 99.9th precentile of pairs of numbers)
///
/// Within numbers that met the above criteria, they were further filtered on:
/// * Low bias in bit distribution resulting from a 2 bit differential
/// * Having a low half_sum
/// * Have a low "rotation leak" (regardless of order)
/// * Have strong performance on a 3-bit and 4-bit exhaustive differential test.
/// * Run through SMHasher tests with a weakened version of the algorithm to find where they fail in an elimination tournament
///
/// Final selection was based on metrics weighted by their statistical ability to predict the poor SMHasher scores of eliminated values
const MULTIPLES: [u64; 2] = [0x96B4_8C55_269C_A6B3, 0xD6A9_4B2C_CD55_6BA5];

/// The hasher for integers of at most 64 bits.
/// such as `u64`, `&i32` or `char`. The same with and without AES.
///
/// The value is multiplied twice, with different keys and multipliers,
/// without data dependency so the latency is that of a single multiply plus ancillary operations.
#[derive(Debug, Clone)]
pub(crate) struct AHasherInt {
    /// The first key, and then the hash so far.
    buffer: u64,
    /// The second key, and then the product it keyed.
    pad: u64,
    /// As built, for the values which are not integers.
    hasher: AHasher,
}

impl AHasherInt {
    /// Takes its keys from `hasher`, the generic hasher of the state.
    #[inline(always)]
    pub(crate) fn new(hasher: AHasher) -> Self {
        let [buffer, pad] = hasher.first_keys();
        AHasherInt { buffer, pad, hasher }
    }
}

impl Hasher for AHasherInt {
    #[inline]
    fn finish(&self) -> u64 {
        self.buffer
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut hasher = self.hasher.clone();
        hasher.write(bytes);
        self.write_u64(hasher.finish())
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.write_u64(u64::from(i))
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.write_u64(u64::from(i))
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.write_u64(u64::from(i))
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        let [low_0, high_0] = multiply_halves(i ^ self.buffer, MULTIPLES[0]);
        let [low_1, high_1] = multiply_halves(i ^ self.pad, MULTIPLES[1]);
        // Each half of one product is combined with the other half of the other product, not with its own.
        let a = high_0 ^ low_1;
        let b = high_1 ^ low_0;
        // Both are rotated, by different amounts, so a change that is the same in both can't cancel in the sum. Given the
        // amounts (and `a`) `b` is still uniform, so the sum is too. Changing the lowest bit of the value can leave both
        // high halves as they were, but it always changes `low_1`, so it changes `a`, which rotates `b`.
        self.buffer = a.rotate_left(high_1 as u32).wrapping_add(b.rotate_left(a as u32));
        // (Only for a write after this one: Otherwise the same write after different ones would have only one product
        // that differs.)
        self.pad = b;
    }

    #[inline]
    fn write_u128(&mut self, i: u128) {
        self.write_u64(i as u64);
        self.write_u64((i >> 64) as u64);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64)
    }
}

#[cfg(test)]
mod test {
    use super::*;

    const SAMPLES: u64 = 1 << 12;

    /// A random number for each `n`. (The finalizer of splitmix64.)
    fn random(n: u64) -> u64 {
        let n = n.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let n = (n ^ (n >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let n = (n ^ (n >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        n ^ (n >> 31)
    }

    fn hash(keys: [u64; 2], value: u64) -> u64 {
        let state = crate::RandomState::<u64>::from_raw_keys(keys[0], keys[1], 0, 0);
        let mut hasher = AHasherInt::new(AHasher::from_random_state(&state));
        hasher.write_u64(value);
        hasher.finish()
    }

    /// Asserts that each bit of the hash flips within `tolerance` of half of the time between the two hashes of each
    /// sample. (By chance one is off by more than 0.05 less than once in `10^9` bits.)
    fn assert_bits_flip(what: &str, tolerance: f64, hashes: impl Fn(u64) -> [u64; 2]) {
        let mut flips = [0_u64; 64];
        for n in 0..SAMPLES {
            let [a, b] = hashes(n);
            for (bit, count) in flips.iter_mut().enumerate() {
                *count += (a ^ b) >> bit & 1;
            }
        }
        for (bit, count) in flips.into_iter().enumerate() {
            let bias = (count as f64 / SAMPLES as f64 - 0.5).abs();
            assert!(bias < tolerance, "{}: bit {} of the hash has bias {}", what, bit, bias);
        }
    }

    #[test]
    fn test_avalanche_of_values() {
        type Input = (&'static str, fn(u64) -> u64);
        let inputs: [Input; 3] = [
            ("random", random),
            ("sequential", |n| n),
            ("high bits only", |n| n << (64 - SAMPLES.trailing_zeros())),
        ];
        for (what, input) in inputs {
            for bit in 0..64 {
                assert_bits_flip(&format!("{} values, bit {}", what, bit), 0.05, |n| {
                    let keys = [1 << 32, 2 << 32].map(random);
                    [hash(keys, input(n)), hash(keys, input(n) ^ (1 << bit))]
                });
            }
        }
    }

    /// Looser than for values: The keys have been expanded from what the user gave, so they need not avalanche here. (The
    /// lowest bit of the first key can leave both rotations as they were.)
    #[test]
    fn test_avalanche_of_keys() {
        for value in [0, 1, u64::MAX] {
            for bit in 0..64 {
                for key in 0..2 {
                    assert_bits_flip(&format!("value {}, key {}, bit {}", value, key, bit), 0.1, |n| {
                        let keys = [random(2 * n), random(2 * n + 1)];
                        let mut changed = keys;
                        changed[key] ^= 1 << bit;
                        [hash(keys, value), hash(changed, value)]
                    });
                }
            }
        }
    }

    /// Values that differ in two bits agree in the low bits of the hash, which pick the bucket in a table, about as
    /// rarely as random numbers.
    #[test]
    fn test_low_bits_of_close_values() {
        const LOW_BITS: u64 = (1 << 10) - 1;
        for first in 0..64 {
            for second in 0..first {
                let difference = 1 << first | 1 << second;
                let agree = (0..SAMPLES).filter(|&n| {
                    let keys = [random(2 * n), random(2 * n + 1)];
                    (hash(keys, 0) ^ hash(keys, difference)) & LOW_BITS == 0
                });
                let (count, expected) = (agree.count(), (SAMPLES / (LOW_BITS + 1)) as usize);
                assert!(
                    count < 8 * expected,
                    "bits {} and {}: {} of {}",
                    first,
                    second,
                    count,
                    SAMPLES
                );
            }
        }
    }
}
