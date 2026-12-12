//! Just enough HTTP/1.1 for tailscaled's local API: one request per
//! connection (`Connection: close`), a body by `Content-Length`, chunks
//! (how its event stream comes) or up to the end.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;

/// The only `Host` the local API accepts.
const HOST: &str = "local-tailscaled.sock";
/// The status line and headers together.
const MAX_HEAD: usize = 64 * 1024;

pub(crate) struct Response {
    pub status: u16,
    pub body: Body,
}

/// Sends a request on `stream` (connected to the socket) and reads the
/// answer's head. The body is read from [`Response::body`].
pub(crate) fn request(
    mut stream: UnixStream,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> io::Result<Response> {
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {HOST}\r\nSec-Tailscale: localapi\r\nConnection: close\r\n"
    );
    if let Some(b) = body {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            b.len()
        ));
    } else if method != "GET" {
        head.push_str("Content-Length: 0\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if let Some(b) = body {
        stream.write_all(b)?;
    }

    let mut r = BufReader::new(stream);
    let mut read = 0;
    let mut line = String::new();
    let mut next_line = |r: &mut BufReader<UnixStream>, line: &mut String| -> io::Result<()> {
        line.clear();
        let n = r.by_ref().take((MAX_HEAD - read) as u64).read_line(line)?;
        read += n;
        if n == 0 || !line.ends_with('\n') {
            return Err(bad("the answer's head is cut or too long"));
        }
        Ok(())
    };

    next_line(&mut r, &mut line)?;
    // HTTP/1.1 200 OK
    let status = line
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .filter(|_| line.starts_with("HTTP/1."))
        .ok_or_else(|| bad("not an HTTP answer"))?;
    let (mut length, mut chunked) = (None, false);
    loop {
        next_line(&mut r, &mut line)?;
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        let Some((name, value)) = l.split_once(':') else {
            return Err(bad("a header without a colon"));
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            length = Some(value.parse().map_err(|_| bad("a wrong Content-Length"))?);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.eq_ignore_ascii_case("chunked");
        }
    }
    let body = match (chunked, length) {
        (true, _) => Body::Chunked {
            r,
            left: 0,
            done: false,
        },
        (false, Some(n)) => Body::Length(r.take(n)),
        (false, None) => Body::Close(r),
    };
    Ok(Response { status, body })
}

pub(crate) enum Body {
    Length(io::Take<BufReader<UnixStream>>),
    /// `left`: what remains of the chunk being read.
    Chunked {
        r: BufReader<UnixStream>,
        left: u64,
        done: bool,
    },
    Close(BufReader<UnixStream>),
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Body::Length(r) => r.read(buf),
            Body::Close(r) => r.read(buf),
            Body::Chunked { r, left, done } => {
                if *done || buf.is_empty() {
                    return Ok(0);
                }
                if *left == 0 {
                    // <hex size>[;extension]\r\n ... \r\n
                    let mut line = String::new();
                    if r.by_ref().take(1024).read_line(&mut line)? == 0 {
                        // Closed between chunks: tailscaled exited, or
                        // the reader was stopped. The end, not an error.
                        *done = true;
                        return Ok(0);
                    }
                    let size = line.trim_end().split(';').next().unwrap_or("");
                    *left = u64::from_str_radix(size.trim(), 16)
                        .map_err(|_| bad("a wrong chunk size"))?;
                    if *left == 0 {
                        // Trailers, up to an empty line.
                        loop {
                            line.clear();
                            let n = r.by_ref().take(1024).read_line(&mut line)?;
                            if n == 0 || line.trim_end().is_empty() {
                                break;
                            }
                        }
                        *done = true;
                        return Ok(0);
                    }
                }
                let max = buf.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
                let n = r.read(&mut buf[..max])?;
                if n == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                *left -= n as u64;
                if *left == 0 {
                    let mut crlf = [0; 2];
                    r.read_exact(&mut crlf)?;
                    if &crlf != b"\r\n" {
                        return Err(bad("a chunk not followed by CRLF"));
                    }
                }
                Ok(n)
            }
        }
    }
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}
