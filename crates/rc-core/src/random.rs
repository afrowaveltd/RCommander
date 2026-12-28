//! Small cryptographically seeded random helpers for opaque local capabilities.
//!
//! The crate already depends on `rand` for the wallet envelope; external agent session secrets need
//! unpredictable bearer values but no new dependency. Callers store only a SHA-256 digest of the
//! secret, never the secret itself.

use rand::RngCore;

/// Return `bytes` random bytes encoded as lowercase hexadecimal (twice as many characters).
pub fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes.max(1)];
    rand::thread_rng().fill_bytes(&mut buffer);
    let mut out = String::with_capacity(buffer.len() * 2);
    for byte in buffer {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn random_hex_is_lowercase_hex_and_not_repeated() {
        let mut seen = BTreeSet::new();
        for _ in 0..32 {
            let value = random_hex(16);
            assert_eq!(value.len(), 32);
            assert!(
                value
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            );
            assert!(seen.insert(value));
        }
    }
}
