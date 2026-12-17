/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// A child client calls the same service for a customization, such as S3 Express `CreateSession`.
// `build()` builds the child once, and the child shares the `ServiceState` of its client.

use super::DynamicClient;
use crate::config;
use crate::error::BuildError;
use aws_smithy_types::config_bag::{ConfigBag, Storable, StoreReplace};

// Holds the child client. `build()` stores it in a config layer, so a runtime plugin can find the
// child from the config bag of a call.
#[derive(Clone, Debug)]
pub(crate) struct ChildClient(pub(crate) DynamicClient);

impl Storable for ChildClient {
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
    /// Returns the child client from `cfg`, the config bag of a call to this client. The child
    /// calls the same service.
    ///
    /// The returned config is the call's config override, for the child's call.
    ///
    /// This is for customizations that call another operation of the same service, such as S3
    /// Express `CreateSession`. It is not a stable API.
    #[doc(hidden)]
    pub fn child_from_call_context(
        cfg: &ConfigBag,
    ) -> Result<(Self, Option<config::Builder>), BuildError> {
        let child = cfg.load::<ChildClient>().ok_or_else(|| {
            BuildError::invalid_config("the config bag has no child client".into())
        })?;
        let per_call = cfg.load::<PerCallConfig>().map(|config| config.0.clone());
        Ok((child.0.clone(), per_call))
    }
}
