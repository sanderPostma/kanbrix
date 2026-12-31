//! The signature GitHub puts on a webhook message.

use hmac::{Hmac, Mac};
use sha2::Sha256;

/// The digest in `header`, the value of `X-Hub-Signature-256`, when it has the form GitHub
/// sends: `sha256=` and 64 lowercase hex digits.
pub fn digest(header: Option<&str>) -> Option<[u8; 32]> {
    let text = header?.strip_prefix("sha256=")?;
    if text.bytes().any(|byte| byte.is_ascii_uppercase()) {
        return None;
    }
    let mut digest = [0; 32];
    hex::decode_to_slice(text, &mut digest).ok()?;
    Some(digest)
}

/// Whether `header` signs `body` with `secret`. The digests are compared in constant time.
pub fn verify(secret: &[u8], body: &[u8], header: Option<&str>) -> bool {
    let Some(digest) = digest(header) else {
        return false;
    };
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC takes a key of any length");
    mac.update(body);
    mac.verify_slice(&digest).is_ok()
}

#[cfg(test)]
mod tests {
    use super::verify;

    // The example of GitHub's documentation.
    const SECRET: &[u8] = b"It's a Secret to Everybody";
    const BODY: &[u8] = b"Hello, World!";
    const DIGEST: &str = "757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";

    #[test]
    fn the_documented_example_is_accepted() {
        let header = format!("sha256={DIGEST}");
        assert!(verify(SECRET, BODY, Some(&header)));
    }

    #[test]
    fn anything_else_is_refused() {
        let right = format!("sha256={DIGEST}");
        assert!(!verify(SECRET, BODY, None));
        assert!(!verify(b"another secret", BODY, Some(&right)));
        assert!(!verify(SECRET, b"Hello, World?", Some(&right)));
        for header in [
            String::new(),
            "sha256=".into(),
            DIGEST.into(),
            format!("sha1={DIGEST}"),
            format!("SHA256={DIGEST}"),
            format!("sha256={}", DIGEST.to_uppercase()),
            format!("sha256={}", &DIGEST[..62]),
            format!("sha256={DIGEST}00"),
            format!("sha256={}8", &DIGEST[..63]),
            format!("sha256={}", "z".repeat(64)),
            format!(" sha256={DIGEST}"),
        ] {
            assert!(!verify(SECRET, BODY, Some(&header)), "{header:?}");
        }
    }
}
