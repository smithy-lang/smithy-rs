/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! `Expect: 100-continue` support shared by the Hyper 1.x clients.
//!
//! A request carrying the header has its body held until the server sends
//! `100 Continue`, or until the wait expires, as RFC 9110 section 10.1.1 allows.
//! A server rejecting the request (for example with 403 or 417) sends a final
//! response instead, and the body is never sent: once that response's body is
//! dropped, the held body fails so Hyper closes the connection rather than reuse it.
//! Hyper reports interim responses only for HTTP/1. The pool drops the header
//! before an HTTP/2 dispatch; the legacy client, which learns the protocol only
//! after connecting, sends the body without waiting.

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
/// Returns `None`, sending the body without waiting, when the request does not
/// carry the header, has no body, is HTTP/2, or there is no sleep implementation.
/// `negotiated_http2` is checked when the body is first polled, after the connection is chosen.
pub(crate) fn hold_body(
    request: &mut Request<SdkBody>,
    timeout: Duration,
    sleep: Option<&SharedAsyncSleep>,
    negotiated_http2: Option<NegotiatedHttp2>,
) -> Option<Gate> {
    if !is_requested(request) || request.body().is_end_stream() {
        return None;
    }
    if request.version() == Version::HTTP_2 {
        tracing::debug!("`Expect: 100-continue` is not honored over HTTP/2; sending the body");
        return None;
    }
    let Some(sleep) = sleep else {
        tracing::debug!(
            "no async sleep implementation to wait for `100 Continue`; sending the body"
        );
        return None;
    };
    let gate = Gate(Arc::new(Mutex::new(State::Waiting(None))));
    request.extensions_mut().insert(gate.clone());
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
        negotiated_http2,
    });
    Some(gate)
}

/// Returns whether the connection the request was sent on negotiated HTTP/2.
pub(crate) type NegotiatedHttp2 = Box<dyn Fn() -> bool + Send + Sync>;

/// Drops `Expect: 100-continue` before an HTTP/2 dispatch and releases a held body.
pub(crate) fn send_without_waiting(request: &mut Request<SdkBody>) {
    if is_requested(request) {
        request.headers_mut().remove(header::EXPECT);
    }
    if let Some(gate) = request.extensions_mut().remove::<Gate>() {
        gate.transition(State::Continue, |state| matches!(state, State::Waiting(_)));
    }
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
        let previous = std::mem::replace(&mut *state, next);
        drop(state);
        if let State::Waiting(Some(waker)) | State::Responded(Some(waker)) = previous {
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
    negotiated_http2: Option<NegotiatedHttp2>,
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
            State::Waiting(_) if this.negotiated_http2.as_ref().is_some_and(|check| check()) => {
                tracing::debug!("connection negotiated HTTP/2; sending the body without waiting");
                *state = State::Continue;
                drop(state);
                Pin::new(&mut this.inner).poll_frame(cx)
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
            hold_body(&mut request, DEFAULT_TIMEOUT, sleep, None).is_some()
        };
        let cases = [
            (
                request(Some("100-Continue"), b"body", Version::HTTP_11),
                true,
            ),
            (request(None, b"body", Version::HTTP_11), false),
            (request(Some("other"), b"body", Version::HTTP_11), false),
            (request(Some("100-continue"), b"", Version::HTTP_11), false),
            (
                request(Some("100-continue"), b"body", Version::HTTP_2),
                false,
            ),
        ];
        for (index, (request, expected)) in cases.into_iter().enumerate() {
            assert_eq!(held(request, Some(&sleep)), expected, "case {index}");
        }
        let request = request(Some("100-continue"), b"body", Version::HTTP_11);
        assert!(!held(request, None), "no sleep implementation");
        assert_eq!(DEFAULT_TIMEOUT, Duration::from_secs(1));
    }

    /// A body yielding fixed frames, with an exact size.
    struct Frames(Vec<&'static [u8]>);

    impl Body for Frames {
        type Data = Bytes;
        type Error = BoxError;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
            let next = (!self.0.is_empty()).then(|| Ok(Frame::data(Bytes::from(self.0.remove(0)))));
            Poll::Ready(next)
        }

        fn is_end_stream(&self) -> bool {
            self.0.is_empty()
        }

        fn size_hint(&self) -> SizeHint {
            SizeHint::with_exact(self.0.iter().map(|frame| frame.len() as u64).sum())
        }
    }

    async fn next_frame(body: &mut SdkBody) -> Option<Bytes> {
        // Checked first so that the deadline's own wake-up cannot re-poll a stalled body.
        let frame = tokio::select! {
            biased;
            _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("the released body was not woken"),
            frame = std::future::poll_fn(|cx| Pin::new(&mut *body).poll_frame(cx)) => frame,
        };
        frame.map(|frame| frame.expect("no error").into_data().ok().unwrap())
    }

    /// Over a connection that negotiated HTTP/2 the held body is released at once, since
    /// Hyper never reports `100 Continue` there, and a final response arriving mid-body does
    /// not hold the rest back; over HTTP/1 it stays held.
    #[tokio::test]
    async fn body_waits_only_on_http1_connections() {
        let sleep = SharedAsyncSleep::new(TokioSleep::new());
        for (negotiated_http2, released) in [(true, true), (false, false)] {
            let mut request = request(Some("100-continue"), b"", Version::HTTP_11);
            *request.body_mut() = SdkBody::from_body_1_x(Frames(vec![b"ab", b"cd"]));
            let gate = hold_body(
                &mut request,
                Duration::from_secs(60),
                Some(&sleep),
                Some(Box::new(move || negotiated_http2)),
            );
            let mut body = request.into_body();
            // Checked first so that the deadline's own wake-up cannot re-poll a stalled body.
            let first = tokio::select! {
                biased;
                _ = tokio::time::sleep(Duration::from_millis(100)) => None,
                frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)) => frame,
            };
            assert_eq!(
                first.map(|frame| frame.unwrap().into_data().ok().unwrap()),
                released.then(|| Bytes::from_static(b"ab")),
                "negotiated HTTP/2: {negotiated_http2}"
            );
            if released {
                let _response = on_response(gate, Response::new(SdkBody::empty()));
                assert_eq!(
                    next_frame(&mut body).await.as_deref(),
                    Some(b"cd".as_slice())
                );
            }
        }
    }

    /// Before an HTTP/2 dispatch the header is dropped and the held body is released at once.
    #[tokio::test]
    async fn send_without_waiting_drops_the_header_and_releases_the_body() {
        let sleep = SharedAsyncSleep::new(TokioSleep::new());
        let mut request = request(Some("100-continue"), b"ab", Version::HTTP_11);
        let gate = hold_body(&mut request, Duration::from_secs(60), Some(&sleep), None);
        send_without_waiting(&mut request);
        assert!(!request.headers().contains_key(header::EXPECT));
        assert!(request.extensions().get::<Gate>().is_none());
        let _response = on_response(gate, Response::new(SdkBody::empty()));
        let mut body = request.into_body();
        assert_eq!(
            next_frame(&mut body).await.as_deref(),
            Some(b"ab".as_slice())
        );
    }

    /// Once `100 Continue` or the wait released the body, a final response and its drop
    /// neither stall nor fail it.
    #[tokio::test]
    async fn released_body_streams_in_full_when_the_response_ends_first() {
        for (released_by, timeout) in [
            ("100 Continue", Duration::from_secs(60)),
            ("expired wait", Duration::from_millis(10)),
        ] {
            let sleep = SharedAsyncSleep::new(TokioSleep::new());
            let mut request = request(Some("100-continue"), b"", Version::HTTP_11);
            *request.body_mut() = SdkBody::from_body_1_x(Frames(vec![b"ab", b"cd"]));
            let gate = hold_body(&mut request, timeout, Some(&sleep), None);
            let mut body = std::mem::replace(request.body_mut(), SdkBody::taken());
            assert_eq!(body.size_hint().exact(), Some(4), "{released_by}");
            // Polled before the release, so only the release's wake can make it progress.
            let reader = tokio::spawn(async move { (next_frame(&mut body).await, body) });
            tokio::time::sleep(Duration::from_millis(50)).await;
            if released_by == "100 Continue" {
                gate.as_ref()
                    .unwrap()
                    .transition(State::Continue, |state| matches!(state, State::Waiting(_)));
            }
            let (first, mut body) = reader.await.unwrap();
            drop(on_response(gate, Response::new(SdkBody::empty())));

            assert_eq!(first.as_deref(), Some(b"ab".as_slice()), "{released_by}");
            assert_eq!(
                next_frame(&mut body).await.as_deref(),
                Some(b"cd".as_slice()),
                "{released_by}"
            );
            assert_eq!(next_frame(&mut body).await, None, "{released_by}");
            assert!(body.is_end_stream(), "{released_by}");
        }
    }
}
