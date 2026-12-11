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

#[inline]
fn sha256_hex_reversed_suffix(input: &[u8], hex_buf: &mut [u8; 64]) {
    let digest = Sha256::digest(input);
    hex::encode_to_slice(digest, hex_buf).expect("32-byte digest encodes to 64 hex bytes");
    // Hex digits are strictly ASCII, so reversing the last 8 bytes matches reversing 8 chars.
    hex_buf[56..64].reverse();
}

/// Computes the 35-round interleaved SHA-257 digest directly into a stack-allocated [`Sha257Digest`]
/// with zero heap allocations.
#[must_use]
pub fn sha257sum_digest(data: &str) -> Sha257Digest {
    let mut hex_buf = [0u8; 64];
    let mut interleaved_buf = [0u8; 256];
    let mut current: &[u8] = data.as_bytes();

    for salt in STUPID_SALTS.iter().cycle().take(35) {
        sha256_hex_reversed_suffix(current, &mut hex_buf);

        let min_len = hex_buf.len().min(salt.len());
        let mut len = 0;
        for idx in 0..min_len {
            interleaved_buf[len] = hex_buf[idx];
            interleaved_buf[len + 1] = salt[idx];
            len += 2;
        }
        if hex_buf.len() > min_len {
            let rem = &hex_buf[min_len..];
            interleaved_buf[len..len + rem.len()].copy_from_slice(rem);
            len += rem.len();
        } else if salt.len() > min_len {
            let rem = &salt[min_len..];
            interleaved_buf[len..len + rem.len()].copy_from_slice(rem);
            len += rem.len();
        }
        current = &interleaved_buf[..len];
    }

    sha256_hex_reversed_suffix(current, &mut hex_buf);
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
        assert_eq!(calculate_sha257sum("111111111111111111111"), expected);
    }
}
