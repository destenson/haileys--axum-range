//! The [`Ranged`] responder: decides which bytes of a body to send for a
//! request's `Range` header.
//!
//! This module keeps the decision logic exactly as it behaved before the
//! cleanup, including its known deviations from RFC 9110. Those deviations are
//! pinned by `tests/characterization.rs` and are fixed separately, one at a
//! time, so each behavior change is deliberate and visible.

use std::ops::Bound;

use axum::response::{IntoResponse, Response};
use axum_extra::headers::{ContentLength, ContentRange, Range};

use crate::multipart::{generate_boundary, MultipartStream};
use crate::response::{RangeNotSatisfiable, RangedResponse};
use crate::stream::RangedStream;
use crate::{ByteRange, RangeBody};

#[derive(Debug, Clone, PartialEq)]
/// The main responder type. Implements [`IntoResponse`].
pub struct Ranged<B: RangeBody + Send + 'static> {
    range: Option<Range>,
    body: B,
    content_type: Option<String>,
}

impl<B: RangeBody + Send + 'static> Ranged<B> {
    /// Construct a ranged response over any type implementing [`RangeBody`]
    /// and an optional [`Range`] header.
    pub fn new(range: Option<Range>, body: B, content_type: Option<String>) -> Self {
        Ranged { range, body, content_type }
    }

    /// Responds to the request, returning headers and body as
    /// [`RangedResponse`]. Returns [`RangeNotSatisfiable`] error if requested
    /// range in header was not satisfiable.
    pub fn try_respond(self) -> Result<RangedResponse<B>, RangeNotSatisfiable> {
        let total_bytes = self.body.byte_size();
        let unsatisfiable = || RangeNotSatisfiable(ContentRange::unsatisfied_bytes(total_bytes));
        if total_bytes == 0 {
            return Err(unsatisfiable());
        }

        let block_len = self.body.block_len();
        let content_type = self.content_type;

        let Some(range) = self.range else {
            return Ok(respond_without_range(self.body, total_bytes, block_len, content_type));
        };

        let range_str = header_text(&range);
        if !range_header_is_valid(&range_str, total_bytes) {
            return Err(unsatisfiable());
        }

        // Every satisfiable range is clamped to the end of the body and to
        // block_len bytes. A range the headers crate reports as satisfiable
        // but that starts past the end, or is empty, fails the whole request.
        let ranges = range
            .satisfiable_ranges(total_bytes)
            .map(|(start_bound, end_bound)| {
                let start = match start_bound {
                    Bound::Included(start) => start,
                    _ => 0,
                };
                if start >= total_bytes {
                    return None;
                }
                // HTTP byte ranges are inclusive; convert to exclusive.
                let end = match end_bound {
                    Bound::Included(end) => end + 1,
                    Bound::Excluded(end) => end,
                    Bound::Unbounded => start + block_len,
                };
                if start >= end {
                    return None;
                }
                let end = end.min(total_bytes);
                let end = if end - start > block_len { start + block_len } else { end };
                Some(ByteRange::new(start, end))
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(unsatisfiable)?;

        match ranges.len() {
            0 => respond_to_unmatched(&range_str, self.body, total_bytes, content_type),
            1 => {
                let range = &ranges[0];
                let content_range = ContentRange::bytes(range.start..range.end_exclusive, total_bytes)
                    .expect("ContentRange::bytes cannot panic in this usage");
                let content_length = ContentLength(total_bytes);
                let stream = RangedStream::new(self.body, range.start, range.len());
                if range.len() == total_bytes {
                    Ok(RangedResponse::Full { content_length, stream, content_type })
                } else {
                    Ok(RangedResponse::Single { content_range, content_length, stream, content_type })
                }
            }
            _ => {
                let boundary = generate_boundary();
                let stream = MultipartStream::new(self.body, ranges, total_bytes, boundary.clone(), content_type.clone());
                Ok(RangedResponse::Multiple {
                    boundary,
                    stream,
                    content_length: ContentLength(total_bytes),
                    content_type,
                })
            }
        }
    }
}

impl<B: RangeBody + Send + 'static> IntoResponse for Ranged<B> {
    fn into_response(self) -> Response {
        self.try_respond().into_response()
    }
}

/// No `Range` header: the whole body, or only its first block when the body
/// is longer than `block_len` (sent as a 206).
fn respond_without_range<B: RangeBody + Send + 'static>(
    body: B,
    total_bytes: u64,
    block_len: u64,
    content_type: Option<String>,
) -> RangedResponse<B> {
    let content_length = ContentLength(total_bytes);
    if total_bytes <= block_len {
        let stream = RangedStream::new(body, 0, total_bytes);
        RangedResponse::Full { content_length, stream, content_type }
    } else {
        let stream = RangedStream::new(body, 0, block_len);
        let content_range = ContentRange::bytes(0..block_len, total_bytes)
            .expect("ContentRange::bytes cannot panic in this usage");
        RangedResponse::Single { content_range, content_length, stream, content_type }
    }
}

/// A valid header for which the headers crate found no satisfiable range.
///
/// Known gap: several inputs reach a `todo!()` here and panic the handler.
/// Kept as is so this cleanup does not change behavior.
fn respond_to_unmatched<B: RangeBody + Send + 'static>(
    range_str: &str,
    body: B,
    total_bytes: u64,
    content_type: Option<String>,
) -> Result<RangedResponse<B>, RangeNotSatisfiable> {
    let content_length = ContentLength(total_bytes);
    let single = |start: u64, end: u64, body: B, content_type| {
        let content_range = ContentRange::bytes(start..end, total_bytes)
            .expect("ContentRange::bytes cannot panic in this usage");
        let stream = RangedStream::new(body, start, end - start);
        Ok(RangedResponse::Single { content_range, content_length, stream, content_type })
    };

    if range_str == "bytes=0-0" {
        return single(0, 0, body, content_type);
    }
    if range_str == "bytes=0-" {
        return single(total_bytes.saturating_sub(1), total_bytes, body, content_type);
    }
    // range_header_is_valid guarantees the "bytes=" prefix.
    let n: i64 = range_str[6..].trim().parse().unwrap();
    if n < 0 && -n > total_bytes as i64 {
        return single(0, total_bytes, body, content_type);
    }
    todo!()
}

/// The `Range` header's raw text, recovered from its `Debug` output because
/// `headers::Range` does not expose it.
fn header_text(range: &Range) -> String {
    format!("{:?}", range).replace("Range(\"", "").replace("\")", "")
}

/// Pre-check applied to the raw header before the headers crate's own range
/// computation. A header failing it gets a 416.
///
/// Accepts `bytes=` followed by comma-separated specs, each one of:
/// - `N` with `N <= last`
/// - `-N` with `N <= last` (anything after a `/` is ignored)
/// - `S-` with `S <= last`
/// - `S-E` with `S <= last` and `E` a number (anything after a `/` is ignored)
///
/// where `last = total_bytes - 1`. No whitespace is allowed. Note that `E < S`
/// passes here; such specs are rejected later.
fn range_header_is_valid(range_header: &str, total_bytes: u64) -> bool {
    let last = total_bytes - 1;
    if range_header.is_empty() {
        return true;
    }
    let Some(specs) = range_header.strip_prefix("bytes=") else {
        return false;
    };
    fn number(s: &str) -> Option<u64> {
        s.parse().ok()
    }
    fn before_slash(s: &str) -> &str {
        s.split('/').next().unwrap_or("")
    }

    specs.split(',').all(|spec| {
        let parts: Vec<&str> = spec.split('-').collect();
        match parts.as_slice() {
            [n] => number(n).is_some_and(|n| n <= last),
            ["", ""] => false,
            ["", n] => number(before_slash(n)).is_some_and(|n| n <= last),
            [s, e] => match number(s) {
                None => false,
                Some(s) if e.is_empty() => s <= last,
                Some(s) => number(before_slash(e)).is_some() && s <= last,
            },
            _ => false,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::range_header_is_valid;

    #[test]
    fn range_header_validation() {
        let valid = [
            "", "bytes=0", "bytes=99", "bytes=0-", "bytes=99-", "bytes=0-0", "bytes=0-99", "bytes=0-1000",
            "bytes=5-4", "bytes=-1", "bytes=-99", "bytes=-0", "bytes=0-4,-1", "bytes=0-4,-1/*",
            "bytes=0-9/100", "bytes=0-4,10-14,20-24",
        ];
        let invalid = [
            "none", "bleets=0-9", "BYTES=0-9", "bytes=", "bytes=abc", "bytes=100", "bytes=100-",
            "bytes=100-200", "bytes=-100", "bytes=-", "bytes= 0-9", "bytes=0-9 ", "bytes=0-9 , 20-29",
            "bytes=0-1-2", "bytes=0-x", "bytes=0-4,", "bytes=0-4,100-200", "bytes=0-/5",
        ];
        for h in valid {
            assert!(range_header_is_valid(h, 100), "{h:?} should be valid");
        }
        for h in invalid {
            assert!(!range_header_is_valid(h, 100), "{h:?} should be invalid");
        }
    }
}
