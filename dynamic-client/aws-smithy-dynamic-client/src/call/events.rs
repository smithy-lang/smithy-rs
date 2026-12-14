/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::error::DynamicOperationError;
use crate::serde::EventUnmarshaller;
use aws_smithy_http::event_stream::{InitialMessageType, Receiver};
use aws_smithy_runtime_api::client::result::SdkError;
use aws_smithy_types::document::DocumentObject;
use aws_smithy_types::event_stream::RawMessage;
use aws_smithy_types::DocumentV2;
use futures_core::Stream;
use std::convert::Infallible;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Mutex, PoisonError};
use std::task::{Context, Poll};

/// Holds the events of an operation's input event stream.
///
/// Create one with [`unfold`](Self::unfold), or pass it to
/// [`events`](crate::call::CallBuilder::events).
pub struct EventSender {
    // The `unfold` closure returns no error, so the stream uses `Infallible`. Should we add a
    // fallible constructor later, e.g. `try_unfold`, this private field can be updated without
    // changing the public API.
    stream: Pin<Box<dyn Stream<Item = Result<DocumentV2, Infallible>> + Send + Sync>>,
}

impl EventSender {
    /// Creates a sender that produces events from an async state machine.
    ///
    /// `state` is the initial state. The runtime calls `next` with that state, and then with the
    /// state returned by the previous call. The first `state` and the argument of `next` are the
    /// same value at different times. They are not two receivers.
    ///
    /// `next` returns the next event and the state for the next call. It returns `None` when the
    /// event stream ends. The runtime pulls one event at a time, so it never buffers the whole
    /// stream.
    ///
    /// On awsJson1_0, awsJson1_1, and rpcv2Cbor, `send()` waits for the service's first
    /// message, to read the `initial-response`. A bidirectional caller must make input available
    /// before `send()` returns if the service waits for that input.
    pub fn unfold<S, F, Fut>(state: S, next: F) -> Self
    where
        S: Send + 'static,
        F: FnMut(S) -> Fut + Send + 'static,
        Fut: Future<Output = Option<(DocumentV2, S)>> + Send + 'static,
    {
        Self {
            stream: Box::pin(Unfold {
                state: Mutex::new(UnfoldState {
                    next,
                    state: Some(state),
                    future: None,
                    done: false,
                }),
            }),
        }
    }

    // Returns the event stream, for the request serializer to frame and sign.
    pub(crate) fn into_stream(
        self,
    ) -> Pin<Box<dyn Stream<Item = Result<DocumentV2, Infallible>> + Send + Sync>> {
        self.stream
    }
}

// The debug output has no event values, because a value can be `@sensitive`.
impl fmt::Debug for EventSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventSender").finish_non_exhaustive()
    }
}

// `Unfold` runs the state machine of `EventSender::unfold`. The mutex makes the stream `Sync`
// when its state, function, and future are `Send`, as the HTTP body stream requires.
struct Unfold<S, F, Fut> {
    state: Mutex<UnfoldState<S, F, Fut>>,
}

struct UnfoldState<S, F, Fut> {
    next: F,
    state: Option<S>,
    future: Option<Pin<Box<Fut>>>,
    done: bool,
}

impl<S, F, Fut> Stream for Unfold<S, F, Fut>
where
    S: Send + 'static,
    F: FnMut(S) -> Fut + Send + 'static,
    Fut: Future<Output = Option<(DocumentV2, S)>> + Send + 'static,
{
    type Item = Result<DocumentV2, Infallible>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.done {
            return Poll::Ready(None);
        }
        if state.future.is_none() {
            let current = state.state.take().expect("the state exists between calls");
            state.future = Some(Box::pin((state.next)(current)));
        }
        let poll = {
            let future = state.future.as_mut().expect("the future was just set");
            future.as_mut().poll(cx)
        };
        match poll {
            Poll::Ready(Some((event, next_state))) => {
                state.state = Some(next_state);
                state.future = None;
                Poll::Ready(Some(Ok(event)))
            }
            Poll::Ready(None) => {
                state.done = true;
                state.future = None;
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

/// The events of an operation's output event stream.
///
/// Each event is a document object with one key, the name of the event's member in the event
/// stream union, such as `{"note": {"text": "hi"}}`. An event that the model doesn't have, such
/// as one that a newer service sends, is an empty object.
pub struct EventReceiver {
    inner: Receiver<DocumentV2, DynamicOperationError>,
    // The `initial-response` reader for an RPC operation. `None` for other protocols.
    initial_response: Option<EventUnmarshaller>,
}

impl EventReceiver {
    pub(crate) fn new(
        inner: Receiver<DocumentV2, DynamicOperationError>,
        initial_response: Option<EventUnmarshaller>,
    ) -> Self {
        Self {
            inner,
            initial_response,
        }
    }

    // Reads the output members of an RPC operation's `initial-response` message. A first frame that
    // is an event stays buffered, so `recv` returns it first. Returns `None` when the operation has
    // no initial response, or when its stream is empty.
    pub(crate) async fn read_initial_response(
        &mut self,
    ) -> Result<Option<DocumentObject>, SdkError<DynamicOperationError, RawMessage>> {
        let Some(unmarshaller) = &self.initial_response else {
            return Ok(None);
        };
        let Some(message) = self
            .inner
            .try_recv_initial(InitialMessageType::Response)
            .await?
        else {
            return Ok(None);
        };
        match unmarshaller.read_initial_response(&message) {
            Ok(members) => Ok(Some(members)),
            Err(error) => Err(SdkError::response_error(
                error,
                RawMessage::Decoded(message),
            )),
        }
    }

    /// Receives the next event, or `None` when the stream ends.
    ///
    /// # Errors
    ///
    /// - An exception from the service is an `SdkError::ServiceError`. The error is modeled
    ///   when the event stream union has a member for the exception, and unhandled otherwise.
    /// - A failure to read the response body is an `SdkError::DispatchFailure`.
    /// - A message that the client can't read is an `SdkError::ResponseError`.
    pub async fn recv(
        &mut self,
    ) -> Result<Option<DocumentV2>, SdkError<DynamicOperationError, RawMessage>> {
        self.inner.recv().await
    }
}

// The debug output has no event values, because a value can be `@sensitive`.
impl fmt::Debug for EventReceiver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventReceiver").finish_non_exhaustive()
    }
}
