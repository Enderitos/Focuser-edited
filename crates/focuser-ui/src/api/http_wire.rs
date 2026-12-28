//! HTTP framing for the resident loopback API.
use std::fmt::Write as _;
use std::io::{self, BufRead, IoSlice, Read, Write};

const MAX_HEAD_BYTES: u64 = 32 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;

pub(super) struct RequestHead {
    request_line: String,
    pub(super) content_length: usize,
    pub(super) focuser_browser: Option<String>,
    pub(super) if_none_match: Option<String>,
    host: Option<Host>,
    pub(super) origin: Option<String>,
    pub(super) fetch_mode: Option<FetchMode>,
    pub(super) json_request: bool,
}

impl RequestHead {
    pub(super) fn method_and_path(&self) -> (&str, &str) {
        let mut parts = self.request_line.split_whitespace();
        (parts.next().unwrap_or(""), parts.next().unwrap_or(""))
    }

    pub(super) fn accepts_port(&self, port: u16) -> bool {
        match self.host {
            None | Some(Host::Loopback(None)) => true,
            Some(Host::Loopback(Some(requested))) => requested == port,
            Some(Host::Other) => false,
        }
    }
}

enum Host {
    Loopback(Option<u16>),
    Other,
}

impl Host {
    fn parse(value: &str) -> Self {
        let (name, port) = value
            .split_once(':')
            .map_or((value, None), |(name, port)| (name, Some(port)));
        if name != "127.0.0.1" && !name.eq_ignore_ascii_case("localhost") {
            return Self::Other;
        }
        match port {
            None => Self::Loopback(None),
            Some(port) => port
                .parse()
                .map_or(Self::Other, |port| Self::Loopback(Some(port))),
        }
    }
}

#[derive(PartialEq, Eq)]
pub(super) enum FetchMode {
    NoCors,
    Navigate,
    Other,
}

pub(super) fn read_head(reader: &mut impl BufRead) -> Option<RequestHead> {
    // A single budget covers the request line and all headers. Take borrows
    // the buffer, leaving any prefetched body bytes available to read_body.
    let mut reader = reader.take(MAX_HEAD_BYTES);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).ok()?;
    if !request_line.ends_with('\n') {
        return None;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?;
    let path = parts.next()?;
    if method.bytes().any(|b| !b.is_ascii_uppercase())
        || !path.starts_with('/')
        || !matches!(parts.next(), Some("HTTP/1.0" | "HTTP/1.1"))
        || parts.next().is_some()
    {
        return None;
    }

    let mut content_length = None;
    let mut focuser_browser = None;
    let mut if_none_match = None;
    let mut host = None;
    let mut origin = None;
    let mut fetch_mode = None;
    let mut json_request = None;
    let mut header = String::new();
    loop {
        header.clear();
        reader.read_line(&mut header).ok()?;
        if !header.ends_with('\n') {
            return None;
        }
        if matches!(header.as_str(), "\r\n" | "\n") {
            break;
        }
        let (name, value) = header.split_once(':')?;
        let name = name.trim_end();
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let length: usize = value.parse().ok()?;
            if length > MAX_BODY_BYTES || content_length.is_some_and(|previous| previous != length)
            {
                return None;
            }
            content_length = Some(length);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            // The official clients send fixed-length bodies. Reject ambiguous
            // framing instead of dispatching with a missing or partial body.
            return None;
        } else if name.eq_ignore_ascii_case("x-focuser-browser") {
            focuser_browser = Some(value.to_string());
        } else if name.eq_ignore_ascii_case("if-none-match") {
            if_none_match = Some(value.to_string());
        } else if name.eq_ignore_ascii_case("host") {
            if host.replace(Host::parse(value)).is_some() {
                return None;
            }
        } else if name.eq_ignore_ascii_case("origin") {
            if origin.replace(value.to_string()).is_some() {
                return None;
            }
        } else if name.eq_ignore_ascii_case("sec-fetch-mode") {
            let mode = match value {
                "no-cors" => FetchMode::NoCors,
                "navigate" => FetchMode::Navigate,
                _ => FetchMode::Other,
            };
            if fetch_mode.replace(mode).is_some() {
                return None;
            }
        } else if name.eq_ignore_ascii_case("content-type") {
            let mime = value.split(';').next()?.trim();
            if json_request
                .replace(mime.eq_ignore_ascii_case("application/json"))
                .is_some()
            {
                return None;
            }
        }
    }

    Some(RequestHead {
        request_line,
        content_length: content_length.unwrap_or(0),
        focuser_browser,
        if_none_match,
        host,
        origin,
        fetch_mode,
        json_request: json_request.unwrap_or(false),
    })
}

pub(super) fn read_body(reader: &mut impl Read, content_length: usize) -> io::Result<String> {
    if content_length == 0 {
        return Ok(String::new());
    }
    if content_length > MAX_BODY_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut buf = vec![0u8; content_length];
    reader.read_exact(&mut buf)?;
    String::from_utf8(buf).map_err(|_| io::ErrorKind::InvalidData.into())
}

pub(super) fn write_response(
    writer: &mut impl Write,
    status: &str,
    extra: &str,
    response_body: &str,
) -> io::Result<()> {
    let mut headers = String::with_capacity(status.len() + extra.len() + 128);
    headers.push_str("HTTP/1.1 ");
    headers.push_str(status);
    headers.push_str("\r\n");
    headers.push_str(extra);
    // A 304 has no body, and must not claim a length the full answer lacks.
    if !status.starts_with("304") {
        let _ = write!(
            headers,
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            response_body.len()
        );
    }
    headers.push_str("Connection: close\r\n\r\n");

    if response_body.is_empty() {
        writer.write_all(headers.as_bytes())?;
    } else {
        write_head_and_body(writer, headers.as_bytes(), response_body.as_bytes())?;
    }
    writer.flush()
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
