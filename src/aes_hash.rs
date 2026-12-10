use crate::RandomState;
use crate::convert::*;
use crate::operations::*;
use crate::random_state::PI_U128X2;
use core::hash::Hasher;

/// A `Hasher` for hashing an arbitrary stream of bytes.
///
/// Instances of [`AHasher`] represent state that is updated while hashing data.
///
/// Each method updates the internal state based on the new data provided. Once
/// all of the data has been provided, the resulting hash can be obtained by calling
/// `finish()`
///
/// [Clone] is also provided in case you wish to calculate hashes for two different items that
/// start with the same data.
///
#[derive(Debug, Clone)]
pub struct AHasher {
    /// A second copy of what `chain` last received, combined with `sum`.
    echo: u128,
    /// Collects what has passed through `echo`, so it never holds a value as supplied. Starts as the sum of the
    /// keys: their xor would make `with_seeds(s, s, s, s)` independent of `s`.
    sum: u128,
    /// Takes each value as it arrives.
    chain: u128,
    /// The lengths of the `write`s (see [Self::add_length]). Kept out of the vector state until `finish`, so a
    /// `write`'s rounds do not wait on its length.
    lengths: u64,
}

impl AHasher {
    /// Creates a new hasher keyed to the provided keys.
    ///
    /// Normally hashers are created via `AHasher::default()` for fixed keys or `RandomState::<T>::new()` for randomly
    /// generated keys and `RandomState::<T>::with_seeds(k0, k1, k2, k3)` for seeds that are set and can be reused. All of these work at
    /// map creation time (and hence don't have any overhead on a per-item basis).
    ///
    /// This method directly creates the hasher instance and performs no transformation on the provided seeds. This may
    /// be useful where a HashBuilder is not desired, such as for testing purposes.
    ///
    /// # Example
    ///
    /// ```no_build
    /// use std::hash::Hasher;
    /// use ahash::AHasher;
    ///
    /// let mut hasher = AHasher::new_with_keys(1234, 5678);
    ///
    /// hasher.write_u32(1989);
    /// hasher.write_u8(11);
    /// hasher.write_u8(9);
    /// hasher.write(b"Huh?");
    ///
    /// println!("Hash is {:x}!", hasher.finish());
    /// ```
    #[inline]
    #[cfg(test)]
    pub(crate) fn new_with_keys(key1: u128, key2: u128) -> Self {
        let key1 = key1 ^ PI_U128X2[0];
        let key2 = key2 ^ PI_U128X2[1];
        Self {
            echo: key1,
            sum: add_by_64s(key1, key2),
            chain: key2,
            lengths: (key1 >> 64) as u64,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_with_keys(key1: u128, key2: u128) -> Self {
        Self {
            echo: key1,
            sum: add_by_64s(key1, key2),
            chain: key2,
            lengths: (key1 >> 64) as u64,
        }
    }

    #[inline(always)]
    pub(crate) fn from_random_state<T: ?Sized>(rand_state: &RandomState<T>) -> Self {
        let key1 = [rand_state.k0, rand_state.k1].convert();
        let key2 = [rand_state.k2, rand_state.k3].convert();
        Self {
            echo: key1,
            sum: add_by_64s(key1, key2),
            chain: key2,
            lengths: rand_state.k1,
        }
    }

    /// `k0` and `k1` of the state this was built from. (Only until the first write.)
    #[inline(always)]
    pub(crate) fn first_keys(&self) -> [u64; 2] {
        self.echo.convert()
    }

    /// The length step of `write`. A slice hashes as its length and then its contents, so the length is kept apart
    /// from the values, where it could cancel a copy of itself. The update must be keyed and nonlinear: With a linear
    /// one, such as `(lengths + length) * MULTIPLE`, small length differences can cancel for every key, and strings
    /// of one repeated byte (whose blocks within a path do not depend on the length) then collide.
    #[inline(always)]
    pub(crate) fn add_length(&mut self, length: usize) {
        self.add_length_by(length, MULTIPLE)
    }

    /// [Self::add_length] with the multiplier given.
    #[inline(always)]
    fn add_length_by(&mut self, length: usize, multiple: u64) {
        self.lengths = folded_multiply(self.lengths ^ length as u64, multiple);
    }

    /// The data step of `write`: The bytes, whose length [Self::add_length] has taken.
    #[inline(always)]
    pub(crate) fn write_data(&mut self, data: &[u8]) {
        // 17 to 128 bytes share one path, which keeps `write` small enough to inline.
        if data.len() <= 8 {
            self.hash_in(read_small(data).convert());
        } else if data.len() <= 16 {
            let value: [u64; 2] = [data.read_u64().0, data.read_last_u64()];
            self.hash_in(value.convert());
        } else if data.len() <= 128 {
            // Up to 32 bytes, the second value is the last 16.
            self.hash_in_first_2(data.read_u128().0, data[..data.len().min(32)].read_last_u128());
            if data.len() > 32 {
                if data.len() > 64 {
                    let (middle, _) = data[32..].read_u128x2();
                    let (before_last, _) = data[data.len() - 64..].read_u128x2();
                    self.hash_in_2(middle[0], middle[1]);
                    self.hash_in_2(before_last[0], before_last[1]);
                }
                let last = data.read_last_u128x2();
                self.hash_in_2(last[0], last[1]);
            }
        } else {
            self.hash_in_long(data);
        }
    }

    /// Adds one value. Every state gets a round: the value goes into `chain`, the new `chain` into `echo`, the old
    /// `echo` into `sum`. A difference in a value is then in two states, one of which the input cannot reach, so
    /// the next value alone cannot cancel it.
    #[inline(always)]
    fn hash_in(&mut self, new_value: u128) {
        let (echo, sum, chain) = (self.echo, self.sum, self.chain);
        // The value is usually ready last, so the rounds do not wait for it.
        self.chain = aesenc_late(chain, new_value);
        self.echo = aesenc_late(sum, self.chain);
        self.sum = aesenc(echo, sum);
    }

    /// [Self::hash_in] twice, for the first values of a `write`, which are usually ready after the state.
    #[inline(always)]
    fn hash_in_first_2(&mut self, v1: u128, v2: u128) {
        let (echo, sum, chain) = (self.echo, self.sum, self.chain);
        let chain1 = aesenc_late(chain, v1);
        let echo1 = aesenc_late(sum, chain1);
        let sum1 = aesenc(echo, sum);
        self.chain = aesenc(chain1, v2);
        self.echo = aesenc_late(sum1, self.chain);
        self.sum = aesenc(echo1, sum1);
    }

    /// [Self::hash_in] twice, for values after the first of a `write`. Here the rounds wait on the state, not the
    /// values, so the keys need not be applied late.
    #[inline(always)]
    fn hash_in_2(&mut self, v1: u128, v2: u128) {
        let (echo, sum, chain) = (self.echo, self.sum, self.chain);
        let chain1 = aesenc(chain, v1);
        let echo1 = aesenc(sum, chain1);
        let sum1 = aesenc(echo, sum);
        self.chain = aesenc(chain1, v2);
        self.echo = aesenc(sum1, self.chain);
        self.sum = aesenc(echo1, sum1);
    }

    /// Adds more than 128 bytes.
    ///
    /// Eight lanes, held as four pairs. Each 32 bytes go into one pair, and the 32 starting one byte later into the
    /// next, so every byte reaches two lanes at different positions and no part of the input can cancel the next.
    /// (Inlined like the rest of `write`: a call would pass the state through memory.)
    #[inline(always)]
    fn hash_in_long(&mut self, data: &[u8]) {
        debug_assert!(data.len() > 128);
        let (echo, sum, chain) = (self.echo, self.sum, self.chain);
        // Each pair has its own secrets or operation, so no two lanes are related even on the same data.
        let first_pairs = pair(chain, aesenc(echo, sum));
        let last_pairs = pair(echo, sum);
        // The last 128 bytes are read first, so the loop needs no special case for the end.
        let tail = &data[data.len() - 128..];
        let last = tail.read_last_u128x2();
        // The second use of the last 32 bytes wraps around to the first byte, which would otherwise be used once.
        let after_last = [
            shift_in_byte(last[0], last[1]),
            shift_in_byte(last[1], data.read_u128().0),
        ];
        let mut lanes: [[u128; 2]; 4] = [
            aesenc_x2(first_pairs, tail.read_u128x2().0),
            aesdec_x2(first_pairs, tail[1..].read_u128x2().0),
            aesenc_x2(last_pairs, tail[33..].read_u128x2().0),
            aesdec_x2(last_pairs, tail[65..].read_u128x2().0),
        ];
        lanes[1] = aesdec_x2(lanes[1], tail[32..].read_u128x2().0);
        lanes[2] = aesdec_x2(lanes[2], tail[64..].read_u128x2().0);
        lanes[3] = aesdec_x2(lanes[3], last);
        lanes[0] = aesdec_x2(lanes[0], after_last);
        // The rest, 128 bytes at a time. Each turn reads 129 bytes, always there while any are unread, so the last
        // turn rereads part of the tail.
        let mut data = data;
        while data.len() > 128 {
            hash_in_32_bytes(&mut lanes, 0, data);
            hash_in_32_bytes(&mut lanes, 1, &data[32..]);
            hash_in_32_bytes(&mut lanes, 2, &data[64..]);
            hash_in_32_bytes(&mut lanes, 3, &data[96..]);
            data = &data[128..];
        }
        // A lane's last input has had no round yet, so the last two pairs get one, then each lane is combined with one
        // of the first two pairs, which never received the same bytes.
        let zero = [0, 0];
        let [t0, t1] = aesenc_x2(aesenc_x2(lanes[2], zero), lanes[0]);
        let [t2, t3] = aesenc_x2(aesenc_x2(lanes[3], zero), lanes[1]);
        // Four values become three, each keying the round of the one before, so no difference stays in one.
        self.echo = aesenc(t1, t2);
        self.sum = aesenc(t0, t1);
        self.chain = aesenc(t2, t3);
    }
}

/// The first 32 bytes of `data` go into `lanes[pair]`, and the 32 bytes which start one byte later into the
/// pair after it.
#[inline(always)]
fn hash_in_32_bytes(lanes: &mut [[u128; 2]; 4], pair: usize, data: &[u8]) {
    lanes[pair] = aesdec_x2(lanes[pair], data.read_u128x2().0);
    lanes[(pair + 1) % 4] = aesdec_x2(lanes[(pair + 1) % 4], data[1..].read_u128x2().0);
}

/// Provides [Hasher] methods to hash all of the primitive types.
///
/// [Hasher]: core::hash::Hasher
impl Hasher for AHasher {
    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.write_u64(i as u64);
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.write_u64(i as u64);
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64);
    }

    #[inline]
    fn write_u128(&mut self, i: u128) {
        self.hash_in(i);
    }

    #[inline]
    #[cfg(any(
        target_pointer_width = "64",
        target_pointer_width = "32",
        target_pointer_width = "16"
    ))]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }

    #[inline]
    #[cfg(target_pointer_width = "128")]
    fn write_usize(&mut self, i: usize) {
        self.write_u128(i as u128);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.write_u128(i as u128);
    }

    // (Always inlined: a call would pass the state through memory, which costs more than the hashing.)
    #[inline(always)]
    fn write(&mut self, input: &[u8]) {
        self.add_length(input.len());
        self.write_data(input);
    }
    #[inline(always)]
    fn finish(&self) -> u64 {
        // Two stacks of three rounds from `chain`, so each 32 bits of output depend on eight last-round S-boxes.
        // (With one, the output difference for a fixed input difference is measurably non-uniform.) One decrypts, so
        // they share no S-box and differ as functions; otherwise `v ^ k` would collide with `v`. `sum` enters after
        // `a`'s first round; `echo`'s older content, `chain ^ echo`, after `b`'s, two rounds before the output (one
        // round before, a difference there could cancel through only ten S-boxes). The lengths key `b`'s first round:
        // as many rounds as `sum`, and no round waits for them. (A constant beside them in that key costs more
        // instructions than the round.)
        let a = aesenc(self.chain, self.sum);
        let b = aesdec(self.chain, [self.lengths, 0].convert());
        let a = aesenc(aesenc(a, PI_U128X2[0]), 0);
        let b = aesdec(aesdec(b, xor(self.chain, self.echo)), 0);
        let result: [u64; 2] = add_by_64s(a, b).convert();
        result[0]
    }
}

/// The hasher for strings: [RandomState](crate::RandomState)`<T>::hash_one` for a `T` whose `Hash` is that of
/// `str`, such as `String` or `&str`.
///
/// A `str` hashes as a `write` of its bytes and then `write_u8(0xff)`, which tells the end of one string from the
/// start of the next. A string alone in the hash needs no such mark, so `write_u8(0xff)` is dropped.
///
/// This is for values that hash the same as a `str`. For any other value it promises only not to panic. (See
/// [RandomState].)
pub(crate) struct AHasherStr(pub AHasher);

impl Hasher for AHasherStr {
    #[inline]
    fn finish(&self) -> u64 {
        self.0.finish()
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.0.write(bytes)
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        if i != 0xff {
            self.0.write_u8(i)
        }
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.0.write_u16(i)
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0.write_u32(i)
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0.write_u64(i)
    }

    #[inline]
    fn write_u128(&mut self, i: u128) {
        self.0.write_u128(i)
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0.write_usize(i)
    }
}

/// The multiplier of [AHasherBytes]' length step for a `write` that no `write_usize` announced. (Not [MULTIPLE], so that
/// no `usize` is the same step.)
const UNANNOUNCED_MULTIPLE: u64 = 0xC2B2_AE3D_27D4_EB4F;

/// The hasher for byte slices: [RandomState](crate::RandomState)`<T>::hash_one` for a `T` whose `Hash` is that of
/// `[u8]`, such as `Vec<u8>` or `&[u8]`.
///
/// A slice hashes as `write_usize` of its length and then a `write` of its bytes. `write` takes the length of its
/// bytes anyway, so here `write_usize` does that step, [AHasher::add_length], and a `write` of that length only the
/// rest. The hash of a slice is then [AHasherStr]'s hash of the same bytes.
///
/// This is for values that hash the same as a `[u8]`. For any other value it promises only not to panic. (See
/// [RandomState].)
pub(crate) struct AHasherBytes {
    hasher: AHasher,
    /// The last `write_usize`, until the next `write`.
    length: Option<usize>,
}

impl AHasherBytes {
    #[inline(always)]
    pub(crate) fn new(hasher: AHasher) -> Self {
        AHasherBytes { hasher, length: None }
    }
}

impl Hasher for AHasherBytes {
    #[inline]
    fn finish(&self) -> u64 {
        self.hasher.finish()
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        // (The data first: In the other order LLVM can keep an extra copy of the state in a loop.)
        self.hasher.write_data(bytes);
        if self.length != Some(bytes.len()) {
            self.hasher.add_length_by(bytes.len(), UNANNOUNCED_MULTIPLE);
        }
        self.length = None;
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.hasher.write_u8(i)
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.hasher.write_u16(i)
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.hasher.write_u32(i)
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.hasher.write_u64(i)
    }

    #[inline]
    fn write_u128(&mut self, i: u128) {
        self.hasher.write_u128(i)
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.hasher.add_length(i);
        self.length = Some(i);
    }
}

#[cfg(test)]
mod tests {
    use crate::RandomState;
    use crate::convert::Convert;
    use crate::operations::aesenc;
    use std::hash::{BuildHasher, Hasher};
    #[test]
    fn test_sanity() {
        let mut hasher = RandomState::<()>::with_seeds(1, 2, 3, 4).build_hasher();
        hasher.write_u64(0);
        let h1 = hasher.finish();
        hasher.write(&[1, 0, 0, 0, 0, 0, 0, 0]);
        let h2 = hasher.finish();
        assert_ne!(h1, h2);
    }

    #[cfg(feature = "compile-time-rng")]
    #[test]
    fn test_builder() {
        use super::AHasher;
        use std::collections::HashMap;
        use std::hash::BuildHasherDefault;

        let mut map = HashMap::<u32, u64, BuildHasherDefault<AHasher>>::default();
        map.insert(1, 3);
    }

    #[cfg(feature = "compile-time-rng")]
    #[test]
    fn test_default() {
        use super::AHasher;
        let hasher_a = AHasher::default();
        let a_echo: [u64; 2] = hasher_a.echo.convert();
        let a_sum: [u64; 2] = hasher_a.sum.convert();
        assert_ne!(0, a_echo[0]);
        assert_ne!(0, a_echo[1]);
        assert_ne!(0, a_sum[0]);
        assert_ne!(0, a_sum[1]);
        assert_ne!(a_echo[0], a_echo[1]);
        assert_ne!(a_sum[0], a_sum[1]);
        assert_ne!(a_echo[0], a_sum[0]);
        assert_ne!(a_echo[1], a_sum[1]);
        let hasher_b = AHasher::default();
        let b_echo: [u64; 2] = hasher_b.echo.convert();
        let b_sum: [u64; 2] = hasher_b.sum.convert();
        assert_eq!(a_echo[0], b_echo[0]);
        assert_eq!(a_echo[1], b_echo[1]);
        assert_eq!(a_sum[0], b_sum[0]);
        assert_eq!(a_sum[1], b_sum[1]);
    }

    #[test]
    fn test_hash() {
        let mut result: [u64; 2] = [0x6c62272e07bb0142, 0x62b821756295c58d];
        let value: [u64; 2] = [1 << 32, 0xFEDCBA9876543210];
        result = aesenc(value.convert(), result.convert()).convert();
        result = aesenc(result.convert(), result.convert()).convert();
        let mut result2: [u64; 2] = [0x6c62272e07bb0142, 0x62b821756295c58d];
        let value2: [u64; 2] = [1, 0xFEDCBA9876543210];
        result2 = aesenc(value2.convert(), result2.convert()).convert();
        result2 = aesenc(result2.convert(), result.convert()).convert();
        let result: [u8; 16] = result.convert();
        let result2: [u8; 16] = result2.convert();
        assert_ne!(hex::encode(result), hex::encode(result2));
    }
}
