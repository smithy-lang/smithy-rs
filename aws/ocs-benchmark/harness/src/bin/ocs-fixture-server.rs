/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Serve the canned response for benchmark https mode.
//!
//! The data port uses HTTP/1.1 over TLS 1.3. It reads each complete request and returns the current fixture.
//! The plain HTTP control port accepts `POST /fixture` with a complete HTTP/1.1 response body.
//! The control port returns 204. Before the first fixture, the data port returns 503.
//!
//! With `--exit-when-stdin-closes`, the server exits at the end of standard input.
//!
//! At startup, it prints `Listening on https://<addr> control=http://<addr>`.
//! It uses no HTTP library or routing, and it starts one thread per connection.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, RwLock};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type Fixture = Arc<RwLock<Option<Arc<[u8]>>>>;

const NO_FIXTURE: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\n\r\n";
/// Maximum request-head size for benchmark traffic.
const MAX_HEAD_BYTES: usize = 1 << 20;

/// Use the same allocator as the harness.
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), BoxError> {
    let mut listen: SocketAddr = "127.0.0.1:0".parse()?;
    let mut control: SocketAddr = "127.0.0.1:0".parse()?;
    let mut exit_with_stdin = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs an address"));
        match arg.as_str() {
            "--listen" => listen = value()?.parse()?,
            "--control" => control = value()?.parse()?,
            "--exit-when-stdin-closes" => exit_with_stdin = true,
            _ => {
                return Err(
                    "usage: ocs-fixture-server [--listen HOST:PORT] [--control HOST:PORT] \
                     [--exit-when-stdin-closes]"
                        .into(),
                )
            }
        }
    }

    let tls = Arc::new(tls_config()?);
    let data = TcpListener::bind(listen)?;
    let control = TcpListener::bind(control)?;
    let fixture = Fixture::default();
    println!(
        "Listening on https://{} control=http://{}",
        data.local_addr()?,
        control.local_addr()?
    );
    io::stdout().flush()?;

    if exit_with_stdin {
        // Exit when the process that owns the other pipe end exits.
        std::thread::spawn(|| {
            let _ = io::copy(&mut io::stdin(), &mut io::sink());
            std::process::exit(0);
        });
    }
    let for_control = fixture.clone();
    std::thread::spawn(move || {
        for stream in control.incoming().flatten() {
            let fixture = for_control.clone();
            std::thread::spawn(move || report(serve_control(stream, &fixture)));
        }
    });
    for stream in data.incoming().flatten() {
        let (tls, fixture) = (tls.clone(), fixture.clone());
        std::thread::spawn(move || report(serve_data(stream, tls, &fixture)));
    }
    Ok(())
}

/// Ignore normal client disconnects and report other connection errors.
fn report(result: io::Result<()>) {
    match result {
        Ok(()) => {}
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::BrokenPipe
            ) => {}
        Err(err) => eprintln!("connection failed: {err}"),
    }
}

/// Configure TLS 1.3 and HTTP/1.1 with a new certificate for `localhost` and `127.0.0.1`.
fn tls_config() -> Result<ServerConfig, BoxError> {
    let certified =
        rcgen::generate_simple_self_signed(vec!["localhost".to_owned(), "127.0.0.1".to_owned()])?;
    let certificate = CertificateDer::from(certified.cert.der().to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        certified.signing_key.serialize_der(),
    ));
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

fn serve_data(stream: TcpStream, tls: Arc<ServerConfig>, fixture: &Fixture) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let connection = ServerConnection::new(tls).map_err(io::Error::other)?;
    let mut stream = BufReader::new(StreamOwned::new(connection, stream));
    while read_request(&mut stream, None)?.is_some() {
        let response = fixture.read().unwrap().clone();
        let stream = stream.get_mut();
        stream.write_all(response.as_deref().unwrap_or(NO_FIXTURE))?;
        stream.flush()?;
    }
    Ok(())
}

fn serve_control(stream: TcpStream, fixture: &Fixture) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let mut stream = BufReader::new(stream);
    let mut body = Vec::new();
    while let Some(request_line) = read_request(&mut stream, Some(&mut body))? {
        let status = if !request_line.starts_with("POST /fixture ") {
            "404 Not Found"
        } else if !body.starts_with(b"HTTP/1.1 ") {
            "400 Bad Request"
        } else {
            *fixture.write().unwrap() = Some(Arc::from(std::mem::take(&mut body)));
            "204 No Content"
        };
        let stream = stream.get_mut();
        write!(stream, "HTTP/1.1 {status}\r\ncontent-length: 0\r\n\r\n")?;
        stream.flush()?;
    }
    Ok(())
}

/// Read one complete request and return its request line.
///
/// Return `None` when the client closes the connection. Use `Content-Length` or chunked transfer encoding.
/// Store the body only when `body` is present. Answer `Expect: 100-continue` before reading the body.
fn read_request<S: Read + Write>(
    stream: &mut BufReader<S>,
    mut body: Option<&mut Vec<u8>>,
) -> io::Result<Option<String>> {
    let mut line = String::new();
    if stream.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let request_line = line.trim_end().to_owned();

    let mut length = 0u64;
    let mut chunked = false;
    let mut expects_continue = false;
    let mut head_bytes = line.len();
    loop {
        next_line(stream, &mut line)?;
        head_bytes += line.len();
        if head_bytes > MAX_HEAD_BYTES {
            return Err(invalid("the request head is too large"));
        }
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        let (name, value) = header
            .split_once(':')
            .ok_or_else(|| invalid("a header has no colon"))?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            length = value
                .parse()
                .map_err(|_| invalid("Content-Length is not a number"))?;
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.to_ascii_lowercase().contains("chunked");
        } else if name.eq_ignore_ascii_case("expect") {
            expects_continue = value.eq_ignore_ascii_case("100-continue");
        }
    }
    if expects_continue {
        let stream = stream.get_mut();
        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        stream.flush()?;
    }

    if let Some(body) = body.as_deref_mut() {
        body.clear();
    }
    if !chunked {
        consume(stream, length, &mut body)?;
        return Ok(Some(request_line));
    }
    loop {
        next_line(stream, &mut line)?;
        let size = line.trim_end().split(';').next().unwrap_or_default();
        let size =
            u64::from_str_radix(size.trim(), 16).map_err(|_| invalid("a chunk has no size"))?;
        if size == 0 {
            loop {
                next_line(stream, &mut line)?;
                if line.trim_end().is_empty() {
                    return Ok(Some(request_line));
                }
            }
        }
        consume(stream, size, &mut body)?;
        consume(stream, 2, &mut None)?;
    }
}

fn next_line<S: Read>(stream: &mut BufReader<S>, line: &mut String) -> io::Result<()> {
    line.clear();
    stream.read_line(line)?;
    if line.ends_with('\n') {
        Ok(())
    } else {
        Err(io::ErrorKind::UnexpectedEof.into())
    }
}

fn consume<S: Read>(
    stream: &mut BufReader<S>,
    length: u64,
    body: &mut Option<&mut Vec<u8>>,
) -> io::Result<()> {
    let mut limited = stream.by_ref().take(length);
    let copied = match body {
        Some(body) => io::copy(&mut limited, *body)?,
        None => io::copy(&mut limited, &mut io::sink())?,
    };
    if copied == length {
        Ok(())
    } else {
        Err(io::ErrorKind::UnexpectedEof.into())
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scripted {
        input: io::Cursor<Vec<u8>>,
        output: Vec<u8>,
    }

    impl Read for Scripted {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }

    impl Write for Scripted {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.output.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn scripted(input: &str) -> BufReader<Scripted> {
        BufReader::new(Scripted {
            input: io::Cursor::new(input.as_bytes().to_vec()),
            output: Vec::new(),
        })
    }

    #[test]
    fn reads_requests_framed_by_content_length_one_after_another() {
        let mut stream = scripted(
            "POST /a HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\n\r\nhello\
             GET /b HTTP/1.1\r\n\r\n",
        );
        let mut body = Vec::new();
        let first = read_request(&mut stream, Some(&mut body)).unwrap();
        assert_eq!(first.as_deref(), Some("POST /a HTTP/1.1"));
        assert_eq!(body, b"hello");
        let second = read_request(&mut stream, Some(&mut body)).unwrap();
        assert_eq!(second.as_deref(), Some("GET /b HTTP/1.1"));
        assert!(body.is_empty());
        assert_eq!(read_request(&mut stream, None).unwrap(), None);
    }

    #[test]
    fn reads_a_chunked_request_with_extensions_and_trailers() {
        let mut stream = scripted(
            "PUT /o HTTP/1.1\r\ntransfer-encoding: Chunked\r\n\r\n\
             5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nx-checksum: abc\r\n\r\n\
             GET /next HTTP/1.1\r\n\r\n",
        );
        let mut body = Vec::new();
        read_request(&mut stream, Some(&mut body)).unwrap().unwrap();
        assert_eq!(body, b"hello world");
        let next = read_request(&mut stream, None).unwrap();
        assert_eq!(next.as_deref(), Some("GET /next HTTP/1.1"));
    }

    #[test]
    fn answers_expect_continue_before_the_body() {
        let mut stream =
            scripted("PUT /o HTTP/1.1\r\nExpect: 100-continue\r\ncontent-length: 2\r\n\r\nok");
        read_request(&mut stream, None).unwrap().unwrap();
        assert_eq!(stream.get_ref().output, b"HTTP/1.1 100 Continue\r\n\r\n");
    }

    #[test]
    fn a_request_cut_short_is_an_error() {
        for input in [
            "POST /a HTTP/1.1\r\ncontent-length: 5\r\n\r\nhel",
            "POST /a HTTP/1.1\r\ncontent-le",
            "POST /a HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n5\r\nhe",
        ] {
            let err = read_request(&mut scripted(input), None).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof, "{input}");
        }
        let err =
            read_request(&mut scripted("GET / HTTP/1.1\r\nbroken\r\n\r\n"), None).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn serves_503_until_a_fixture_is_posted_and_then_the_fixture() {
        let control = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = control.local_addr().unwrap();
        let fixture = Fixture::default();
        let served = fixture.clone();
        std::thread::spawn(move || {
            for stream in control.incoming().flatten() {
                serve_control(stream, &served).unwrap();
            }
        });

        let post = |path: &str, body: &str| {
            let mut stream = TcpStream::connect(address).unwrap();
            write!(
                stream,
                "POST {path} HTTP/1.1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            stream.shutdown(std::net::Shutdown::Write).unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            response
        };
        let response = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}";
        assert!(post("/other", response).starts_with("HTTP/1.1 404"));
        assert!(post("/fixture", "not a response").starts_with("HTTP/1.1 400"));
        assert!(fixture.read().unwrap().is_none());
        assert!(post("/fixture", response).starts_with("HTTP/1.1 204"));
        assert_eq!(
            fixture.read().unwrap().as_deref(),
            Some(response.as_bytes())
        );
    }
}
