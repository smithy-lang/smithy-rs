/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Types for service customization plugins.

use aws_smithy_lang::{Model, ShapeId};
use aws_smithy_runtime_api::http::Response as HttpResponse;
use aws_smithy_types::config_bag::{Storable, StoreAppend};
use aws_smithy_types::error::metadata::Builder as ErrorMetadataBuilder;
use std::error::Error;
use std::fmt;
use std::sync::Arc;

/// A customization ID that a plugin implements.
///
/// A plugin stores one in its config layer for each ID it implements. The client checks the
/// claims when it builds, against the customizations the service requires. A claim in a
/// per-call config has no effect, because the check runs once, at build time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimedCustomization {
    id: ShapeId,
}

impl ClaimedCustomization {
    /// Creates a claim for `id`.
    pub const fn new(id: ShapeId) -> Self {
        Self { id }
    }

    /// Returns the claimed ID.
    pub fn id(&self) -> &ShapeId {
        &self.id
    }
}

impl Storable for ClaimedCustomization {
    type Storer = StoreAppend<Self>;
}

// TODO(aws-smithy-lang): Move `TransformModel` into `aws-smithy-lang`. Model transformation
// belongs in the model crate. L16 in https://github.com/smithy-lang/smithy-rs/issues/5096
// tracks the move.

/// Changes a Smithy model before a dynamic client builds schemas from it.
///
/// A plugin stores a [`SharedModelTransformer`] in its config layer for each transform it
/// supplies. The client applies the transforms in plugin order.
pub trait TransformModel: Send + Sync + fmt::Debug {
    /// Returns a short name for this transform, used in errors.
    fn name(&self) -> &'static str;

    /// Applies this transform to `model` for `service`.
    ///
    /// Returns `model` unchanged when the transform does not apply to `service`.
    fn apply(&self, model: Model, service: &ShapeId) -> Result<Model, ModelTransformerError>;
}

/// The error that a [`TransformModel`] returns when it fails.
#[derive(Debug)]
pub struct ModelTransformerError {
    source: Box<dyn Error + Send + Sync>,
}

impl ModelTransformerError {
    /// Creates an error from `source`.
    pub fn new(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

impl fmt::Display for ModelTransformerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the model transform failed")
    }
}

impl Error for ModelTransformerError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Holds a [`TransformModel`] that a runtime plugin stores in its config layer.
#[derive(Clone)]
pub struct SharedModelTransformer {
    transform: Arc<dyn TransformModel>,
}

impl SharedModelTransformer {
    /// Creates a shareable transform from `transform`.
    pub fn new(transform: impl TransformModel + 'static) -> Self {
        Self {
            transform: Arc::new(transform),
        }
    }
}

impl TransformModel for SharedModelTransformer {
    fn name(&self) -> &'static str {
        self.transform.name()
    }

    fn apply(&self, model: Model, service: &ShapeId) -> Result<Model, ModelTransformerError> {
        self.transform.apply(model, service)
    }
}

impl fmt::Debug for SharedModelTransformer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SharedModelTransformer")
            .field(&self.name())
            .finish()
    }
}

impl Storable for SharedModelTransformer {
    type Storer = StoreAppend<Self>;
}

// `#[doc(hidden)]` on the response interpretation items is by design. Only the customization
// plugins in this workspace implement them.

/// Changes how a dynamic client reads a response, before the client builds the output or the
/// error.
///
/// A plugin stores a [`SharedResponseInterpreter`] in its config layer. The client runs the
/// interpreters in plugin order.
#[doc(hidden)]
pub trait InterpretResponse: Send + Sync + fmt::Debug {
    /// Returns whether a non-streaming response with a success status is an error.
    ///
    /// The client reads the response as an error when any interpreter returns true.
    fn is_error(&self, context: &ResponseContext<'_>) -> bool {
        let _ = context;
        false
    }

    /// Changes the error metadata that the protocol parsed from an error response, and returns
    /// it.
    ///
    /// The client calls this before it looks up the error code in the model.
    fn error_metadata(
        &self,
        context: &ResponseContext<'_>,
        metadata: ErrorMetadataBuilder,
    ) -> ErrorMetadataBuilder {
        let _ = context;
        metadata
    }
}

/// Holds the response that an [`InterpretResponse`] reads.
#[doc(hidden)]
#[derive(Debug)]
pub struct ResponseContext<'a> {
    response: &'a HttpResponse,
}

impl<'a> ResponseContext<'a> {
    /// Creates a context for `response`.
    pub fn new(response: &'a HttpResponse) -> Self {
        Self { response }
    }

    /// Returns the response.
    pub fn response(&self) -> &'a HttpResponse {
        self.response
    }
}

/// Holds an [`InterpretResponse`] that a runtime plugin stores in its config layer.
#[doc(hidden)]
#[derive(Clone)]
pub struct SharedResponseInterpreter {
    interpreter: Arc<dyn InterpretResponse>,
}

impl SharedResponseInterpreter {
    /// Creates a shareable interpreter from `interpreter`.
    pub fn new(interpreter: impl InterpretResponse + 'static) -> Self {
        Self {
            interpreter: Arc::new(interpreter),
        }
    }
}

impl InterpretResponse for SharedResponseInterpreter {
    fn is_error(&self, context: &ResponseContext<'_>) -> bool {
        self.interpreter.is_error(context)
    }

    fn error_metadata(
        &self,
        context: &ResponseContext<'_>,
        metadata: ErrorMetadataBuilder,
    ) -> ErrorMetadataBuilder {
        self.interpreter.error_metadata(context, metadata)
    }
}

impl fmt::Debug for SharedResponseInterpreter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SharedResponseInterpreter")
            .field(&self.interpreter)
            .finish()
    }
}

impl Storable for SharedResponseInterpreter {
    type Storer = StoreAppend<Self>;
}
