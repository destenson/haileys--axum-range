//! Unit tests carried over from upstream.

use std::io;
use std::path::PathBuf;
use std::str::FromStr;
use axum::http::{HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum_extra::headers::{ContentLength, ContentRange, Header, Range};
use bytes::Bytes;
use futures::{pin_mut, Stream, StreamExt};
use tokio::fs::File;

use crate::{Ranged, RangedResponse};
use crate::KnownSize;

async fn collect_stream(stream: impl Stream<Item = io::Result<Bytes>>) -> String {
    let mut string = String::new();
    pin_mut!(stream);
    while let Some(chunk) = stream.next().await.transpose().unwrap() {
        string += std::str::from_utf8(&chunk).unwrap();
    }
    string
}

async fn collect_body_stream(body: impl Stream<Item = Result<Bytes, axum::Error>>) -> String {
    let mut string = String::new();
    pin_mut!(body);
    while let Some(chunk) = body.next().await.transpose().unwrap() {
        string += std::str::from_utf8(&chunk).unwrap();
    }
    string
}

fn range(header: &str) -> Option<Range> {
    let val = HeaderValue::from_str(header).unwrap();
    Some(Range::decode(&mut [val].iter()).unwrap())
}

async fn body() -> KnownSize<File> {
    let file = PathBuf::from_str("test/fixture.txt").unwrap();
    KnownSize::file(file).await.unwrap()
}

#[tokio::test]
async fn test_full_response() {
    let ranged = Ranged::new(None, body().await, None);

    let r = ranged.try_respond().expect("try_respond should return Ok");
    let body = {
        let response = r.into_response();
        assert_eq!(StatusCode::OK, response.status());

        let head = response.headers();
        assert_eq!(Some(HeaderValue::from_static("bytes")).as_ref(), head.get("Accept-Ranges"));
        assert_eq!(Some(HeaderValue::from_static("54")).as_ref(), head.get("Content-Length"));
        // assert!(head.get("Content-Range").is_some());
        // assert_eq!(Some(HeaderValue::from_static("bytes 0-53/54")).as_ref(), head.get("Content-Range"));

        let b = response.into_body();
        b.into_data_stream()
    };

    let body = collect_body_stream(body).await;
    assert_eq!("Hello world this is a file to test range requests on!\n", body);
}

#[tokio::test]
async fn test_partial_response_1() {
    let ranged = Ranged::new(range("bytes=0-29"), body().await, None);

    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Single { content_range, content_length, stream, content_type: _ } => {
            assert_eq!(ContentLength(54), content_length);
            assert_eq!(ContentRange::bytes(0..30, 54).unwrap(), content_range);
            assert_eq!("Hello world this is a file to ", &collect_stream(stream).await);
        }
        _ => panic!("Expected a single range response"),
    }
}

#[tokio::test]
async fn test_partial_response_2() {
    let ranged = Ranged::new(range("bytes=30-53"), body().await, None);

    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Single { content_range, content_length, stream, content_type } => {
            println!("content-type: {:?}", content_type);
            assert_eq!(ContentLength(54), content_length);
            assert_eq!(ContentRange::bytes(30..54, 54).unwrap(), content_range);
            assert_eq!("test range requests on!\n", &collect_stream(stream).await);
        }
        _ => panic!("Expected a single range response"),
    }
}

#[tokio::test]
async fn test_unbounded_start_response() {
    // unbounded ranges in HTTP are actually a suffix

    let ranged = Ranged::new(range("bytes=-20"), body().await, None);

    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Single { content_range, content_length, stream, content_type: _ } => {
            assert_eq!(ContentLength(54), content_length);
            assert_eq!(ContentRange::bytes(34..54, 54).unwrap(), content_range);
            assert_eq!(" range requests on!\n", &collect_stream(stream).await);
        }
        _ => panic!("Expected a single range response"),
    }
}

#[tokio::test]
async fn test_unbounded_end_response() {
    let ranged = Ranged::new(range("bytes=40-"), body().await, None);

    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Single { content_range, content_length, stream, content_type: _ } => {
            assert_eq!(ContentLength(54), content_length);
            assert_eq!(ContentRange::bytes(40..54, 54).unwrap(), content_range);
            assert_eq!(" requests on!\n", &collect_stream(stream).await);
        }
        _ => panic!("Expected a single range response"),
    }
}

#[tokio::test]
async fn test_one_byte_response() {
    let ranged = Ranged::new(range("bytes=30-30"), body().await, None);

    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Single { content_range, content_length, stream, content_type: _ } => {
            assert_eq!(ContentLength(54), content_length);
            assert_eq!(ContentRange::bytes(30..31, 54).unwrap(), content_range);
            assert_eq!("t", &collect_stream(stream).await);
        }
        _ => panic!("Expected a single range response"),
    }
}

#[tokio::test]
async fn test_invalid_range() {
    let ranged = Ranged::new(range("bytes=30-29"), body().await, None);

    let err = ranged.try_respond().err().expect("try_respond should return Err");

    let expected_content_range = ContentRange::unsatisfied_bytes(54);
    assert_eq!(expected_content_range, err.0)
}

#[tokio::test]
async fn test_range_end_exceed_length() {
    let ranged = Ranged::new(range("bytes=30-99"), body().await, None);

    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Single { content_range, content_length, stream, content_type: _ } => {
            assert_eq!(ContentLength(54), content_length);
            assert_eq!(ContentRange::bytes(30..54, 54).unwrap(), content_range);
            assert_eq!("test range requests on!\n", &collect_stream(stream).await);
        }
        _ => panic!("Expected a single range response"),
    }
}

#[tokio::test]
async fn test_range_start_exceed_length() {
    let ranged = Ranged::new(range("bytes=99-"), body().await, None);

    let err = ranged.try_respond().err().expect("try_respond should return Err");

    let expected_content_range = ContentRange::unsatisfied_bytes(54);
    assert_eq!(expected_content_range, err.0)
}
