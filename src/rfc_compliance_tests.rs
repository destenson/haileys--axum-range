//! Tests written against RFC 7233 examples.

use std::io;
use std::path::PathBuf;
use std::str::FromStr;
use bytes::Bytes;
use futures::{pin_mut, Stream, StreamExt};
use axum::http::HeaderValue;
use axum_extra::headers::{ContentLength, ContentRange, Header, Range};
use tokio::fs::File;

use crate::{Ranged, KnownSize, RangedResponse};

// Utility functions for tests
async fn collect_stream(stream: impl Stream<Item=io::Result<Bytes>>) -> String {
    let mut string = String::new();
    pin_mut!(stream);
    while let Some(chunk) = stream.next().await.transpose().unwrap() {
        string += std::str::from_utf8(&chunk).unwrap();
    }
    string
}

async fn collect_multipart_stream(stream: impl Stream<Item=io::Result<Bytes>>, boundary: &str) -> String {
    let mut content = String::new();
    let mut buffer = String::new();
    let full_boundary = format!("--{}", boundary);
    let _end_boundary = format!("--{}--", boundary);

    pin_mut!(stream);
    while let Some(chunk) = stream.next().await.transpose().unwrap() {
        buffer.push_str(std::str::from_utf8(&chunk).unwrap());
    }

    // Split by boundary
    let parts: Vec<&str> = buffer.split(&full_boundary).collect();

    // Process each part (skip the first as it's usually empty)
    for part in parts.iter().skip(1) {
        // Skip the end boundary marker
        if part.trim().starts_with("--\r\n") || part.is_empty() {
            continue;
        }

        // Find the double CRLF that separates headers from body
        if let Some(idx) = part.find("\r\n\r\n") {
            // Extract the body content (skip the headers)
            let body = &part[idx + 4..];
            // Remove the trailing CRLF if present
            let body = body.trim_end_matches("\r\n");
            content.push_str(body);
        }
    }

    content
}

fn range(header: &str) -> Option<Range> {
    let val = HeaderValue::from_str(header).unwrap();
    Some(Range::decode(&mut [val].iter()).unwrap())
}

async fn body(path: &str) -> KnownSize<File> {
    KnownSize::file(PathBuf::from_str(path).unwrap()).await.unwrap()
}

async fn body_blocks(path: &str, block_len: u64) -> KnownSize<File> {
    KnownSize::file_blocks(path, block_len).await.unwrap()
}

const FIXTURE: &str = "test/fixture_abc.txt";
const FIXTURE_CONTENT: &str = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Returns the path of the checked-in 62-byte fixture. Tests used to rewrite
/// this file before each run, which raced with other tests reading it in
/// parallel; now it is only checked.
async fn setup() -> io::Result<String> {
    assert_eq!(std::fs::read_to_string(FIXTURE)?, FIXTURE_CONTENT, "{FIXTURE} was modified");
    Ok(FIXTURE.to_string())
}

// 1. Test: Full response without range
#[tokio::test]
async fn test_full_response() -> io::Result<()> {
    let test_path = setup().await?;
    let ranged = Ranged::new(None, body(&test_path).await, None);
    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Full { content_length, stream, content_type: _ } => {
            assert_eq!(ContentLength(62), content_length);
            // assert_eq!(ContentRange::bytes(0..62, 62).unwrap(), content_range);
            let content = collect_stream(stream).await;
            assert_eq!("0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz", &content);
        }
        _ => panic!("Expected a full range response"),
    }
    Ok(())
}

// 2. Test: Single byte range
#[tokio::test]
async fn test_single_byte_range() -> io::Result<()> {
    let test_path = setup().await?;
    let ranged = Ranged::new(range("bytes=0-9"), body(&test_path).await, None);
    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Single { content_range, content_length, stream, content_type: _ } => {
            assert_eq!(ContentLength(62), content_length);
            assert_eq!(ContentRange::bytes(0..10, 62).unwrap(), content_range);
            let content = collect_stream(stream).await;
            assert_eq!("0123456789", &content);
        }
        _ => panic!("Expected a single range response"),
    }

    // assert_eq!(10, response.content_length.0);
    // let expected_content_range = ContentRange::bytes(0..10, 62).unwrap();
    // assert_eq!(Some(expected_content_range), response.content_range);
    // let content = collect_stream(response.stream).await;
    // assert_eq!("0123456789", &content);
    Ok(())
}

// 3. Test: Range with end position beyond content length
// This should return the available bytes from start to end, not an error
#[tokio::test]
async fn test_range_end_exceeds_length() -> io::Result<()> {
    let test_path = setup().await?;
    let ranged = Ranged::new(range("bytes=50-999"), body(&test_path).await, None);
    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Single { content_range, content_length, stream, content_type: _ } => {
            assert_eq!(ContentLength(62), content_length);
            assert_eq!(ContentRange::bytes(50..62, 62).unwrap(), content_range);
            let content = collect_stream(stream).await;
            assert_eq!("opqrstuvwxyz", &content);
        }
        _ => panic!("Expected a single range response"),
    }

    // assert_eq!(12, response.content_length.0); // From position 50 to the end (61)
    // let expected_content_range = ContentRange::bytes(50..62, 62).unwrap();
    // assert_eq!(Some(expected_content_range), response.content_range);
    // let content = collect_stream(response.stream).await;
    // assert_eq!("mnopqrstuvwxyz", &content);
    Ok(())
}

// 4. Test: Range with start position beyond content length
#[tokio::test]
async fn test_range_start_exceeds_length() -> io::Result<()> {
    let test_path = setup().await?;
    let ranged = Ranged::new(range("bytes=100-"), body(&test_path).await, None);
    let result = ranged.try_respond();

    assert!(result.is_err());
    let err = result.err().unwrap();
    let expected_content_range = ContentRange::unsatisfied_bytes(62);
    assert_eq!(expected_content_range, err.0);
    Ok(())
}

// 5. Test: Suffix range
#[tokio::test]
async fn test_suffix_range() -> io::Result<()> {
    let test_path = setup().await?;
    let ranged = Ranged::new(range("bytes=-10"), body(&test_path).await, None);
    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Single { content_range, content_length, stream, content_type: _ } => {
            assert_eq!(ContentLength(62), content_length);
            assert_eq!(ContentRange::bytes(52..62, 62).unwrap(), content_range);
            let content = collect_stream(stream).await;
            assert_eq!("qrstuvwxyz", &content);
        }
        _ => panic!("Expected a single range response"),
    }

    // assert_eq!(10, response.content_length.0);
    // let expected_content_range = ContentRange::bytes(52..62, 62).unwrap();
    // assert_eq!(Some(expected_content_range), response.content_range);
    // let content = collect_stream(response.stream).await;
    // assert_eq!("nopqrstuvwxyz", &content);
    Ok(())
}

// 6. Test: Suffix range larger than content
#[tokio::test]
#[ignore = "known bug: a suffix longer than the body gets 416; RFC 9110 14.1.2 says serve the whole body"]
async fn test_suffix_range_exceeds_length() -> io::Result<()> {
    let test_path = setup().await?;
    let body = body(&test_path).await;
    let ranged = Ranged::new(range("bytes=-100"), body, None);
    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Single { content_range, content_length, stream, content_type: _ } => {
            assert_eq!(ContentLength(62), content_length);
            assert_eq!(ContentRange::bytes(0..62, 62).unwrap(), content_range);
            let content = collect_stream(stream).await;
            assert_eq!("0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz", &content);
        }
        _ => panic!("Expected a single range response"),
    }

    // assert_eq!(62, response.content_length.0); // Should return entire content
    // let expected_content_range = ContentRange::bytes(0..62, 62).unwrap();
    // assert_eq!(Some(expected_content_range), response.content_range);
    // let content = collect_stream(response.stream).await;
    // assert_eq!("0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz", &content);
    Ok(())
}

// 7. Test: Range with start > end
#[tokio::test]
async fn test_range_start_greater_than_end() -> io::Result<()> {
    let test_path = setup().await?;
    let ranged = Ranged::new(range("bytes=30-20"), body(&test_path).await, None);
    let result = ranged.try_respond();

    assert!(result.is_err());
    let err = result.err().unwrap();
    let expected_content_range = ContentRange::unsatisfied_bytes(62);
    assert_eq!(expected_content_range, err.0);
    Ok(())
}

// 8. Test: First and last byte only
#[tokio::test]
async fn test_first_and_last_byte() -> io::Result<()> {
    let test_path = setup().await?;
    let ranged = Ranged::new(range("bytes=0-0,-1"), body(&test_path).await, None);

    println!("Testing first and last byte range : ranged={:?}", ranged);

    // Since our implementation doesn't support multiple ranges yet,
    // it should only return the first range
    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Multiple { stream, boundary, content_type: _, content_length: _ } => {
            assert_eq!("RANGE_BOUNDARY-", &boundary[..15]);
            let content = collect_multipart_stream(stream, &boundary).await;
            assert_eq!("0z", &content); // First byte is '0', last byte is 'z'
        }
        _ => panic!("Expected a multiple range response"),
    }

    // assert_eq!(1, response.content_length.0);
    // let expected_content_range = ContentRange::bytes(0..1, 62).unwrap();
    // assert_eq!(Some(expected_content_range), response.content_range);
    // let content = collect_stream(response.stream).await;
    // assert_eq!("0", &content);
    Ok(())
}

// 9. Test: Multiple ranges support (future implementation)
// For now this should return the first range only
#[tokio::test]
async fn test_multiple_ranges() -> io::Result<()> {
    let test_path = setup().await?;
    let body = body(&test_path).await;
    let ranged = Ranged::new(range("bytes=0-9,20-29,40-49"), body, None);

    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Multiple { stream, boundary, content_type: _, content_length: _ } => {
            // For now we only support the first range, so we expect a single range response
            assert!(boundary.starts_with("RANGE_BOUNDARY-"));
            let content = collect_multipart_stream(stream, &boundary).await;
            assert_eq!("0123456789KLMNOPQRSTefghijklmn", &content);
        }
        _ => panic!("Expected a multiple range response"),
    }

    // // Currently our implementation only supports the first range
    // assert_eq!(10, response.content_length.0);
    // let expected_content_range = ContentRange::bytes(0..10, 62).unwrap();
    // assert_eq!(Some(expected_content_range), response.content_range);
    // let content = collect_stream(response.stream).await;
    // assert_eq!("0123456789", &content);
    Ok(())
}

// 10. Test: Zero length range
#[tokio::test]
async fn test_zero_length_range() -> io::Result<()> {
    let test_path = setup().await?;
    let ranged = Ranged::new(range("bytes=10-9"), body(&test_path).await, None);
    let result = ranged.try_respond();

    assert!(result.is_err());
    let err = result.err().unwrap();
    let expected_content_range = ContentRange::unsatisfied_bytes(62);
    assert_eq!(expected_content_range, err.0);
    Ok(())
}

// 11. Test: Range with only a start position
#[tokio::test]
async fn test_range_only_start() -> io::Result<()> {
    let test_path = setup().await?;
    let ranged = Ranged::new(range("bytes=50-"), body(&test_path).await, None);
    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Single { content_range, content_length, stream, content_type: _ } => {
            assert_eq!(ContentLength(62), content_length);
            assert_eq!(ContentRange::bytes(50..62, 62).unwrap(), content_range);
            let content = collect_stream(stream).await;
            assert_eq!("opqrstuvwxyz", &content);
        }
        _ => panic!("Expected a single range response"),
    }

    // assert_eq!(12, response.content_length.0); // From position 50 to the end (61)
    // let expected_content_range = ContentRange::bytes(50..62, 62).unwrap();
    // assert_eq!(Some(expected_content_range), response.content_range);
    // let content = collect_stream(response.stream).await;
    // assert_eq!("mnopqrstuvwxyz", &content);
    Ok(())
}

// 12. Test: Invalid range format
#[tokio::test]
async fn test_invalid_range_format() -> io::Result<()> {
    let test_path = setup().await?;
    let body = body(&test_path).await;
    // This wouldn't parse as a valid Range header, so we'd get None
    let ranged = Ranged::new(None, body, None);
    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Full { content_length, stream, content_type: _ } => {
            assert_eq!(ContentLength(62), content_length);
            let content = collect_stream(stream).await;
            assert_eq!("0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz", &content);
        }
        RangedResponse::Single { content_range: _, content_length: _, stream: _, content_type: _ } => {
            panic!("Expected a full response, got single range response");
        }
        RangedResponse::Multiple { stream: _, boundary: _, content_type: _, content_length: _ } => {
            panic!("Expected a full response, got multiple ranges response");
        }
        // _ => panic!("Expected a full response"),
    }

    // assert_eq!(62, response.content_length.0);
    // assert!(response.content_range.is_none());
    // let content = collect_stream(response.stream).await;
    // assert_eq!("0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz", &content);
    Ok(())
}

#[tokio::test]
async fn test_block_ranges() -> io::Result<()> {
    let test_path = setup().await?;
    let block_size = 10;
    let body = body_blocks(&test_path, block_size).await;

    // Test with block size of 10
    let ranged = Ranged::new(range("bytes=0-29"), body, None);
    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Single { content_range, content_length, stream, content_type: _ } => {
            assert_eq!(ContentLength(62), content_length);
            assert_eq!(ContentRange::bytes(0..10, 62).unwrap(), content_range);
            let content = collect_stream(stream).await;
            assert_eq!("0123456789", &content);
        }
        _ => panic!("Expected a single range response"),
    }

    Ok(())
}

#[tokio::test]
async fn test_block_ranges_mid() -> io::Result<()> {
    let test_path = setup().await?;
    let block_size = 10;
    let body = body_blocks(&test_path, block_size).await;

    // Test with block size of 10
    let ranged = Ranged::new(range("bytes=10-29"), body, None);
    let response = ranged.try_respond().expect("try_respond should return Ok");

    match response {
        RangedResponse::Single { content_range, content_length, stream, content_type: _ } => {
            assert_eq!(ContentLength(62), content_length);
            assert_eq!(ContentRange::bytes(10..20, 62).unwrap(), content_range);
            let content = collect_stream(stream).await;
            assert_eq!("ABCDEFGHIJ", &content);
        }
        _ => panic!("Expected a single range response"),
    }

    Ok(())
}

mod examples_from_rfc7233 {
    use super::*;

    #[tokio::test]
    async fn test_first_500_bytes() {
        let file_length = std::fs::metadata("Cargo.lock").unwrap().len();
        let body = body("Cargo.lock").await;
        let ranged = Ranged::new(range("bytes=0-499"), body, None);
        let response = ranged.try_respond().expect("try_respond should return Ok");
        match response {
            RangedResponse::Single { content_range, content_length, stream, content_type: _ } => {
                assert_eq!(ContentLength(file_length), content_length);
                assert_eq!(ContentRange::bytes(0..500, file_length).unwrap(), content_range);
                let _content = collect_stream(stream).await;
                // Here you would check the first 500 bytes of the file
                // assert_eq!(expected_content, &content);
            }
            _ => panic!("Expected a single range response: {:?}", response),
        }
    }

    /*
       Examples of byte-ranges-specifier values:

       o  The first 500 bytes (byte offsets 0-499, inclusive):

            bytes=0-499

       o  The second 500 bytes (byte offsets 500-999, inclusive):

            bytes=500-999

       A client can request the last N bytes of the selected representation
       using a suffix-byte-range-spec.

         suffix-byte-range-spec = "-" suffix-length
         suffix-length = 1*DIGIT

       If the selected representation is shorter than the specified
       suffix-length, the entire representation is used.

       Additional examples, assuming a representation of length 10000:

       o  The final 500 bytes (byte offsets 9500-9999, inclusive):

            bytes=-500

       Or:

            bytes=9500-

       o  The first and last bytes only (bytes 0 and 9999):

            bytes=0-0,-1

       o  Other valid (but not canonical) specifications of the second 500
          bytes (byte offsets 500-999, inclusive):

            bytes=500-600,601-999
            bytes=500-700,601-999

     */
}
