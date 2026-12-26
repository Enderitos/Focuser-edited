//! HTTP framing for the resident loopback API.
use std::io::{BufRead, Read, Write};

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
        let parts: Vec<&str> = self.request_line.split_whitespace().collect();
        (
            parts.first().copied().unwrap_or(""),
            parts.get(1).copied().unwrap_or(""),
        )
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
        if let Some((name, value)) = header.split_once(':')
            && name.trim().eq_ignore_ascii_case("if-none-match")
        {
            if_none_match = Some(value.trim().to_string());
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("origin") {
                origin = Some(value.trim().to_string());
            }
            if name.eq_ignore_ascii_case("content-type") {
                json_request = value.trim().eq_ignore_ascii_case("application/json");
            }
        }
        // Case-insensitive header name match for X-Focuser-Browser
        if let Some(pos) = header.to_lowercase().find("x-focuser-browser:") {
            let val_start = pos + "x-focuser-browser:".len();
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
    // Read body if present
    let mut body = String::new();
    if content_length > 0 {
        let mut buf = vec![0u8; content_length];
        let _ = reader.read_exact(&mut buf);
        body = String::from_utf8_lossy(&buf).to_string();
    }
    body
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

    let response = format!(
        "HTTP/1.1 {status}\r\n\
         {extra}\
         {content}\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
         Access-Control-Allow-Headers: Content-Type\r\n\
         Connection: close\r\n\
         \r\n\
         {response_body}"
    );

    let _ = writer.write_all(response.as_bytes());
    let _ = writer.flush();
}
