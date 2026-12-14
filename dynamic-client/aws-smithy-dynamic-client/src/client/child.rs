/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// Building a child client for a call to the same service, such as S3 Express `CreateSession`.

use super::DynamicClient;
use crate::config;
use crate::error::BuildError;
use aws_smithy_lang::{Model, ShapeId};
use aws_smithy_runtime_api::client::runtime_components::{
    RuntimeComponents, RuntimeComponentsBuilder,
};
use aws_smithy_types::config_bag::{ConfigBag, Storable, StoreReplace};
use std::sync::Arc;

// The parts of a built client that a child client needs. The builder stores this in a config
// layer, so a runtime plugin can build a child from the config bag of a call.
#[derive(Clone, Debug)]
pub(crate) struct ChildClientParts(Arc<Parts>);

#[derive(Debug)]
struct Parts {
    model: Arc<Model>,
    service: ShapeId,
    config: config::Builder,
}

impl ChildClientParts {
    pub(crate) fn new(model: Model, service: ShapeId, config: config::Builder) -> Self {
        Self(Arc::new(Parts {
            model: Arc::new(model),
            service,
            config,
        }))
    }

    // Builds a child client with the calling operation's runtime components. The child clears
    // the config's interceptors. Its runtime plugins add their own.
    fn build(
        &self,
        runtime_components: RuntimeComponentsBuilder,
    ) -> Result<DynamicClient, BuildError> {
        let mut config = self.0.config.clone();
        config.interceptors.clear();
        config.runtime_components = Some(runtime_components);
        super::DynamicClientBuilder::from_parts(
            self.0.model.as_ref().clone(),
            self.0.service.clone(),
            config,
        )
        .build()
    }
}

impl Storable for ChildClientParts {
    type Storer = StoreReplace<Self>;
}

// Holds the calling operation's per-call override for the child's call. The override's
// interceptors are cleared.
#[derive(Clone, Debug)]
pub(crate) struct PerCallConfig(pub(crate) config::Builder);

impl Storable for PerCallConfig {
    type Storer = StoreReplace<Self>;
}

impl DynamicClient {
    /// Builds a client for the same service from the context of a call to this client.
    ///
    /// The child copies the calling operation's runtime components, then clears their
    /// interceptors. The child's runtime plugins add their own interceptors. The returned config
    /// is the call's config override, for the child's call.
    ///
    /// This is for customizations that call another operation of the same service, such as S3
    /// Express `CreateSession`. It is not a stable API.
    #[doc(hidden)]
    pub fn child_from_call_context(
        cfg: &ConfigBag,
        runtime_components: &RuntimeComponents,
    ) -> Result<(Self, Option<config::Builder>), BuildError> {
        let parts = cfg.load::<ChildClientParts>().ok_or_else(|| {
            BuildError::invalid_config("the config bag has no child client".into())
        })?;
        let per_call = cfg.load::<PerCallConfig>().map(|config| config.0.clone());
        let mut components = runtime_components.to_builder();
        components.set_interceptors(std::iter::empty());
        let client = parts.build(components)?;
        Ok((client, per_call))
    }
}
