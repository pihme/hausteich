//! One recognizer for a content hash: 64 hex characters, compared in lowercase.
//!
//! Producing a digest from bytes stays elsewhere. A message version and a
//! certificate fingerprint are not passed through this recognizer.

/// A content hash: 64 hexadecimal characters, held in lowercase so two hashes
/// compare equal when they differ only by letter case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentHash(String);

impl ContentHash {
    /// Accepts 64 hex characters and returns them in lowercase.
    /// Anything else is not a content hash.
    pub fn recognize(value: &str) -> Option<Self> {
        if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            Some(Self(value.to_ascii_lowercase()))
        } else {
            None
        }
    }

    /// The lowercase hex characters.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::ContentHash;

    const LOWER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const UPPER: &str = "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF";

    #[test]
    fn a_recognizer_accepts_64_hex_characters_and_compares_them_in_lowercase() {
        let lower = ContentHash::recognize(LOWER).expect("lowercase hex is a content hash");
        let upper = ContentHash::recognize(UPPER).expect("uppercase hex is a content hash");
        assert_eq!(lower.as_str(), LOWER);
        assert_eq!(upper.as_str(), LOWER, "the recognized form is lowercase");
        assert_eq!(lower, upper, "letter case does not make two hashes differ");

        let mixed = "0123456789abcdef0123456789abcdef0123456789ABCDEF0123456789ABCDEF";
        assert_eq!(ContentHash::recognize(mixed).as_ref(), Some(&lower));

        let other = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
        assert_ne!(ContentHash::recognize(other).as_ref(), Some(&lower));

        assert!(ContentHash::recognize("abcd").is_none());
        assert!(ContentHash::recognize(&LOWER[..63]).is_none());
        assert!(ContentHash::recognize(&format!("{LOWER}a")).is_none());
        assert!(ContentHash::recognize(&"g".repeat(64)).is_none());
        assert!(ContentHash::recognize("").is_none());

        // A message version is a prefix plus a digest, not 64 hex characters.
        assert!(ContentHash::recognize(&format!("v2-{LOWER}")).is_none());
        // A certificate fingerprint may be the same digest with colon separators.
        // The recognizer does not strip them.
        let fingerprint = LOWER
            .as_bytes()
            .chunks(2)
            .map(|pair| std::str::from_utf8(pair).expect("ascii"))
            .collect::<Vec<_>>()
            .join(":");
        assert_eq!(fingerprint.len(), 95);
        assert!(ContentHash::recognize(&fingerprint).is_none());
    }
}
