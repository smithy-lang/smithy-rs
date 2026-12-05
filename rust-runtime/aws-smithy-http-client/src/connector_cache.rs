/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use aws_smithy_runtime_api::client::http::{HttpConnectorSettings, SharedHttpConnector};
use std::collections::HashMap;
use std::sync::RwLock;
use std::time::Duration;

// TODO(https://github.com/awslabs/aws-sdk-rust/issues/1090): CacheKey must also include ptr equality to any
// runtime components that are used—sleep_impl as a base (unless we prohibit overriding sleep impl)
// If we decide to put a DnsResolver in RuntimeComponents, then we'll need to handle that as well.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct CacheKey {
    connect_timeout: Option<Duration>,
    read_timeout: Option<Duration>,
}

impl From<&HttpConnectorSettings> for CacheKey {
    fn from(value: &HttpConnectorSettings) -> Self {
        Self {
            connect_timeout: value.connect_timeout(),
            read_timeout: value.read_timeout(),
        }
    }
}

/// The connectors an HTTP client has built, one per distinct set of connector settings.
#[derive(Debug, Default)]
pub(crate) struct ConnectorCache {
    connectors: RwLock<HashMap<CacheKey, SharedHttpConnector>>,
}

impl ConnectorCache {
    /// Returns the connector for `settings`, calling `new_connector` to build it if none is cached.
    pub(crate) fn get_or_insert_with(
        &self,
        settings: &HttpConnectorSettings,
        new_connector: impl FnOnce() -> SharedHttpConnector,
    ) -> SharedHttpConnector {
        let key = CacheKey::from(settings);
        let mut connector = self.connectors.read().unwrap().get(&key).cloned();
        if connector.is_none() {
            let mut cache = self.connectors.write().unwrap();
            // Short-circuit if another thread already wrote a connector to the cache for this key
            if !cache.contains_key(&key) {
                cache.insert(key.clone(), new_connector());
            }
            connector = cache.get(&key).cloned();
        }

        connector.expect("cache populated above")
    }
}
