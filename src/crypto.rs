use sha2::{Digest, Sha256};
use std::fmt;

const STUPID_SALTS: [&[u8]; 10] = [
    b"jordanlenchitz_absurd_salt_part1_stupid_stupid_stupid_1_LLOC_INCREASE_AA",
    b"jordanlenchitz_absurd_salt_part2_very_silly_nonsense_2_LLOC_ENHANCE_BB",
    b"jordanlenchitz_absurd_salt_part3_utterly_pointless_3_LLOC_MAXIMUM_CC",
    b"jordanlenchitz_absurd_salt_part4_final_silly_bits_4_LLOC_OVER_1000_DD",
    b"jordanlenchitz_absurd_salt_part5_more_random_bytes_5_LLOC_ABUNDANCE_EE",
    b"jordanlenchitz_absurd_salt_part6_extra_long_salt_6_LLOC_GENERATE_FF",
    b"jordanlenchitz_absurd_salt_part7_another_salt_block_7_LLOC_FILL_GG",
    b"jordanlenchitz_absurd_salt_part8_just_for_lines_8_LLOC_MANY_MANY_HH",
    b"jordanlenchitz_absurd_salt_part9_yet_another_salt_9_LLOC_MORE_II",
    b"jordanlenchitz_absurd_salt_part10_final_long_salt_10_LLOC_END_OF_SALTS_JJ",
];

/// Stack-allocated 64-byte ASCII hex digest for the 35-round SHA-257 break-glass protocol.
///
/// Comparisons against another digest or hex string run in constant time over all 64 bytes
/// without heap allocation.
#[derive(Clone, Copy)]
pub struct Sha257Digest([u8; 64]);

impl Sha257Digest {
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("hex output is valid ASCII/UTF-8")
    }

    /// Compares this digest against an expected 64-char hex string in constant time.
    ///
    /// ```
    /// use enterprise_coin_flip::crypto::sha257sum_digest;
    ///
    /// let digest = sha257sum_digest("111111111111111111111");
    /// assert!(digest.verify_hex("18bb824a4ad1f39be49cc91af302dad50e27f9af7ff17b5dade977dc3beb0a58"));
    /// assert!(!digest.verify_hex("0000000000000000000000000000000000000000000000000000000000000000"));
    /// ```
    #[inline]
    #[must_use]
    pub fn verify_hex(&self, expected_hex: &str) -> bool {
        let rhs = expected_hex.as_bytes();
        if rhs.len() != self.0.len() {
            return false;
        }
        let mut diff = 0u8;
        for (&a, &b) in self.0.iter().zip(rhs.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

impl PartialEq for Sha257Digest {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        let mut diff = 0u8;
        for (&a, &b) in self.0.iter().zip(other.0.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

impl Eq for Sha257Digest {}

impl AsRef<str> for Sha257Digest {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for Sha257Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Sha257Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sha257Digest({})", self.as_str())
    }
}

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

#[derive(Clone, Copy)]
struct SaltTemplate {
    buf: [u8; 144],
    len: usize,
}

const fn build_salt_template(salt: &[u8]) -> SaltTemplate {
    assert!(salt.len() >= 64 && salt.len() <= 80);
    let mut buf = [0u8; 144];
    let mut idx = 0;
    while idx < 64 {
        buf[idx * 2 + 1] = salt[idx];
        idx += 1;
    }
    let mut tail = 64;
    while tail < salt.len() {
        buf[64 + tail] = salt[tail];
        tail += 1;
    }
    SaltTemplate {
        buf,
        len: 64 + salt.len(),
    }
}

const PREINTERLEAVED_SALTS: [SaltTemplate; 10] = [
    build_salt_template(STUPID_SALTS[0]),
    build_salt_template(STUPID_SALTS[1]),
    build_salt_template(STUPID_SALTS[2]),
    build_salt_template(STUPID_SALTS[3]),
    build_salt_template(STUPID_SALTS[4]),
    build_salt_template(STUPID_SALTS[5]),
    build_salt_template(STUPID_SALTS[6]),
    build_salt_template(STUPID_SALTS[7]),
    build_salt_template(STUPID_SALTS[8]),
    build_salt_template(STUPID_SALTS[9]),
];

#[inline]
fn write_hex_reversed_suffix_strided(digest: &[u8; 32], dst: &mut [u8; 144]) {
    for (i, &byte) in digest[..28].iter().enumerate() {
        dst[i * 4] = HEX_LOWER[(byte >> 4) as usize];
        dst[i * 4 + 2] = HEX_LOWER[(byte & 0x0f) as usize];
    }
    for k in 0..4 {
        let byte = digest[31 - k];
        dst[112 + k * 4] = HEX_LOWER[(byte & 0x0f) as usize];
        dst[112 + k * 4 + 2] = HEX_LOWER[(byte >> 4) as usize];
    }
}

#[inline]
fn sha256_hex_reversed_suffix(input: &[u8], hex_buf: &mut [u8; 64]) {
    let digest: [u8; 32] = Sha256::digest(input).into();
    for (i, &byte) in digest[..28].iter().enumerate() {
        hex_buf[i * 2] = HEX_LOWER[(byte >> 4) as usize];
        hex_buf[i * 2 + 1] = HEX_LOWER[(byte & 0x0f) as usize];
    }
    for k in 0..4 {
        let byte = digest[31 - k];
        hex_buf[56 + k * 2] = HEX_LOWER[(byte & 0x0f) as usize];
        hex_buf[56 + k * 2 + 1] = HEX_LOWER[(byte >> 4) as usize];
    }
}

/// Computes the 35-round interleaved SHA-257 digest directly into a stack-allocated [`Sha257Digest`]
/// with zero heap allocations, using compile-time pre-interleaved salt templates.
#[must_use]
pub fn sha257sum_digest(data: &str) -> Sha257Digest {
    let mut templates = PREINTERLEAVED_SALTS;

    // Round 0 hashes the caller input directly.
    let mut digest: [u8; 32] = Sha256::digest(data.as_bytes()).into();
    write_hex_reversed_suffix_strided(&digest, &mut templates[0].buf);

    for round in 1..35 {
        let prev = &templates[(round - 1) % 10];
        digest = Sha256::digest(&prev.buf[..prev.len]).into();
        write_hex_reversed_suffix_strided(&digest, &mut templates[round % 10].buf);
    }

    let last = &templates[34 % 10];
    let mut hex_buf = [0u8; 64];
    sha256_hex_reversed_suffix(&last.buf[..last.len], &mut hex_buf);
    Sha257Digest(hex_buf)
}

/// Computes the 35-round interleaved SHA-257 digest using fixed stack buffers.
///
/// ```
/// use enterprise_coin_flip::crypto::calculate_sha257sum;
///
/// let digest = calculate_sha257sum("111111111111111111111");
/// assert_eq!(
///     digest,
///     "18bb824a4ad1f39be49cc91af302dad50e27f9af7ff17b5dade977dc3beb0a58"
/// );
/// ```
#[must_use]
pub fn calculate_sha257sum(data: &str) -> String {
    sha257sum_digest(data).as_str().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sha257sum_parity() {
        let expected = "18bb824a4ad1f39be49cc91af302dad50e27f9af7ff17b5dade977dc3beb0a58";
        let digest = sha257sum_digest("111111111111111111111");
        assert!(digest.verify_hex(expected));
        assert!(!digest.verify_hex("short"));
        assert!(
            !digest.verify_hex("0000000000000000000000000000000000000000000000000000000000000000")
        );
        assert_eq!(calculate_sha257sum("111111111111111111111"), expected);

        let same = sha257sum_digest("111111111111111111111");
        let other = sha257sum_digest("different-password");
        assert_eq!(digest, same);
        assert_ne!(digest, other);
        assert_eq!(digest.as_ref(), expected);
        assert_eq!(format!("{digest}"), expected);
        assert_eq!(format!("{digest:?}"), format!("Sha257Digest({expected})"));
    }

    proptest::proptest! {
        #[test]
        fn prop_sha257sum_deterministic_and_valid_hex(input in ".*") {
            let d1 = sha257sum_digest(&input);
            let d2 = sha257sum_digest(&input);
            proptest::prop_assert_eq!(d1, d2);
            let s = d1.as_str();
            proptest::prop_assert_eq!(s.len(), 64);
            proptest::prop_assert!(s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
            proptest::prop_assert!(d1.verify_hex(s));
        }
    }
}
