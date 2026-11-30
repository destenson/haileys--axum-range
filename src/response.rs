//! Response types produced by [`Ranged::try_respond`](crate::Ranged::try_respond).

use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum_extra::headers::{ContentLength, ContentRange};
use axum_extra::TypedHeader;

use crate::multipart::MultipartStream;
use crate::stream::RangedStream;
use crate::RangeBody;

/// Error type indicating that the requested range was not satisfiable. Implements [`IntoResponse`].
#[derive(Debug, Clone)]
pub struct RangeNotSatisfiable(pub ContentRange);

impl IntoResponse for RangeNotSatisfiable {
    fn into_response(self) -> Response {
        let status = StatusCode::RANGE_NOT_SATISFIABLE;
        let header = TypedHeader(self.0);
        (status, header, ()).into_response()
    }
}

#[derive(Debug)]
/// Data type containing computed headers and body for a range response. Implements [`IntoResponse`].
pub enum RangedResponse<B> {
    /// Full content response, no range requested.
    Full {
        content_length: ContentLength,
        stream: RangedStream<B>,
        content_type: Option<String>,
    },
    /// One range. `content_length` holds the complete length of the body,
    /// not the length of the range.
    Single {
        content_range: ContentRange,
        content_length: ContentLength,
        stream: RangedStream<B>,
        content_type: Option<String>,
    },
    /// Several ranges, sent as `multipart/byteranges`. `content_length` holds
    /// the complete length of the body.
    Multiple {
        stream: MultipartStream<B>,
        boundary: String,
        content_length: ContentLength,
        content_type: Option<String>,
    },
}

fn content_type_header(content_type: Option<String>) -> HeaderValue {
    HeaderValue::from_str(&content_type.unwrap_or_else(|| "application/octet-stream".to_string())).unwrap()
}

impl<B: RangeBody + Send + 'static> IntoResponse for RangedResponse<B> {
    fn into_response(self) -> Response {
        use RangedResponse::*;
        match self {
            Full { content_length, stream, content_type } => {
                let headers = [
                    ("Accept-Ranges", HeaderValue::from_static("bytes")),
                    ("Content-Length", content_length.0.into()),
                    ("Content-Type", content_type_header(content_type)),
                ];
                (StatusCode::OK, headers, stream).into_response()
            }
            Single { content_range, content_length, stream, content_type } => {
                let range = content_range
                    .bytes_range()
                    .map(|(start, end)| format!("bytes {}-{}/{}", start, end, content_length.0))
                    .unwrap();

                // No Content-Length header here: hyper derives it from the
                // stream's exact size hint.
                let headers = [
                    ("Accept-Ranges", HeaderValue::from_static("bytes")),
                    ("Content-Range", HeaderValue::from_str(&range).unwrap()),
                    ("Content-Type", content_type_header(content_type)),
                ];
                if content_length.0 == 0 {
                    (StatusCode::NO_CONTENT, headers, stream).into_response()
                } else if Some(content_length.0) != content_range.bytes_range().map(|(start, end)| end - start) {
                    (StatusCode::PARTIAL_CONTENT, headers, stream).into_response()
                } else {
                    (StatusCode::OK, headers, stream).into_response()
                }
            }
            Multiple { stream, boundary, content_type: _, content_length } => {
                // Known bug, kept for now: Content-Length is the length of the
                // whole body, not of the multipart payload.
                let headers = [
                    ("Accept-Ranges", HeaderValue::from_static("bytes")),
                    ("Content-Type", HeaderValue::from_str(&format!("multipart/byteranges; boundary={}", boundary)).unwrap()),
                    ("Content-Length", content_length.0.into()),
                ];
                (StatusCode::PARTIAL_CONTENT, headers, stream).into_response()
            }
        }
    }
}
