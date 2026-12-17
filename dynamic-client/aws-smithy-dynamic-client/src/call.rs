/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Calls to the operations of a dynamic client.

use crate::config;
use crate::error::{DynamicOperationError, OperationNotFound};
use crate::serde::{check_input, event_stream, streaming_blob};
use crate::DynamicClient;
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime::client::orchestrator::invoke;
use aws_smithy_runtime_api::client::interceptors::context::Input;
use aws_smithy_runtime_api::client::orchestrator::HttpResponse;
use aws_smithy_runtime_api::client::result::SdkError;
use aws_smithy_schema::serde::SerializableStruct;
use aws_smithy_types::byte_stream::ByteStream;
use aws_smithy_types::DocumentV2;
pub(crate) use plugin::operation_plugin;
use plugin::per_call_plugins;
use std::fmt;
use tracing::Instrument;

mod events;
mod input;
mod output;
mod plugin;

pub use events::{EventReceiver, EventSender};
pub use input::DynamicInput;
pub use output::DynamicOutput;
pub(crate) use output::OutputStream;

/// The result of one call.
pub type CallResult = Result<DynamicOutput, SdkError<DynamicOperationError, HttpResponse>>;

/// A call to one operation. Create it with [`DynamicClient::call`], and send it with
/// [`send`](CallBuilder::send).
///
/// A call to an operation the service does not have fails when it is sent, with an
/// [`OperationNotFound`] as the source of an `SdkError::ConstructionFailure`.
///
/// The call owns a clone of the client, so the call can move to another task.
#[must_use = "a call does nothing until it is sent"]
pub struct CallBuilder {
    client: DynamicClient,
    // The index of the operation in the client's operations.
    operation: Result<usize, OperationNotFound>,
    input: DocumentV2,
    payload: Option<ByteStream>,
    events: Option<EventSender>,
    config_override: Option<config::Builder>,
}

impl CallBuilder {
    pub(crate) fn new(client: DynamicClient, operation: Result<usize, OperationNotFound>) -> Self {
        Self {
            client,
            operation,
            input: DocumentV2::Object(Default::default()),
            payload: None,
            events: None,
            config_override: None,
        }
    }

    /// Sets the input, as a [`DocumentV2`] object keyed by the Smithy member names of the input.
    ///
    /// Without an input, the call sends an empty input. Interceptors see the input as a
    /// [`DynamicInput`].
    pub fn input(mut self, input: impl Into<DocumentV2>) -> Self {
        self.input = input.into();
        self
    }

    /// Sets the payload of an operation with a `@streaming` blob input member, such as the body
    /// of an upload.
    ///
    /// The payload streams as the request body. The request gets `Content-Length` when the
    /// payload's length is known. The request gets `Content-Type` from the blob's `@mediaType`,
    /// or `application/octet-stream` for a blob without one. A header-bound input member wins
    /// over either default. Without a payload, the call sends an empty body.
    ///
    /// A retry resends a cloneable payload, such as a payload from memory or a file. A call with
    /// a one-shot stream makes one attempt.
    ///
    /// A call with a payload to an operation without a `@streaming` blob input member fails when
    /// it is sent, as an `SdkError::ConstructionFailure`, and sends no request.
    pub fn payload(mut self, payload: impl Into<ByteStream>) -> Self {
        self.payload = Some(payload.into());
        self
    }

    /// Sets the events of an operation with a `@streaming` union input member.
    ///
    /// The events stream as the request body. Each event is a [`DocumentV2`] object with one
    /// key, the name of the event's member in the event stream union. A call with events to an
    /// operation without an input event stream fails at `send()` with
    /// `SdkError::ConstructionFailure`, before it sends a request.
    ///
    /// A call to an operation with an input event stream must set events.
    ///
    /// On awsJson1_0, awsJson1_1, and rpcv2Cbor, `send()` waits for the service's first
    /// message, to read the `initial-response`. A bidirectional caller must make input available
    /// before `send()` returns if the service waits for that input.
    pub fn events(mut self, events: EventSender) -> Self {
        self.events = Some(events);
        self
    }

    /// Layers a config over the client's config, for this call only.
    ///
    /// Each field the override sets wins. A second override is layered over the first in the
    /// same way. A behavior version in the override is ignored, because it applies to a whole
    /// client.
    ///
    /// Takes the same types as [`config`](crate::client::DynamicClientBuilder::config).
    pub fn config_override(mut self, config: impl Into<config::Builder>) -> Self {
        let later = config.into();
        self.config_override = Some(match self.config_override.take() {
            Some(earlier) => earlier.merge(later),
            None => later,
        });
        self
    }

    /// Sends the call.
    pub async fn send(self) -> CallResult {
        let index = self.operation.map_err(SdkError::construction_failure)?;
        let client = self.client;
        let operation = &client.state.operations[index];
        let input = DynamicInput::new(
            self.input,
            self.payload,
            self.events,
            client.state.schemas.clone(),
            operation.clone(),
        );
        // The input is checked before any interceptor runs, so every interceptor sees an input
        // that matches the input schema.
        check_input(&client.state.schemas, input.schema(), input.members())
            .map_err(SdkError::construction_failure)?;
        if input.has_payload() && streaming_blob(input.schema()).is_none() {
            return Err(SdkError::construction_failure(UnexpectedPayload(
                operation.clone(),
            )));
        }
        let has_event_stream = event_stream(input.schema()).is_some();
        if input.has_events() && !has_event_stream {
            return Err(SdkError::construction_failure(UnexpectedEvents(
                operation.clone(),
            )));
        }
        if !input.has_events() && has_event_stream {
            return Err(SdkError::construction_failure(MissingEvents(
                operation.clone(),
            )));
        }
        let mut runtime_plugins = client
            .runtime_plugins
            .clone()
            .with_operation_plugin(client.operation_plugin(index));
        if let Some(config) = self.config_override {
            for plugin in
                per_call_plugins(&client, config).map_err(SdkError::construction_failure)?
            {
                runtime_plugins = runtime_plugins.with_operation_plugin(plugin);
            }
        }
        let service = client.state.sdk_id.as_ref();
        let name = operation.name();
        let output = invoke(service, name, Input::erase(input), &runtime_plugins)
            // Generated clients put the same span around each operation.
            .instrument(tracing::debug_span!(
                "operation",
                "rpc.service" = service,
                "rpc.method" = name,
                "sdk_invocation_id" = fastrand::u32(1_000_000..10_000_000),
            ))
            .await
            .map_err(|error| {
                error.map_service_error(|error| {
                    error
                        .downcast::<DynamicOperationError>()
                        .expect("the call's deserializer returns a `DynamicOperationError`")
                })
            })?;
        let mut output = output
            .downcast::<DynamicOutput>()
            .expect("the call's deserializer returns a `DynamicOutput`");
        output.read_initial_response().await?;
        Ok(output)
    }
}

// The debug output has no input values, because a value can be `@sensitive`.
impl fmt::Debug for CallBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let operation = self
            .operation
            .as_ref()
            .map(|index| self.client.state.operations[*index].as_str());
        f.debug_struct("CallBuilder")
            .field("operation", &operation)
            .finish_non_exhaustive()
    }
}

// The error of a call with a payload to an operation without a `@streaming` blob input member.
#[derive(Debug)]
struct UnexpectedPayload(ShapeId);

impl fmt::Display for UnexpectedPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the call has a payload, but operation `{}` has no `@streaming` blob input member",
            self.0
        )
    }
}

impl std::error::Error for UnexpectedPayload {}

// This error means a call has events for an operation without a `@streaming` union input
// member.
#[derive(Debug)]
struct UnexpectedEvents(ShapeId);

impl fmt::Display for UnexpectedEvents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the call has events, but operation `{}` has no input event stream",
            self.0
        )
    }
}

impl std::error::Error for UnexpectedEvents {}

// This error means a call has no events for an operation with a `@streaming` union input
// member.
#[derive(Debug)]
struct MissingEvents(ShapeId);

impl fmt::Display for MissingEvents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "operation `{}` has an input event stream, but the call has no events",
            self.0
        )
    }
}

impl std::error::Error for MissingEvents {}

#[cfg(test)]
mod tests;
