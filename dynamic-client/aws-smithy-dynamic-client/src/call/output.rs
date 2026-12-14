/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use super::EventReceiver;
use crate::error::DynamicOperationError;
use aws_smithy_runtime_api::client::orchestrator::HttpResponse;
use aws_smithy_runtime_api::client::result::SdkError;
use aws_smithy_runtime_api::http::StatusCode;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::byte_stream::ByteStream;
use aws_smithy_types::event_stream::RawMessage;
use aws_smithy_types::DocumentV2;
use std::fmt;

/// The output of one successful call.
pub struct DynamicOutput {
    members: DocumentV2,
    stream: Option<OutputStream>,
}

// The `@streaming` member of an output. An output has at most one, so it has a payload or events,
// never both.
pub(crate) enum OutputStream {
    Payload(ByteStream),
    Events(EventReceiver),
}

impl DynamicOutput {
    pub(crate) fn new(members: DocumentV2, stream: Option<OutputStream>) -> Self {
        Self { members, stream }
    }

    // Reads an RPC operation's `initial-response` message and merges its members into the output.
    pub(crate) async fn read_initial_response(
        &mut self,
    ) -> Result<(), SdkError<DynamicOperationError, HttpResponse>> {
        let Some(OutputStream::Events(events)) = &mut self.stream else {
            return Ok(());
        };
        let Some(members) = events
            .read_initial_response()
            .await
            .map_err(initial_response_error)?
        else {
            return Ok(());
        };
        let DocumentV2::Object(output) = &mut self.members else {
            return Ok(());
        };
        output.extend(members);
        Ok(())
    }

    /// Returns the output members, as a document object keyed by the Smithy member names of the
    /// output.
    pub fn members(&self) -> &DocumentV2 {
        &self.members
    }

    /// Returns the output members, consuming the output.
    pub fn into_members(self) -> DocumentV2 {
        self.members
    }

    /// Takes the payload of an operation with a `@streaming` blob output member, such as the
    /// body of a download.
    ///
    /// The payload streams the response body, so `send()` returns before the caller reads the
    /// body. Taking the payload leaves the members readable. Returns `None` for an operation
    /// without a `@streaming` blob output member, and after the first take.
    pub fn take_payload(&mut self) -> Option<ByteStream> {
        match self.stream.take() {
            Some(OutputStream::Payload(payload)) => Some(payload),
            stream => {
                self.stream = stream;
                None
            }
        }
    }

    /// Takes the events of an operation with an output event stream.
    ///
    /// The events stream from the response body. On REST protocols, `send()` returns before the
    /// service sends them. On awsJson1_0, awsJson1_1, and rpcv2Cbor, `send()` waits for the
    /// service's first message, to read the `initial-response`. A bidirectional caller must make
    /// input available before `send()` returns if the service waits for that input.
    ///
    /// Interceptors see the output before the `initial-response` members are merged into it.
    /// Taking the events leaves the members readable. Returns `None` for an operation without an
    /// output event stream, and after the first take.
    pub fn take_events(&mut self) -> Option<EventReceiver> {
        match self.stream.take() {
            Some(OutputStream::Events(events)) => Some(events),
            stream => {
                self.stream = stream;
                None
            }
        }
    }
}

// The orchestrator's response is gone once it returns, so an error that `send()` reads after
// that point carries an empty response with the success status.
fn initial_response_error(
    error: SdkError<DynamicOperationError, RawMessage>,
) -> SdkError<DynamicOperationError, HttpResponse> {
    SdkError::response_error(
        error,
        HttpResponse::new(
            StatusCode::try_from(200).expect("200 is a valid status code"),
            SdkBody::empty(),
        ),
    )
}

// The debug output has no output values, because a value can be `@sensitive`.
// TODO(dynamic-client): Print the output values and redact the `@sensitive` ones, as a generated
// output does, by walking the output schema.
impl fmt::Debug for DynamicOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DynamicOutput").finish_non_exhaustive()
    }
}
