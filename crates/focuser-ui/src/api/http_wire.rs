//! HTTP framing for the resident loopback API.
use std::io::{self, BufRead, IoSlice, Read, Write};

pub(super) struct RequestHead {
    request_line: String,
    pub(super) content_length: usize,
    pub(super) focuser_browser: Option<String>,
    pub(super) if_none_match: Option<String>,
    pub(super) origin: Option<String>,
    pub(super) json_request: bool,
}

impl RequestHead {
    pub(super) fn method_and_path(&self) -> (&str, &str) {
        let mut parts = self.request_line.split_whitespace();
        (parts.next().unwrap_or(""), parts.next().unwrap_or(""))
    }
}

pub(super) fn read_head(reader: &mut impl BufRead) -> Option<RequestHead> {
    // Read request line
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return None;
    }

    // Read headers, extract Content-Length, X-Focuser-Browser and If-None-Match
    let mut content_length: usize = 0;
    let mut focuser_browser: Option<String> = None;
    let mut if_none_match: Option<String> = None;
    let mut origin = None;
    let mut json_request = false;
    let mut header = String::new();
    loop {
        header.clear();
        if reader.read_line(&mut header).unwrap_or(0) == 0 {
            break;
        }
        if header.trim().is_empty() {
            break;
        }
        if let Some(val) = header.strip_prefix("Content-Length:") {
            content_length = val.trim().parse().unwrap_or(0);
        }
        if let Some(val) = header.strip_prefix("content-length:") {
            content_length = val.trim().parse().unwrap_or(0);
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.trim().eq_ignore_ascii_case("if-none-match") {
                if_none_match = Some(value.trim().to_string());
            }
            if name.eq_ignore_ascii_case("origin") {
                origin = Some(value.trim().to_string());
            }
            if name.eq_ignore_ascii_case("content-type") {
                json_request = value.trim().eq_ignore_ascii_case("application/json");
            }
        }
        // Keep the legacy substring match and Unicode fallback. The normal
        // ASCII path avoids allocating a lowercase copy of every header.
        const BROWSER_HEADER: &str = "x-focuser-browser:";
        let browser_offset = if header.is_ascii() {
            header
                .as_bytes()
                .windows(BROWSER_HEADER.len())
                .position(|candidate| candidate.eq_ignore_ascii_case(BROWSER_HEADER.as_bytes()))
        } else {
            header.to_lowercase().find(BROWSER_HEADER)
        };
        if let Some(pos) = browser_offset {
            let val_start = pos + BROWSER_HEADER.len();
            if val_start < header.len() {
                focuser_browser = Some(header[val_start..].trim().to_string());
            }
        }
    }

    Some(RequestHead {
        request_line,
        content_length,
        focuser_browser,
        if_none_match,
        origin,
        json_request,
    })
}

pub(super) fn read_body(reader: &mut impl Read, content_length: usize) -> String {
    if content_length == 0 {
        return String::new();
    }
    let mut buf = vec![0u8; content_length];
    let _ = reader.read_exact(&mut buf);
    String::from_utf8(buf)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

pub(super) fn write_response(
    writer: &mut impl Write,
    status: &str,
    extra: &str,
    response_body: &str,
) {
    // A 304 has no body, and must not claim a length the full answer lacks.
    let content = if status.starts_with("304") {
        String::new()
    } else {
        format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            response_body.len()
        )
    };

    let headers = format!(
        "HTTP/1.1 {status}\r\n\
         {extra}\
         {content}\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
         Access-Control-Allow-Headers: Content-Type\r\n\
         Connection: close\r\n\
         \r\n"
    );

    if response_body.is_empty() {
        let _ = writer.write_all(headers.as_bytes());
    } else {
        let _ = write_head_and_body(writer, headers.as_bytes(), response_body.as_bytes());
    }
    let _ = writer.flush();
}

// On TCP the headers and existing body can go in the same vectored write.
// Advance past any bytes already sent, including writes split across slices.
fn write_head_and_body(writer: &mut impl Write, head: &[u8], body: &[u8]) -> io::Result<()> {
    let mut slices = [IoSlice::new(head), IoSlice::new(body)];
    let mut pending = &mut slices[..];
    while !pending.is_empty() {
        match writer.write_vectored(pending) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => IoSlice::advance_slices(&mut pending, written),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
