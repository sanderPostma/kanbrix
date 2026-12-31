//! Encrypts secrets before they are stored in the database, with AES-256-GCM.

use std::fmt;

use aes_gcm::{
    aead::{Aead, AeadCore, KeyInit, OsRng, Payload},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use thiserror::Error;

/// Starts every sealed value and names its format.
const VERSION: &str = "v1:";
const NONCE_LENGTH: usize = 12;

/// The key from `SECRETS_ENCRYPTION_KEY`.
#[derive(Clone)]
pub struct SecretsKey(Aes256Gcm);

/// Why a stored secret cannot be read. It holds neither the sealed nor the plain text.
#[derive(Debug, Error)]
#[error("the stored secret cannot be read")]
pub struct SecretError;

impl SecretsKey {
    /// Reads standard base64, with padding, of exactly 32 bytes. Whitespace around it is ignored.
    /// The message of an error shows nothing of the value.
    pub fn parse(value: &str) -> Result<Self, String> {
        STANDARD
            .decode(value.trim())
            .ok()
            .and_then(|bytes| Aes256Gcm::new_from_slice(&bytes).ok())
            .map(Self)
            .ok_or_else(|| {
                "SECRETS_ENCRYPTION_KEY must be 32 bytes in base64, as made by \
                 `openssl rand -base64 32`"
                    .to_string()
            })
    }

    /// Returns `v1:` and the base64 of a random nonce followed by the ciphertext. The value opens
    /// only with the same `context`, which names the place it is stored in.
    pub fn seal(&self, plain: &str, context: &str) -> String {
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let payload = Payload {
            msg: plain.as_bytes(),
            aad: context.as_bytes(),
        };
        // It fails only for a text of many gigabytes.
        let ciphertext = self
            .0
            .encrypt(&nonce, payload)
            .expect("a secret is short enough to encrypt");
        let sealed = [nonce.as_slice(), &ciphertext].concat();
        format!("{VERSION}{}", STANDARD.encode(sealed))
    }

    pub fn open(&self, sealed: &str, context: &str) -> Result<String, SecretError> {
        let bytes = sealed
            .strip_prefix(VERSION)
            .and_then(|encoded| STANDARD.decode(encoded).ok())
            .ok_or(SecretError)?;
        let (nonce, ciphertext) = bytes.split_at_checked(NONCE_LENGTH).ok_or(SecretError)?;
        let payload = Payload {
            msg: ciphertext,
            aad: context.as_bytes(),
        };
        let plain = self
            .0
            .decrypt(Nonce::from_slice(nonce), payload)
            .map_err(|_| SecretError)?;
        String::from_utf8(plain).map_err(|_| SecretError)
    }
}

impl fmt::Debug for SecretsKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretsKey(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::SecretsKey;
    use base64::{engine::general_purpose::STANDARD, Engine};

    const CONTEXT: &str = "github_connections:1:webhook_secret";

    fn encoded(bytes: &[u8]) -> String {
        STANDARD.encode(bytes)
    }

    fn key(byte: u8) -> SecretsKey {
        SecretsKey::parse(&encoded(&[byte; 32])).unwrap()
    }

    #[test]
    fn a_sealed_text_opens_to_the_same_text() {
        let key = key(1);
        for plain in ["It's a secret", "", "Grüße 🔑 👩‍💻"] {
            let sealed = key.seal(plain, CONTEXT);
            assert!(sealed.starts_with("v1:"), "{sealed}");
            assert_eq!(key.open(&sealed, CONTEXT).unwrap(), plain);
        }
    }

    #[test]
    fn a_value_in_the_stored_format_is_opened() {
        // Made with another AES-256-GCM implementation: the 12-byte nonce, then the ciphertext
        // and its tag, with the context as associated data.
        let key = SecretsKey::parse("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=").unwrap();
        let sealed = "v1:ZGVmZ2hpamtsbW5vAW/5FVmIdu1bAS2NrqJPNMfw303upQuocHjCJzY=";
        assert_eq!(key.open(sealed, CONTEXT).unwrap(), "It's a secret");
    }

    #[test]
    fn two_seals_of_one_text_differ() {
        let key = key(1);
        assert_ne!(key.seal("text", CONTEXT), key.seal("text", CONTEXT));
    }

    #[test]
    fn another_context_or_key_is_refused() {
        let sealed = key(1).seal("text", CONTEXT);
        let other = "github_connections:2:webhook_secret";
        assert!(key(1).open(&sealed, other).is_err());
        assert!(key(2).open(&sealed, CONTEXT).is_err());
    }

    #[test]
    fn a_changed_byte_is_refused() {
        let key = key(1);
        let sealed = key.seal("text", CONTEXT);
        let bytes = STANDARD.decode(&sealed["v1:".len()..]).unwrap();
        // The nonce, the ciphertext and the tag.
        for index in 0..bytes.len() {
            let mut changed = bytes.clone();
            changed[index] ^= 1;
            let changed = format!("v1:{}", encoded(&changed));
            assert!(key.open(&changed, CONTEXT).is_err(), "byte {index}");
        }
    }

    #[test]
    fn a_value_that_is_not_a_sealed_one_is_refused() {
        let key = key(1);
        let sealed = key.seal("text", CONTEXT);
        let body = &sealed["v1:".len()..];
        for value in [
            String::new(),
            "v1:".into(),
            format!("v1:{}", encoded(&[0; 11])),
            format!("v1:{}", encoded(&[0; 27])),
            format!("v2:{body}"),
            body.into(),
            "v1:not base64!".into(),
        ] {
            assert!(key.open(&value, CONTEXT).is_err(), "{value:?}");
        }
    }

    #[test]
    fn the_error_shows_neither_text() {
        let sealed = key(1).seal("plain-marker", CONTEXT);
        let error = key(2).open(&sealed, CONTEXT).unwrap_err();
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains("plain-marker"), "{shown}");
        assert!(!shown.contains(&sealed[3..]), "{shown}");
    }

    #[test]
    fn debug_shows_nothing_of_the_key() {
        assert_eq!(format!("{:?}", key(7)), "SecretsKey(..)");
        assert_eq!(
            format!("{:#?}", Some(key(7))),
            "Some(\n    SecretsKey(..),\n)"
        );
    }

    #[test]
    fn whitespace_around_the_key_is_ignored() {
        let value = format!("  {}\r\n", encoded(&[1; 32]));
        let sealed = key(1).seal("text", CONTEXT);
        let parsed = SecretsKey::parse(&value).unwrap();
        assert_eq!(parsed.open(&sealed, CONTEXT).unwrap(), "text");
    }

    #[test]
    fn only_standard_base64_of_32_bytes_is_a_key() {
        let good = encoded(&[0xfb; 32]);
        for value in [
            String::new(),
            " ".into(),
            encoded(&[1; 31]),
            encoded(&[1; 33]),
            good.trim_end_matches('=').into(),
            good.replace('+', "-").replace('/', "_"),
            format!("{} {}", &good[..20], &good[20..]),
            format!("\"{good}\""),
            "not base64!".into(),
        ] {
            assert!(SecretsKey::parse(&value).is_err(), "{value:?}");
        }
        assert!(SecretsKey::parse(&good).is_ok());
    }

    #[test]
    fn the_parse_message_does_not_show_the_value() {
        for value in [encoded(&[1; 31]), "hunter2-hunter2".into()] {
            let message = SecretsKey::parse(&value).unwrap_err();
            assert!(message.contains("SECRETS_ENCRYPTION_KEY"), "{message}");
            assert!(message.contains("openssl rand -base64 32"), "{message}");
            assert!(!message.contains(&value[..4]), "{message}");
        }
    }
}
