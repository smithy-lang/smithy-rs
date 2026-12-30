/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Send requests to an in-process stub or a loopback HTTPS fixture server.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use aws_smithy_runtime_api::client::http::{
    HttpClient, HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpClient,
    SharedHttpConnector,
};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use aws_smithy_runtime_api::client::result::ConnectorError;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_runtime_api::http::{Headers, StatusCode};
use aws_smithy_types::body::SdkBody;
use bytes::Bytes;
use http_body_util::BodyExt;

use crate::cases::CaseMeta;
use crate::BoxError;

const STUB_DESCRIPTION: &str = "In-process HttpClient returning one pre-built canned HTTP response per benchmark. \
     No sockets and no localhost server. The request body is fully read as a real transport would; each call gets \
     a new view over the same response bytes. No endpoint is configured: each call resolves the service's regional \
     endpoint from its endpoint rules, as a call to AWS does.";

const HTTPS_DESCRIPTION: &str = "aws-smithy-http-client default HTTPS client (hyper 1.x, rustls with aws-lc-rs), \
     HTTP/1.1 over TLS 1.3 with connection reuse, to the fixture server (ocs-fixture-server) on \
     loopback in another process. The endpoint is the server's address. The server's self-signed certificate is the client's only \
     trust anchor, so certificate verification stays on.";

/// Name of the fixture server binary installed next to the harness.
pub const SERVER_PROGRAM: &str = "ocs-fixture-server";
const LISTENING: &str = "Listening on ";

/// Fixture server configuration for HTTPS mode.
pub enum FixtureServer<'a> {
    /// Start this program on free ports and stop it with the harness.
    Spawn { program: &'a Path },
    /// Use an existing server.
    Running {
        data: SocketAddr,
        control: SocketAddr,
    },
}

pub enum Target {
    Stub(Arc<StubState>),
    Https(HttpsTarget),
}

impl Target {
    pub fn stub() -> Self {
        Target::Stub(Arc::new(StubState::default()))
    }

    pub fn https(server: FixtureServer<'_>) -> Result<Self, BoxError> {
        Ok(Target::Https(HttpsTarget::open(server)?))
    }

    pub fn mode(&self) -> &'static str {
        match self {
            Target::Stub(_) => "stub",
            Target::Https(_) => "https",
        }
    }

    pub fn description(&self) -> &'static str {
        match self {
            Target::Stub(_) => STUB_DESCRIPTION,
            Target::Https(_) => HTTPS_DESCRIPTION,
        }
    }

    /// Return the target description for `metadata.http_mock`.
    pub fn http_mock(&self) -> String {
        match self {
            Target::Stub(_) => STUB_DESCRIPTION.to_owned(),
            Target::Https(https) => format!(
                "none: real HTTP client over TLS to a loopback fixture server in another process; the endpoint is \
                 set to {} because the client cannot redirect its sockets",
                https.endpoint
            ),
        }
    }

    /// Return the endpoint override. The stub uses regional endpoint resolution.
    pub fn endpoint(&self) -> Option<&str> {
        match self {
            Target::Stub(_) => None,
            Target::Https(https) => Some(&https.endpoint),
        }
    }

    pub fn http_client(&self) -> SharedHttpClient {
        match self {
            Target::Stub(state) => SharedHttpClient::new(StubHttpClient {
                connector: SharedHttpConnector::new(StubConnector {
                    state: state.clone(),
                }),
            }),
            Target::Https(https) => https.http_client.clone(),
        }
    }

    /// Set the response for subsequent requests.
    pub fn respond_with(&self, case: &CaseMeta) -> Result<(), BoxError> {
        match self {
            Target::Stub(state) => state.respond_with(case),
            Target::Https(https) => https.respond_with(case),
        }
    }

    /// Check the first request after `respond_with`.
    pub fn check_first_request(&self) -> Result<(), BoxError> {
        match self {
            Target::Stub(state) => state.check_first_request(),
            Target::Https(https) => https.check_alive(),
        }
    }

    /// Return fixture server CPU seconds when the harness started the server.
    pub fn server_cpu_seconds(&self) -> Option<f64> {
        match self {
            Target::Stub(_) => None,
            Target::Https(https) => https.server_cpu_seconds(),
        }
    }
}

struct Canned {
    status: StatusCode,
    headers: Headers,
    body: Bytes,
}

impl Canned {
    fn of(case: &CaseMeta) -> Result<Self, BoxError> {
        let mut headers = Headers::new();
        for (name, value) in case.response_headers {
            headers.try_insert(*name, *value)?;
        }
        Ok(Self {
            status: StatusCode::try_from(case.response_status)?,
            headers,
            body: Bytes::from_static(case.response_body),
        })
    }

    fn response(&self) -> HttpResponse {
        let mut response = HttpResponse::new(self.status, SdkBody::from(self.body.clone()));
        *response.headers_mut() = self.headers.clone();
        response
    }
}

struct SeenRequest {
    declared_length: Option<String>,
    body_bytes: usize,
    authorization: Option<String>,
    uri: String,
}

#[derive(Default)]
pub struct StubState {
    response: RwLock<Option<Arc<Canned>>>,
    record_next: AtomicBool,
    first_request: Mutex<Option<SeenRequest>>,
}

impl StubState {
    fn respond_with(&self, case: &CaseMeta) -> Result<(), BoxError> {
        *self.response.write().unwrap() = Some(Arc::new(Canned::of(case)?));
        *self.first_request.lock().unwrap() = None;
        self.record_next.store(true, Ordering::Release);
        Ok(())
    }

    /// Require a signed request to the regional endpoint with a correct declared body length.
    fn check_first_request(&self) -> Result<(), BoxError> {
        let seen = self.first_request.lock().unwrap().take();
        let Some(seen) = seen else {
            return Err("the call returned without sending a request to the stub".into());
        };
        if !seen.uri.starts_with("https://") || !seen.uri.contains(".us-east-1.amazonaws.com") {
            return Err(format!(
                "the request went to {}, not to the endpoint the rules resolve for us-east-1",
                seen.uri
            )
            .into());
        }
        if !seen
            .authorization
            .as_deref()
            .is_some_and(|value| value.starts_with("AWS4-HMAC-SHA256 "))
        {
            return Err(format!(
                "the request is not SigV4 signed (Authorization: {:?}), so the benchmark would not measure signing",
                seen.authorization
            )
            .into());
        }
        // A missing Content-Length is valid. The HTTP client can add it for a known-size body.
        if let Some(declared) = seen.declared_length {
            if declared.parse::<usize>().ok() != Some(seen.body_bytes) {
                return Err(format!(
                    "the request declares Content-Length {declared} but its body held {} bytes; check how the \
                     case's payload parameter is decoded",
                    seen.body_bytes
                )
                .into());
            }
        }
        Ok(())
    }

    fn respond(
        &self,
        request: &HttpRequest,
        body_bytes: usize,
    ) -> Result<HttpResponse, ConnectorError> {
        if self.record_next.swap(false, Ordering::AcqRel) {
            *self.first_request.lock().unwrap() = Some(SeenRequest {
                declared_length: request.headers().get("content-length").map(str::to_owned),
                body_bytes,
                authorization: request.headers().get("authorization").map(str::to_owned),
                uri: request.uri().to_owned(),
            });
        }
        match self.response.read().unwrap().as_ref() {
            Some(canned) => Ok(canned.response()),
            None => Err(ConnectorError::other(
                "the stub has no response to serve".into(),
                None,
            )),
        }
    }
}

#[derive(Debug)]
struct StubHttpClient {
    connector: SharedHttpConnector,
}

impl HttpClient for StubHttpClient {
    fn http_connector(
        &self,
        _: &HttpConnectorSettings,
        _: &RuntimeComponents,
    ) -> SharedHttpConnector {
        self.connector.clone()
    }
}

struct StubConnector {
    state: Arc<StubState>,
}

impl std::fmt::Debug for StubConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StubConnector")
    }
}

impl HttpConnector for StubConnector {
    fn call(&self, mut request: HttpRequest) -> HttpConnectorFuture {
        if let Some(bytes) = request.body().bytes() {
            let body_bytes = copy_out(bytes);
            return HttpConnectorFuture::ready(self.state.respond(&request, body_bytes));
        }
        let state = self.state.clone();
        HttpConnectorFuture::new(async move {
            let mut body = request.take_body();
            let mut body_bytes = 0;
            while let Some(frame) = body.frame().await {
                let frame = frame.map_err(ConnectorError::user)?;
                if let Some(data) = frame.data_ref() {
                    body_bytes += copy_out(data);
                }
            }
            state.respond(&request, body_bytes)
        })
    }
}

/// Copy the request body in socket-buffer-sized chunks.
fn copy_out(body: &[u8]) -> usize {
    let mut scratch = [0u8; 8192];
    for chunk in body.chunks(scratch.len()) {
        scratch[..chunk.len()].copy_from_slice(chunk);
        std::hint::black_box(&mut scratch);
    }
    body.len()
}

pub struct HttpsTarget {
    endpoint: String,
    control: SocketAddr,
    http_client: SharedHttpClient,
    server: Option<Mutex<Child>>,
}

impl HttpsTarget {
    fn open(server: FixtureServer<'_>) -> Result<Self, BoxError> {
        let (data, control, child) = match server {
            FixtureServer::Running { data, control } => (data, control, None),
            FixtureServer::Spawn { program } => {
                let (data, control, child) = spawn_server(program)?;
                (data, control, Some(child))
            }
        };
        let mut target = HttpsTarget {
            endpoint: format!("https://{data}"),
            control,
            // Own the server before TLS setup so a later failure stops it.
            http_client: aws_smithy_http_client::Builder::new().build_http(),
            server: child.map(Mutex::new),
        };
        let certificate = crate::tls::server_certificate_pem(data).map_err(|err| {
            format!("could not read the fixture server's certificate from {data}: {err}")
        })?;
        let tls_context = aws_smithy_http_client::tls::TlsContext::builder()
            .with_trust_store(
                aws_smithy_http_client::tls::TrustStore::empty().with_pem_certificate(certificate),
            )
            .build()?;
        target.http_client = aws_smithy_http_client::Builder::new()
            .tls_provider(aws_smithy_http_client::tls::Provider::Rustls(
                aws_smithy_http_client::tls::rustls_provider::CryptoMode::AwsLc,
            ))
            .tls_context(tls_context)
            .build_https();
        Ok(target)
    }

    /// Send the response bytes to the fixture server control port.
    fn respond_with(&self, case: &CaseMeta) -> Result<(), BoxError> {
        let fixture = http1_response(case);
        let mut socket = TcpStream::connect_timeout(&self.control, Duration::from_secs(5))?;
        socket.set_read_timeout(Some(Duration::from_secs(10)))?;
        socket.write_all(
            format!(
                "POST /fixture HTTP/1.1\r\nHost: fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                fixture.len()
            )
            .as_bytes(),
        )?;
        socket.write_all(&fixture)?;
        socket.flush()?;
        let mut status = String::new();
        BufReader::new(socket).read_line(&mut status)?;
        if !status.starts_with("HTTP/1.1 204") {
            return Err(format!(
                "the fixture server rejected the fixture of {}: {}",
                case.id,
                status.trim()
            )
            .into());
        }
        Ok(())
    }

    fn check_alive(&self) -> Result<(), BoxError> {
        let Some(child) = &self.server else {
            return Ok(());
        };
        match child.lock().unwrap().try_wait() {
            Ok(None) => Ok(()),
            Ok(Some(status)) => Err(format!("the fixture server exited ({status})").into()),
            Err(err) => Err(format!("cannot tell whether the fixture server runs: {err}").into()),
        }
    }

    /// Return server `utime + stime` from `/proc/<pid>/stat`.
    fn server_cpu_seconds(&self) -> Option<f64> {
        let pid = self.server.as_ref()?.lock().unwrap().id();
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The command name is in parentheses and may contain spaces; the fields after it are fixed.
        let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
        let ticks = fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?;
        // SAFETY: `sysconf` only reads a system constant.
        let ticks_per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        (ticks_per_second > 0).then(|| ticks as f64 / ticks_per_second as f64)
    }
}

impl Drop for HttpsTarget {
    fn drop(&mut self) {
        if let Some(mut child) = self.server.take().and_then(|child| child.into_inner().ok()) {
            // SAFETY: the pid is our own child's, which has not been waited on.
            unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
            for _ in 0..50 {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Start the fixture server and read its data and control addresses.
fn spawn_server(program: &Path) -> Result<(SocketAddr, SocketAddr, Child), BoxError> {
    // The server exits when this stdin pipe closes, including when the harness is killed.
    let mut child = Command::new(program)
        .arg("--exit-when-stdin-closes")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|err| {
            format!(
                "could not start the fixture server {}: {err}",
                program.display()
            )
        })?;
    let mut output = BufReader::new(child.stdout.take().expect("stdout is piped"));
    let addresses = (|| -> Result<(SocketAddr, SocketAddr), BoxError> {
        let mut line = String::new();
        loop {
            line.clear();
            if output.read_line(&mut line)? == 0 {
                return Err("the fixture server exited before listening".into());
            }
            if line.starts_with(LISTENING) {
                break;
            }
            eprintln!("fixture server: {}", line.trim_end());
        }
        let mut parts = line[LISTENING.len()..].split_whitespace();
        let data = parts.next().and_then(|part| part.strip_prefix("https://"));
        let control = parts
            .next()
            .and_then(|part| part.strip_prefix("control=http://"));
        match (data, control) {
            (Some(data), Some(control)) => Ok((data.parse()?, control.parse()?)),
            _ => Err(format!(
                "unexpected line from the fixture server: {}",
                line.trim_end()
            )
            .into()),
        }
    })();
    match addresses {
        Ok((data, control)) => {
            // Drain stdout so the server cannot block on a full pipe.
            std::thread::spawn(move || {
                for line in output.lines() {
                    match line {
                        Ok(line) => eprintln!("fixture server: {line}"),
                        Err(_) => break,
                    }
                }
            });
            Ok((data, control, child))
        }
        Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(err)
        }
    }
}

/// Encode the case response as HTTP/1.1 wire bytes.
fn http1_response(case: &CaseMeta) -> Vec<u8> {
    let reason = match case.response_status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        _ => "Status",
    };
    let mut wire = format!("HTTP/1.1 {} {reason}\r\n", case.response_status).into_bytes();
    for (name, value) in case.response_headers {
        wire.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    wire.extend_from_slice(b"\r\n");
    wire.extend_from_slice(case.response_body);
    wire
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cases::Source;

    fn case(headers: &'static [(&'static str, &'static str)], body: &'static [u8]) -> CaseMeta {
        CaseMeta {
            id: "restXml_GetObject_S",
            protocol: crate::cases::Protocol::RestXml,
            operation: "GetObject",
            source: Source::Response,
            fingerprint: "00",
            response_status: 200,
            response_headers: headers,
            response_body: body,
        }
    }

    #[test]
    fn http1_response_is_what_the_fixture_server_expects() {
        let wire = http1_response(&case(
            &[("content-type", "application/xml"), ("content-length", "3")],
            b"abc",
        ));
        assert_eq!(
            String::from_utf8(wire).unwrap(),
            "HTTP/1.1 200 OK\r\ncontent-type: application/xml\r\ncontent-length: 3\r\n\r\nabc"
        );
    }

    const SIGNED: &str =
        "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/svc/aws4_request, Signature=00";

    #[tokio::test]
    async fn stub_serves_the_current_case_and_reads_the_request_body() {
        let state = Arc::new(StubState::default());
        let connector = StubConnector {
            state: state.clone(),
        };
        state
            .respond_with(&case(&[("content-length", "3"), ("x-test", "yes")], b"abc"))
            .unwrap();

        let mut request = HttpRequest::new(SdkBody::from("12345"));
        request.headers_mut().insert("content-length", "5");
        request
            .set_uri("https://svc.us-east-1.amazonaws.com/")
            .unwrap();
        request.headers_mut().insert("authorization", SIGNED);
        let response = connector.call(request).await.unwrap();
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(response.headers().get("x-test"), Some("yes"));
        assert_eq!(response.body().bytes(), Some(&b"abc"[..]));
        state.check_first_request().unwrap();

        connector
            .call(HttpRequest::new(SdkBody::empty()))
            .await
            .unwrap();
        assert!(state.check_first_request().is_err());
    }

    #[tokio::test]
    async fn stub_rejects_a_request_whose_declared_length_is_wrong() {
        let state = Arc::new(StubState::default());
        let connector = StubConnector {
            state: state.clone(),
        };
        state.respond_with(&case(&[], b"")).unwrap();
        let mut request = HttpRequest::new(SdkBody::from("12345"));
        request.headers_mut().insert("content-length", "4");
        request
            .set_uri("https://svc.us-east-1.amazonaws.com/")
            .unwrap();
        request.headers_mut().insert("authorization", SIGNED);
        connector.call(request).await.unwrap();
        let err = state.check_first_request().unwrap_err().to_string();
        assert!(
            err.contains("Content-Length 4") && err.contains("5 bytes"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn stub_rejects_an_unsigned_or_misaddressed_request() {
        let state = Arc::new(StubState::default());
        state.respond_with(&case(&[], b"{}")).unwrap();
        let connector = StubConnector {
            state: state.clone(),
        };
        let mut request = HttpRequest::new(SdkBody::empty());
        request
            .set_uri("https://svc.us-east-1.amazonaws.com/")
            .unwrap();
        connector.call(request).await.unwrap();
        let err = state.check_first_request().unwrap_err().to_string();
        assert!(err.contains("not SigV4 signed"), "{err}");

        state.respond_with(&case(&[], b"{}")).unwrap();
        let mut request = HttpRequest::new(SdkBody::empty());
        request.set_uri("https://example.com/").unwrap();
        request.headers_mut().insert("authorization", SIGNED);
        connector.call(request).await.unwrap();
        let err = state.check_first_request().unwrap_err().to_string();
        assert!(err.contains("not to the endpoint"), "{err}");
    }

    #[tokio::test]
    async fn stub_fails_before_a_case_is_set() {
        let connector = StubConnector {
            state: Arc::new(StubState::default()),
        };
        assert!(connector
            .call(HttpRequest::new(SdkBody::empty()))
            .await
            .is_err());
    }
}
