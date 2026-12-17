/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// A child client calls the same service for a customization, such as S3 Express `CreateSession`.
// `build()` builds the child once, and the child shares the `ServiceState` of its client. The
// child's calls run only the interceptors of customizations, because the user never makes the
// child's calls.

use super::DynamicClient;
use crate::config::{self, ClaimedCustomization};
use crate::error::BuildError;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
use aws_smithy_runtime_api::client::runtime_plugin::{Order, RuntimePlugin, SharedRuntimePlugin};
use aws_smithy_types::config_bag::{ConfigBag, FrozenLayer, Storable, StoreReplace};
use std::borrow::Cow;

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

// Replaces each plugin that claims no customization with one that drops the plugin's
// interceptors. The child keeps the plugin's config layer and its other components.
pub(crate) fn keep_customization_interceptors(plugins: &mut [SharedRuntimePlugin]) {
    for plugin in plugins {
        let claims_a_customization = plugin
            .config()
            .is_some_and(|layer| layer.load::<ClaimedCustomization>().next().is_some());
        if !claims_a_customization {
            *plugin = SharedRuntimePlugin::new(WithoutInterceptors(plugin.clone()));
        }
    }
}

// A runtime plugin without the interceptors of the plugin it wraps.
#[derive(Debug)]
struct WithoutInterceptors(SharedRuntimePlugin);

impl RuntimePlugin for WithoutInterceptors {
    fn order(&self) -> Order {
        self.0.order()
    }

    fn config(&self) -> Option<FrozenLayer> {
        self.0.config()
    }

    // The wrapped plugin returns only the components it adds. Clearing the interceptors of the
    // returned components drops only the wrapped plugin's interceptors.
    fn runtime_components(
        &self,
        current: &RuntimeComponentsBuilder,
    ) -> Cow<'_, RuntimeComponentsBuilder> {
        let mut components = self.0.runtime_components(current).into_owned();
        components.set_interceptors(std::iter::empty());
        Cow::Owned(components)
    }
}

impl DynamicClient {
    /// Returns the child client from `cfg`, the config bag of a call to this client. The child
    /// calls the same service.
    ///
    /// The returned config is the call's config override, keeping only the interceptors of
    /// customizations, for the child's call.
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
        let per_call = cfg.load::<PerCallConfig>().map(|config| {
            let mut config = config.0.clone();
            keep_customization_interceptors(&mut config.runtime_plugins);
            config
        });
        Ok((child.0.clone(), per_call))
    }
}
