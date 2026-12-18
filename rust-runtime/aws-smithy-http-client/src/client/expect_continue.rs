/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! `Expect: 100-continue` support shared by the Hyper 1.x clients.
//!
//! A request carrying the header has its body held until the server sends
//! `100 Continue`. A final response that arrives first means the body is never
//! sent: once that response's body is dropped, the held body fails,
//! which makes Hyper close the connection instead of reusing it. If neither
//! arrives within the wait, the body is sent anyway, as RFC 9110 section 10.1.1
//! allows. Hyper reports interim responses only for HTTP/1.

use aws_smithy_async::rt::sleep::{AsyncSleep, SharedAsyncSleep, Sleep};
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_types::body::SdkBody;
use http_1x::{header, Request, Response, Version};

use hyper::body::{Body, Bytes, Frame, SizeHint};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

/// Default time to wait for `100 Continue` before sending the body anyway.
pub(crate) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(1);

/// Returns whether `request` asks the server to confirm before its body is sent.
pub(crate) fn is_requested<B>(request: &Request<B>) -> bool {
    request
        .headers()
        .get(header::EXPECT)
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"100-continue"))
}

/// Holds the body of a request carrying `Expect: 100-continue`.
///
/// Returns `None` when the request does not carry the header or has no body.
pub(crate) fn hold_body(
    request: &mut Request<SdkBody>,
    timeout: Duration,
    sleep: Option<&SharedAsyncSleep>,
) -> Result<Option<Gate>, BoxError> {
    if !is_requested(request) || request.body().is_end_stream() {
        return Ok(None);
    }
    if request.version() == Version::HTTP_2 {
        return Err("`Expect: 100-continue` is only supported over HTTP/1.1".into());
    }
    let sleep = sleep.ok_or("`Expect: 100-continue` requires an async sleep implementation")?;
    let gate = Gate(Arc::new(Mutex::new(State::Waiting(None))));
    let callback = gate.clone();
    hyper::ext::on_informational(request, move |response| {
        if response.status() == 100 {
            callback.transition(State::Continue, |state| matches!(state, State::Waiting(_)));
        }
    });
    let body = std::mem::replace(request.body_mut(), SdkBody::taken());
    *request.body_mut() = SdkBody::from_body_1_x(HeldBody {
        inner: body,
        gate: gate.clone(),
        timeout,
        sleep: sleep.clone(),
        timer: None,
    });
    Ok(Some(gate))
}

/// Records that a final response arrived for a request returned by [`hold_body`].
///
/// If no `100 Continue` preceded the response, the held body is never sent; it
/// fails once the response body is dropped.
pub(crate) fn on_response(gate: Option<Gate>, response: Response<SdkBody>) -> Response<SdkBody> {
    match gate {
        Some(gate)
            if gate.transition(State::Responded(None), |state| {
                matches!(state, State::Waiting(_))
            }) =>
        {
            tracing::debug!("final response arrived before `100 Continue`; request body not sent");
            response.map(|body| SdkBody::from_body_1_x(AbortOnDrop { inner: body, gate }))
        }
        _ => response,
    }
}

#[derive(Debug)]
enum State {
    /// No interim or final response yet; the waker belongs to the held body.
    Waiting(Option<Waker>),
    /// The server sent `100 Continue`, or the wait expired; the body is sent.
    Continue,
    /// A final response arrived first; the body waits for that response to be dropped.
    Responded(Option<Waker>),
    /// The response was dropped; the held body fails so the connection closes.
    Abort,
}

/// Request-scoped state shared by the held body, the interim-response hook, and the response.
#[derive(Clone, Debug)]
pub(crate) struct Gate(Arc<Mutex<State>>);

impl Gate {
    /// Moves to `next` when the current state satisfies `from`, waking the held body.
    fn transition(&self, next: State, from: impl FnOnce(&State) -> bool) -> bool {
        let mut state = self.0.lock().unwrap();
        if !from(&state) {
            return false;
        }
        if let State::Waiting(Some(waker)) | State::Responded(Some(waker)) =
            std::mem::replace(&mut *state, next)
        {
            waker.wake();
        }
        true
    }
}

struct HeldBody {
    inner: SdkBody,
    gate: Gate,
    timeout: Duration,
    sleep: SharedAsyncSleep,
    /// Started when Hyper first asks for body data, after the request head is written.
    timer: Option<Sleep>,
}

impl Body for HeldBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        let mut state = this.gate.0.lock().unwrap();
        match &mut *state {
            State::Continue => {
                drop(state);
                Pin::new(&mut this.inner).poll_frame(cx)
            }
            State::Abort => Poll::Ready(Some(Err(
                "final response arrived before `100 Continue`; request body not sent".into(),
            ))),
            State::Responded(waker) => {
                *waker = Some(cx.waker().clone());
                Poll::Pending
            }
            State::Waiting(waker) => {
                let timer = this
                    .timer
                    .get_or_insert_with(|| this.sleep.sleep(this.timeout));
                if Pin::new(timer).poll(cx).is_ready() {
                    tracing::debug!(timeout = ?this.timeout, "timed out waiting for `100 Continue`; sending the body");
                    *state = State::Continue;
                    drop(state);
                    return Pin::new(&mut this.inner).poll_frame(cx);
                }
                *waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// Response body that fails the held request body once the response is dropped.
struct AbortOnDrop {
    inner: SdkBody,
    gate: Gate,
}

impl Body for AbortOnDrop {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.get_mut().inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.gate
            .transition(State::Abort, |state| matches!(state, State::Responded(_)));
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use aws_smithy_async::rt::sleep::TokioSleep;

    fn request(expect: Option<&str>, body: &'static [u8], version: Version) -> Request<SdkBody> {
        let mut builder = Request::builder().method("PUT").version(version);
        if let Some(expect) = expect {
            builder = builder.header(header::EXPECT, expect);
        }
        builder.body(SdkBody::from(body)).unwrap()
    }

    #[test]
    fn only_http1_requests_with_the_header_and_a_body_are_held() {
        let sleep = SharedAsyncSleep::new(TokioSleep::new());
        let held = |mut request: Request<SdkBody>, sleep: Option<&SharedAsyncSleep>| {
            hold_body(&mut request, DEFAULT_TIMEOUT, sleep).map(|gate| gate.is_some())
        };
        let cases = [
            (
                request(Some("100-Continue"), b"body", Version::HTTP_11),
                Some(true),
            ),
            (request(None, b"body", Version::HTTP_11), Some(false)),
            (
                request(Some("other"), b"body", Version::HTTP_11),
                Some(false),
            ),
            (
                request(Some("100-continue"), b"", Version::HTTP_11),
                Some(false),
            ),
            (
                request(Some("100-continue"), b"body", Version::HTTP_2),
                None,
            ),
        ];
        for (index, (request, expected)) in cases.into_iter().enumerate() {
            assert_eq!(held(request, Some(&sleep)).ok(), expected, "case {index}");
        }
        let request = request(Some("100-continue"), b"body", Version::HTTP_11);
        assert!(held(request, None).is_err(), "no sleep implementation");
        assert_eq!(DEFAULT_TIMEOUT, Duration::from_secs(1));
    }
}
