//! Standalone wire tests and allocation benchmark using the standard allocator.
#[path = "../src/api/http_wire.rs"]
mod http_wire;

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    hint::black_box,
    io::{BufReader, Cursor},
};

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Allocations {
    calls: usize,
    bytes: usize,
}

thread_local! {
    static MEASURING: Cell<Option<Allocations>> = const { Cell::new(None) };
}

fn record(size: usize) {
    let _ = MEASURING.try_with(|slot| {
        if let Some(mut counts) = slot.get() {
            counts.calls += 1;
            counts.bytes += size;
            slot.set(Some(counts));
        }
    });
}

struct CountingAllocator;

// SAFETY: Each allocator operation forwards its original arguments to System.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        record(size);
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn measure(mut run: impl FnMut()) -> Allocations {
    const REQUESTS: usize = 1000;
    run(); // Warm up outside the measurement.
    MEASURING.set(Some(Allocations::default()));
    for _ in 0..REQUESTS {
        run();
    }
    let total = MEASURING.take().unwrap();
    assert_eq!(total.calls % REQUESTS, 0);
    assert_eq!(total.bytes % REQUESTS, 0);
    Allocations {
        calls: total.calls / REQUESTS,
        bytes: total.bytes / REQUESTS,
    }
}

#[test]
fn allocation_benchmark() {
    for (label, input, max_calls, max_bytes) in [
        (
            "parse_rules",
            "GET /api/rules HTTP/1.1\r\nHost: 127.0.0.1:17549\r\nX-Focuser-Browser: Chrome\r\nIf-None-Match: \"test\"\r\nSec-Fetch-Mode: cors\r\nConnection: close\r\n\r\n",
            6,
            8340,
        ),
        (
            "parse_show",
            "POST /api/show HTTP/1.1\r\nHost: 127.0.0.1:17549\r\noRiGiN: moz-extension://example\r\nContent-Type: application/json\r\nContent-Length: 2\r\nX-Focuser-Browser: Firefox\r\n\r\n{}",
            7,
            8380,
        ),
    ] {
        let stats = measure(|| {
            let mut reader = BufReader::new(black_box(input.as_bytes()));
            let head = http_wire::read_head(&mut reader).unwrap();
            let body = http_wire::read_body(&mut reader, head.content_length).unwrap();
            black_box(head.method_and_path());
            black_box(head.accepts_port(17549));
            black_box(&head.fetch_mode);
            black_box((
                &head.origin,
                &head.focuser_browser,
                &head.if_none_match,
                head.json_request,
            ));
            black_box(body);
        });
        println!(
            "{label}: {} allocations, {} allocated bytes/request",
            stats.calls, stats.bytes
        );
        assert!(
            stats.calls <= max_calls && stats.bytes <= max_bytes,
            "{label}: {stats:?}"
        );
    }

    let large = format!(
        "{{\"blocked_domains\":[{}\"last.example\"]}}",
        "\"a.example\",".repeat(5000)
    );
    let mut output = vec![0; large.len() + 1024];
    let extra = "ETag: \"test\"\r\nCache-Control: no-cache\r\n\
                 Access-Control-Allow-Origin: chrome-extension://jpnhbpbcmagoonmaleppldmcnaibkbmj\r\n\
                 Vary: Origin\r\n";
    for (label, status, body, max_calls) in [
        ("rules_200_small", "200 OK", "{}", 2),
        ("rules_200_large", "200 OK", large.as_str(), 2),
        ("rules_304", "304 Not Modified", "", 1),
    ] {
        let stats = measure(|| {
            let mut writer = Cursor::new(output.as_mut_slice());
            http_wire::write_response(
                &mut writer,
                black_box(status),
                black_box(extra),
                black_box(body),
            )
            .unwrap();
            black_box(writer.position());
            black_box(&output);
        });
        println!(
            "{label}: {} allocations, {} allocated bytes/response",
            stats.calls, stats.bytes
        );
        assert!(
            stats.calls <= max_calls && stats.bytes < 1024,
            "{label}: {stats:?}"
        );
    }
}

#[test]
fn parsing_preserves_header_matching_and_body_bytes() {
    let mut input = &b" POST\t/api/show HTTP/1.1\r\n\
        CoNtEnT-LeNgTh: 3\r\ncontent-length: 3\r\n\
        ORIGIN: moz-extension://example\r\nContent-Type: APPLICATION/JSON\r\n\
        If-None-Match : \"first\"\r\nIF-NONE-MATCH: \"last\"\r\n\
        X-FoCuSeR-BrOwSeR: Chrome\r\nX-Other: caf\xc3\xa9 X-Focuser-Browser: Firefox\r\n\r\n\
        abcignored"[..];
    let head = http_wire::read_head(&mut input).unwrap();
    assert_eq!(head.method_and_path(), ("POST", "/api/show"));
    assert_eq!(head.origin.as_deref(), Some("moz-extension://example"));
    assert!(head.json_request);
    assert_eq!(head.if_none_match.as_deref(), Some("\"last\""));
    assert_eq!(head.focuser_browser.as_deref(), Some("Chrome"));
    assert_eq!(
        http_wire::read_body(&mut input, head.content_length).unwrap(),
        "abc"
    );
    assert_eq!(input, b"ignored");
    assert_eq!(http_wire::read_body(&mut &b"{}"[..], 2).unwrap(), "{}");
}

#[test]
fn incomplete_or_oversized_frames_are_discarded() {
    use std::io::ErrorKind;
    for request in [
        "GET /api/rules HTTP/1.1\r\nX-Focuser-Browser: Chrome\r\n",
        "POST /api/show HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n",
        "POST /api/show HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
        "POST /api/show HTTP/1.1\r\nContent-Length: 1048577\r\n\r\n",
    ] {
        assert!(http_wire::read_head(&mut request.as_bytes()).is_none());
    }
    let large = format!(
        "GET /api/rules HTTP/1.1\r\nX-Other: {}\r\n\r\n",
        "x".repeat(33 * 1024)
    );
    assert!(http_wire::read_head(&mut large.as_bytes()).is_none());
    assert_eq!(
        http_wire::read_body(&mut &b"{}"[..], 3).unwrap_err().kind(),
        ErrorKind::UnexpectedEof
    );
    assert_eq!(
        http_wire::read_body(&mut &b"\xff"[..], 1)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidData
    );
}

#[test]
fn partial_reads_follow_the_message_boundary() {
    let request = b"POST /api/blocked HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}";
    let mut reader = BufReader::with_capacity(2, request.as_slice());
    let head = http_wire::read_head(&mut reader).unwrap();
    assert_eq!(head.method_and_path(), ("POST", "/api/blocked"));
    assert_eq!(
        http_wire::read_body(&mut reader, head.content_length).unwrap(),
        "{}"
    );
}

#[test]
fn broken_pipe_is_reported_without_replaying_the_response() {
    use std::io::{self, Write};
    struct Disconnected(usize);
    impl Write for Disconnected {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            self.0 += 1;
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            panic!("must not flush a failed response")
        }
    }
    let mut stream = Disconnected(0);
    let error = http_wire::write_response(&mut stream, "200 OK", "", "{}").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(stream.0, 1);
}

#[test]
fn response_bytes_survive_interrupted_and_partial_writes() {
    use std::io::{self, IoSlice, Write};

    #[derive(Default)]
    struct ShortWriter {
        bytes: Vec<u8>,
        writes: usize,
        flushed: bool,
    }

    impl Write for ShortWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.write_vectored(&[IoSlice::new(bytes)])
        }

        fn write_vectored(&mut self, buffers: &[IoSlice<'_>]) -> io::Result<usize> {
            self.writes += 1;
            if self.writes == 1 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let remaining: usize = buffers.iter().map(|buffer| buffer.len()).sum();
            let count = if buffers.len() > 1 {
                // Leave part of the body unwritten after crossing the slice boundary.
                (buffers[0].len() + 1).min(remaining)
            } else {
                remaining.min(7)
            };
            let mut left = count;
            for buffer in buffers {
                let take = buffer.len().min(left);
                self.bytes.extend_from_slice(&buffer[..take]);
                left -= take;
            }
            Ok(count)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushed = true;
            Ok(())
        }
    }

    let connection_close = "Connection: close\r\n\r\n";
    let etag = "ETag: \"test\"\r\nCache-Control: no-cache\r\n";
    let json = "Content-Type: application/json\r\n";
    let redirect = "Location: https://example.test/\r\n";
    for (status, extra, body, expected) in [
        (
            "200 OK",
            etag,
            "{\"site\":\"café.example\"}",
            format!(
                "HTTP/1.1 200 OK\r\n{etag}{json}Content-Length: 24\r\n{connection_close}{{\"site\":\"café.example\"}}"
            ),
        ),
        (
            "304 Not Modified",
            etag,
            "",
            format!("HTTP/1.1 304 Not Modified\r\n{etag}{connection_close}"),
        ),
        (
            "302 Found",
            redirect,
            "",
            format!(
                "HTTP/1.1 302 Found\r\n{redirect}{json}Content-Length: 0\r\n{connection_close}"
            ),
        ),
        (
            "204 No Content",
            "",
            "",
            format!("HTTP/1.1 204 No Content\r\n{json}Content-Length: 0\r\n{connection_close}"),
        ),
    ] {
        let mut writer = ShortWriter::default();
        http_wire::write_response(&mut writer, status, extra, body).unwrap();
        assert_eq!(String::from_utf8(writer.bytes).unwrap(), expected);
        assert!(writer.flushed && writer.writes > 2);
    }
}
