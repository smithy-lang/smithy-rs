/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

#![allow(missing_docs)]

use metrique::unit_of_work::metrics;

#[metrics]
#[derive(Default, Clone)]
pub struct GetPokemonSpeciesMetrics {
    pub requested_pokemon_name: Option<String>,
    pub found: Option<bool>,
}

#[metrics]
#[derive(Default, Clone)]
pub struct GetStorageMetrics {
    pub user: Option<String>,
    pub authenticated: Option<bool>,
}

#[metrics]
#[derive(Default, Clone)]
pub struct GetServerStatisticsMetrics {
    pub total_calls: Option<String>,
}

#[metrics]
#[derive(Default, Clone)]
pub struct CapturePokemonMetrics {
    pub requested_region: Option<String>,
    pub supported_region: Option<bool>,
}

#[metrics]
#[derive(Default, Clone)]
pub struct CheckHealthMetrics {
    pub health_check_count: Option<usize>,
}

#[metrics]
#[derive(Default, Clone)]
pub struct StreamPokemonRadioMetrics {
    pub stream_url: Option<String>,
}
