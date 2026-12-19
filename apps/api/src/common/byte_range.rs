//! Single byte ranges for downloads (RFC 9110, section 14).

use axum::http::{header, HeaderMap};
use std::ops::Range;

#[derive(Debug, PartialEq, Eq)]
pub enum ByteRange {
    /// No usable range was requested: serve the whole object.
    Full,
    /// Serve these bytes. Never empty and always within the object.
    Partial(Range<u64>),
    /// The range lies outside the object: answer 416.
    Unsatisfiable,
}

impl ByteRange {
    /// Resolve the request's `Range` header against an object of `size` bytes.
    ///
    /// Malformed headers, other units and multiple ranges are ignored, which the RFC
    /// allows. Downloads send no validator, so a conditional range (`If-Range`) can
    /// never match and is ignored too.
    pub fn from_headers(headers: &HeaderMap, size: u64) -> Self {
        if headers.contains_key(header::IF_RANGE) {
            return Self::Full;
        }
        let mut values = headers.get_all(header::RANGE).iter();
        let (Some(value), None) = (values.next(), values.next()) else {
            return Self::Full;
        };
        value
            .to_str()
            .ok()
            .and_then(|value| Self::parse(value, size))
            .unwrap_or(Self::Full)
    }

    fn parse(value: &str, size: u64) -> Option<Self> {
        let (unit, spec) = value.split_once('=')?;
        if !unit.trim().eq_ignore_ascii_case("bytes") {
            return None;
        }
        let (first, last) = spec.trim().split_once('-')?;
        let range = if first.is_empty() {
            let length = number(last)?;
            if size == 0 && length > 0 {
                // Satisfiable according to the RFC, but 206 cannot describe zero bytes.
                return None;
            }
            size.saturating_sub(length)..size
        } else {
            let first = number(first)?;
            let end = if last.is_empty() {
                size
            } else {
                let last = number(last)?;
                if last < first {
                    return None;
                }
                last.saturating_add(1).min(size)
            };
            first..end
        };
        Some(if range.is_empty() {
            Self::Unsatisfiable
        } else {
            Self::Partial(range)
        })
    }
}

/// Digits only: `u64::from_str` would also accept a leading `+`.
fn number(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Only overflow can fail here, and such a position is past the end of any object.
    Some(value.parse().unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(range: &str, size: u64) -> ByteRange {
        let mut headers = HeaderMap::new();
        headers.insert(header::RANGE, range.parse().unwrap());
        ByteRange::from_headers(&headers, size)
    }

    #[test]
    fn satisfiable_ranges_are_clamped_to_the_object() {
        for (range, expected) in [
            ("bytes=0-", 0..10),
            ("bytes=0-0", 0..1),
            ("bytes=2-5", 2..6),
            ("bytes=9-", 9..10),
            ("bytes=5-99999999999999999999999", 5..10),
            ("bytes=-3", 7..10),
            ("bytes=-50", 0..10),
            ("Bytes=1-2", 1..3),
        ] {
            assert_eq!(resolve(range, 10), ByteRange::Partial(expected), "{range}");
        }
    }

    #[test]
    fn ranges_outside_the_object_are_unsatisfiable() {
        for (range, size) in [
            ("bytes=10-", 10),
            ("bytes=10-20", 10),
            ("bytes=99999999999999999999999-", 10),
            ("bytes=-0", 10),
            ("bytes=0-", 0),
        ] {
            assert_eq!(resolve(range, size), ByteRange::Unsatisfiable, "{range}");
        }
    }

    #[test]
    fn unusable_ranges_are_ignored() {
        for range in [
            "bytes",
            "bytes=",
            "bytes=-",
            "bytes=5-2",
            "bytes=a-b",
            "bytes=+1-2",
            "bytes=0-1,3-4",
            "items=0-1",
        ] {
            assert_eq!(resolve(range, 10), ByteRange::Full, "{range}");
        }
        assert_eq!(
            ByteRange::from_headers(&HeaderMap::new(), 10),
            ByteRange::Full
        );
        // RFC 9110 calls a suffix of an empty object satisfiable, but 206 cannot express it.
        assert_eq!(resolve("bytes=-5", 0), ByteRange::Full);
    }

    #[test]
    fn repeated_and_conditional_ranges_are_ignored() {
        let mut headers = HeaderMap::new();
        headers.append(header::RANGE, "bytes=0-1".parse().unwrap());
        headers.append(header::RANGE, "bytes=4-5".parse().unwrap());
        assert_eq!(ByteRange::from_headers(&headers, 10), ByteRange::Full);

        let mut headers = HeaderMap::new();
        headers.insert(header::RANGE, "bytes=0-1".parse().unwrap());
        headers.insert(header::IF_RANGE, "\"tag\"".parse().unwrap());
        assert_eq!(ByteRange::from_headers(&headers, 10), ByteRange::Full);
    }
}
