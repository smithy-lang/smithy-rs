/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::error::DynamicOperationError;
use aws_smithy_http::event_stream::Receiver;
use aws_smithy_runtime_api::client::result::SdkError;
use aws_smithy_types::event_stream::RawMessage;
use aws_smithy_types::DocumentV2;
use std::fmt;

/// The events of an operation's output event stream.
///
/// Each event is a document object with one key, the name of the event's member in the event
/// stream union, such as `{"note": {"text": "hi"}}`. An event that the model doesn't have, such
/// as one that a newer service sends, is an empty object.
pub struct EventReceiver {
    inner: Receiver<DocumentV2, DynamicOperationError>,
}

impl EventReceiver {
    pub(crate) fn new(inner: Receiver<DocumentV2, DynamicOperationError>) -> Self {
        Self { inner }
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
