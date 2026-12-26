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
    for (label, input) in [
        (
            "parse_rules",
            "GET /api/rules HTTP/1.1\r\nHost: 127.0.0.1:17549\r\nX-Focuser-Browser: Chrome\r\nIf-None-Match: \"test\"\r\nConnection: close\r\n\r\n",
        ),
        (
            "parse_show",
            "POST /api/show HTTP/1.1\r\nHost: 127.0.0.1:17549\r\noRiGiN: moz-extension://example\r\nContent-Type: application/json\r\nContent-Length: 2\r\nX-Focuser-Browser: Firefox\r\n\r\n{}",
        ),
    ] {
        let stats = measure(|| {
            let mut reader = BufReader::new(black_box(input.as_bytes()));
            let head = http_wire::read_head(&mut reader).unwrap();
            let body = http_wire::read_body(&mut reader, head.content_length);
            black_box(head.method_and_path());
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
    }

    let large = format!(
        "{{\"blocked_domains\":[{}\"last.example\"]}}",
        "\"a.example\",".repeat(5000)
    );
    let mut output = vec![0; large.len() + 1024];
    let extra = "ETag: \"test\"\r\nCache-Control: no-cache\r\n";
    for (label, status, body) in [
        ("rules_200_small", "200 OK", "{}"),
        ("rules_200_large", "200 OK", large.as_str()),
        ("rules_304", "304 Not Modified", ""),
    ] {
        let stats = measure(|| {
            let mut writer = Cursor::new(output.as_mut_slice());
            http_wire::write_response(
                &mut writer,
                black_box(status),
                black_box(extra),
                black_box(body),
            );
            black_box(writer.position());
            black_box(&output);
        });
        println!(
            "{label}: {} allocations, {} allocated bytes/response",
            stats.calls, stats.bytes
        );
    }
}
