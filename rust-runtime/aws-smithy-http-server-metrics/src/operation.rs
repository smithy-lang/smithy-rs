/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Metrics recorded by operation handlers.

use std::ops::Deref;
use std::ops::DerefMut;

use metrique::AppendAndCloseOnDrop;
use metrique::RootMetric;
use metrique_core::CloseEntry;
use metrique_util::MetricsPool;
use metrique_util::MetricsPoolHandle;
use metrique_writer::EntrySink;
use thiserror::Error;

use crate::pool::SmithyMetricsPool;
use crate::types::empty_response_body;
use crate::types::HttpRequestParts;
use crate::types::HttpResponse;
use crate::types::HttpStatusCode;
use aws_smithy_http_server::request::FromParts;
use aws_smithy_http_server::response::IntoResponse;

/// Metrics that an operation handler records into the request's metrics entry.
///
/// Extracting `Metrics<T>` in an operation handler starts from `T::default()`. When the
/// `Metrics<T>` is dropped, its fields are contributed to the request's metrics entry through the
/// [`SmithyMetricsPool`]. A handler can extract any number of metrics types.
///
/// Extraction fails, rejecting the request, if the service is not wrapped in a
/// [`MetricsLayer`](crate::MetricsLayer).
///
/// # Example
///
/// ```rust, ignore
/// #[metrics]
/// #[derive(Default)]
/// pub struct GetPokemonSpeciesMetrics {
///     requested_pokemon_name: Option<String>,
/// }
///
/// pub async fn get_pokemon_species(
///     input: input::GetPokemonSpeciesInput,
///     mut metrics: Metrics<GetPokemonSpeciesMetrics>,
/// ) -> Result<output::GetPokemonSpeciesOutput, error::GetPokemonSpeciesError> {
///     metrics.requested_pokemon_name = Some(input.name.clone());
///     // ...
/// }
/// ```
pub struct Metrics<T>
where
    T: CloseEntry,
    MetricsPoolHandle: EntrySink<RootMetric<T>>,
{
    guard: AppendAndCloseOnDrop<T, MetricsPoolHandle>,
    // Owns the pool of a test instance, which discards it. Declared after `guard` so that the
    // metrics are appended before the pool is dropped.
    _test_pool: Option<MetricsPool>,
}

impl<T> Metrics<T>
where
    T: CloseEntry + Default,
    MetricsPoolHandle: EntrySink<RootMetric<T>>,
{
    /// Create a test instance that discards metrics
    ///
    /// Use this in tests when you need to provide metrics to handlers
    /// but don't care about capturing the output.
    pub fn test() -> Self {
        let pool = MetricsPool::new();
        Self {
            guard: metrique::append_and_close(T::default(), pool.handle()),
            _test_pool: Some(pool),
        }
    }
}

impl<T> Deref for Metrics<T>
where
    T: CloseEntry,
    MetricsPoolHandle: EntrySink<RootMetric<T>>,
{
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<T> DerefMut for Metrics<T>
where
    T: CloseEntry,
    MetricsPoolHandle: EntrySink<RootMetric<T>>,
{
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl<Protocol, T> FromParts<Protocol> for Metrics<T>
where
    T: CloseEntry + Default,
    MetricsPoolHandle: EntrySink<RootMetric<T>>,
{
    type Rejection = MetricsError;

    fn from_parts(parts: &mut HttpRequestParts) -> Result<Self, Self::Rejection> {
        let pool = parts
            .extensions
            .get::<SmithyMetricsPool>()
            .ok_or(MetricsError::MissingMetricsLayer)?;
        Ok(Self {
            guard: metrique::append_and_close(T::default(), MetricsPoolHandle::clone(pool)),
            _test_pool: None,
        })
    }
}

/// A type of error which can be returned when attempting to set metrics.
#[derive(Error, Debug)]
pub enum MetricsError {
    /// The service is not wrapped in a [`MetricsLayer`](crate::MetricsLayer).
    #[error("operation metrics require the service to be wrapped in a `MetricsLayer`")]
    MissingMetricsLayer,
}

impl<Protocol> IntoResponse<Protocol> for MetricsError {
    fn into_response(self) -> HttpResponse {
        let mut response = HttpResponse::new(empty_response_body());
        *response.status_mut() = HttpStatusCode::INTERNAL_SERVER_ERROR;
        response
    }

    fn into_response_with_protocol(
        self,
        protocol: &dyn aws_smithy_http_server::schema::ServerProtocol,
    ) -> HttpResponse {
        protocol.serialize_error(&self)
    }
}

mod schema {
    use super::MetricsError;
    use aws_smithy_http_server::schema::HttpModeledError;
    use aws_smithy_schema::serde::{SerdeError, SerializableStruct, ShapeSerializer};
    use aws_smithy_schema::{shape_id, Schema, ShapeType, StringTrait, TraitMap};
    use std::sync::LazyLock;

    static ERROR_TRAITS: LazyLock<TraitMap> = LazyLock::new(|| {
        let mut traits = TraitMap::new();
        traits.insert(Box::new(StringTrait::new(
            shape_id!("smithy.api", "error"),
            "server",
        )));
        traits
    });

    static METRICS_ERROR_SCHEMA: Schema<'static> = Schema::new_struct(
        shape_id!("aws.smithy.http.server.metrics", "MetricsError"),
        ShapeType::Structure,
        &[],
    )
    .with_traits(&ERROR_TRAITS);

    impl SerializableStruct for MetricsError {
        fn schema(&self) -> &Schema<'_> {
            &METRICS_ERROR_SCHEMA
        }

        fn serialize_members(&self, _: &mut dyn ShapeSerializer) -> Result<(), SerdeError> {
            Ok(())
        }
    }

    impl HttpModeledError for MetricsError {
        fn status_code(&self) -> u16 {
            500
        }
    }
}

#[cfg(test)]
mod tests {
    use metrique::unit_of_work::metrics;

    use super::*;

    #[metrics]
    #[derive(Default)]
    struct TestMetrics {
        value: Option<u32>,
    }

    #[test]
    fn extraction_is_rejected_without_metrics_layer() {
        let (mut parts, ()) = http::Request::new(()).into_parts();
        let result = <Metrics<TestMetrics> as FromParts<()>>::from_parts(&mut parts);
        assert!(matches!(result, Err(MetricsError::MissingMetricsLayer)));
    }

    #[test]
    fn extraction_contributes_to_the_pool() {
        let pool = MetricsPool::new();
        let (mut parts, ()) = http::Request::new(()).into_parts();
        parts
            .extensions
            .insert(SmithyMetricsPool::new(pool.handle()));
        for value in [1, 2] {
            let mut metrics =
                <Metrics<TestMetrics> as FromParts<()>>::from_parts(&mut parts).expect("extracts");
            metrics.value = Some(value);
        }
        // Both extractions are contributed, and the later one wins the field-name collision.
        let entry = metrique::test_util::to_test_entry(metrique::RootEntry::new(
            metrique::CloseValue::close(pool),
        ));
        assert_eq!(entry.metrics["value"], 2);
    }

    #[test]
    fn test_instance_discards_metrics() {
        let mut metrics = Metrics::<TestMetrics>::test();
        metrics.value = Some(1);
        drop(metrics);
    }
}
