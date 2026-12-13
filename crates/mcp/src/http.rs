//! Just enough HTTP/1.1 for MCP's Streamable HTTP transport: requests with a `Content-Length`
//! or chunked body, keep-alive, and plain responses.

use std::io::{self, BufRead, Read, Write};

const MAX_LINE: usize = 8 * 1024;
const MAX_HEADERS: usize = 100;

#[derive(Debug)]
pub struct Request {
    pub method: String,
    /// Path without the query string.
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The client asked to close the connection after this request (or speaks HTTP/1.0).
    pub close: bool,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// Not HTTP or not acceptable; answered with this status before closing.
    Bad(u16, &'static str),
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

/// Reads one line ending in CRLF (or LF), without it.
fn read_line<R: BufRead>(r: &mut R) -> Result<Option<String>, Error> {
    let mut buf = Vec::new();
    let n = r.take(MAX_LINE as u64 + 1).read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    if !buf.ends_with(b"\n") {
        return Err(if buf.len() > MAX_LINE { Error::Bad(431, "Header too long") } else { Error::Io(eof()) });
    }
    buf.pop();
    if buf.ends_with(b"\r") {
        buf.pop();
    }
    String::from_utf8(buf).map(Some).map_err(|_| Error::Bad(400, "Bad header encoding"))
}

fn eof() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed mid-request")
}

/// Reads the next request; `None` when the client closed the connection between requests.
pub fn read_request<R: BufRead>(r: &mut R, max_body: usize) -> Result<Option<Request>, Error> {
    // Tolerate blank lines before a request (RFC 9112 §2.2).
    let line = loop {
        match read_line(r)? {
            None => return Ok(None),
            Some(l) if l.is_empty() => continue,
            Some(l) => break l,
        }
    };
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Error::Bad(400, "Bad request line"));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(Error::Bad(505, "HTTP version not supported"));
    }
    let mut headers = Vec::new();
    loop {
        let Some(l) = read_line(r)? else { return Err(Error::Io(eof())) };
        if l.is_empty() {
            break;
        }
        if headers.len() >= MAX_HEADERS {
            return Err(Error::Bad(431, "Too many headers"));
        }
        let Some((k, v)) = l.split_once(':') else { return Err(Error::Bad(400, "Bad header")) };
        headers.push((k.trim().to_owned(), v.trim().to_owned()));
    }
    let mut req = Request {
        method: method.to_owned(),
        path: target.split('?').next().unwrap_or("/").to_owned(),
        headers,
        body: Vec::new(),
        close: false,
    };
    let conn = req.header("connection").unwrap_or("").to_ascii_lowercase();
    req.close = conn.contains("close") || (version == "HTTP/1.0" && !conn.contains("keep-alive"));
    let chunked = req.header("transfer-encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked"));
    if chunked {
        req.body = read_chunked(r, max_body)?;
    } else if let Some(len) = req.header("content-length") {
        let len: usize = len.parse().map_err(|_| Error::Bad(400, "Bad Content-Length"))?;
        if len > max_body {
            return Err(Error::Bad(413, "Request too large"));
        }
        req.body = vec![0; len];
        r.read_exact(&mut req.body)?;
    }
    Ok(Some(req))
}

fn read_chunked<R: BufRead>(r: &mut R, max_body: usize) -> Result<Vec<u8>, Error> {
    let mut body = Vec::new();
    loop {
        let Some(size_line) = read_line(r)? else { return Err(Error::Io(eof())) };
        let size = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size, 16).map_err(|_| Error::Bad(400, "Bad chunk size"))?;
        if size == 0 {
            // Trailers, up to the blank line.
            while read_line(r)?.is_some_and(|l| !l.is_empty()) {}
            return Ok(body);
        }
        if body.len() + size > max_body {
            return Err(Error::Bad(413, "Request too large"));
        }
        let start = body.len();
        body.resize(start + size, 0);
        r.read_exact(&mut body[start..])?;
        if read_line(r)?.is_none_or(|l| !l.is_empty()) {
            return Err(Error::Bad(400, "Bad chunk"));
        }
    }
}

pub struct Response {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn json(body: String) -> Response {
        Response { status: 200, headers: vec![("Content-Type", "application/json".into())], body: body.into_bytes() }
    }

    pub fn empty(status: u16) -> Response {
        Response { status, headers: Vec::new(), body: Vec::new() }
    }

    pub fn text(status: u16, text: &str) -> Response {
        Response {
            status,
            headers: vec![("Content-Type", "text/plain; charset=utf-8".into())],
            body: text.as_bytes().to_vec(),
        }
    }

    pub fn with_header(mut self, name: &'static str, value: &str) -> Response {
        self.headers.push((name, value.to_owned()));
        self
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "Error",
    }
}

pub fn write_response<W: Write>(w: &mut W, resp: &Response, close: bool) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", resp.status, reason(resp.status));
    for (k, v) in &resp.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n", resp.body.len()));
    head.push_str("Cache-Control: no-store\r\n");
    if close {
        head.push_str("Connection: close\r\n");
    }
    head.push_str("\r\n");
    w.write_all(head.as_bytes())?;
    w.write_all(&resp.body)?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    fn parse(raw: &str) -> Result<Option<Request>, Error> {
        read_request(&mut BufReader::new(raw.as_bytes()), 1024)
    }

    #[test]
    fn content_length_and_keep_alive() {
        let raw =
            "POST /mcp?x=1 HTTP/1.1\r\nHost: 127.0.0.1:7667\r\nContent-Length: 4\r\n\r\nabcdGET / HTTP/1.1\r\n\r\n";
        let mut r = BufReader::new(raw.as_bytes());
        let a = read_request(&mut r, 1024).unwrap().unwrap();
        assert_eq!((a.method.as_str(), a.path.as_str(), a.body.as_slice()), ("POST", "/mcp", &b"abcd"[..]));
        assert_eq!(a.header("HOST"), Some("127.0.0.1:7667"));
        assert!(!a.close);
        let b = read_request(&mut r, 1024).unwrap().unwrap();
        assert_eq!(b.method, "GET");
        assert!(read_request(&mut r, 1024).unwrap().is_none());
    }

    #[test]
    fn chunked_bodies_and_close() {
        let raw = "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n3\r\nabc\r\n2;x=y\r\nde\r\n0\r\nTrailer: 1\r\n\r\n";
        let r = parse(raw).unwrap().unwrap();
        assert_eq!(r.body, b"abcde");
        assert!(r.close);
        assert!(parse("GET / HTTP/1.0\r\n\r\n").unwrap().unwrap().close);
    }

    #[test]
    fn rejects_bad_and_large_requests() {
        assert!(matches!(parse("hello\r\n\r\n"), Err(Error::Bad(400, _))));
        assert!(matches!(parse("GET / HTTP/2\r\n\r\n"), Err(Error::Bad(505, _))));
        assert!(matches!(parse("POST / HTTP/1.1\r\nContent-Length: 5000\r\n\r\n"), Err(Error::Bad(413, _))));
        assert!(matches!(parse("POST / HTTP/1.1\r\nContent-Length: 10\r\n\r\nabc"), Err(Error::Io(_))));
        let long = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(MAX_LINE + 10));
        assert!(matches!(parse(&long), Err(Error::Bad(431, _))));
    }

    #[test]
    fn writes_responses() {
        let mut out = Vec::new();
        write_response(&mut out, &Response::json("{}".into()).with_header("X-A", "b"), true).unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(s.contains("Content-Type: application/json\r\n") && s.contains("X-A: b\r\n"));
        assert!(s.contains("Content-Length: 2\r\n") && s.contains("Connection: close\r\n"));
        assert!(s.ends_with("\r\n\r\n{}"));
    }
}
