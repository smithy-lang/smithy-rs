---
applies_to: ["server"]
authors: ["wleslie"]
references: []
breaking: true
new_feature: true
bug_fix: false
---
The API of `aws-smithy-http-server-metrics` has been simplified, reducing boilerplate and
error-proneness.

- Publishing metrics from operation handlers no longer requires a user-defined metrics entry struct.
  Operation handlers can now extract `Metrics<T>` for any `#[metrics]` struct `T` implementing
  `Default`, without declaring it anywhere else. A handler can extract several metrics types. Their
  fields are added to the request's metrics entry through the `SmithyMetricsPool`, similar to
  metrics contributed by middleware.

  ```diff
  @@ -1,16 +1,6 @@
  -#[smithy_metrics]
  -#[metrics]
  -struct MyMetrics {
  -    #[smithy_metrics(operation)]
  -    #[metrics(flatten)]
  -    operation_metrics: MyOperationMetrics,
  -}
  -
  -let layer = MetricsLayer::builder()
  -    .init_metrics(|_req| MyMetrics::default().append_on_drop(ServiceMetrics::sink()))
  -    .build();
  +let layer = MetricsLayer::new_with_sink(ServiceMetrics::sink());

   async fn get_pokemon_species(
       input: GetPokemonSpeciesInput,
       mut metrics: Metrics<MyOperationMetrics>,
   ) -> Result<GetPokemonSpeciesOutput, GetPokemonSpeciesError> { /* ... */ }
  ```

- **Breaking:** The `#[smithy_metrics]` proc-macro has been removed, as it no longer serves any
  purpose. With that removal, `aws-smithy-http-server-metrics` no longer depends onthe
  `aws-smithy-http-server-metrics-macro` crate.

- To apply container-level `#[metrics(...)]` attributes such as `rename_all` or
  `emf::dimension_sets` to the entry, define an entry type with the new **`custom_metrics!`** macro
  and pass it to `MetricsLayerBuilder::entry`:

  ```rust
  custom_metrics! {
      #[metrics(rename_all = "PascalCase")]
      pub struct MyMetrics;
  }
  let layer = MetricsLayer::builder().entry::<MyMetrics>().build();
  ```

- **Breaking:** `MetricsLayerBuilder::init_metrics` and `MetricsLayerBuilder::response_metrics` have
  been removed. To record metrics derived from the request or response, use `SmithyMetricsPool` from
  a `Layer` or `HttpPlugin` instead.
- **Breaking** (but unlikely to affect most consumers): `MetricsLayer` and `MetricsLayerBuilder` are
  now generic over only the entry and sink types, and the builder no longer has typestate type
  parameters. `MetricsLayerBuilder::build` is now an inherent method, replacing
  `DefaultMetricsBuildExt`.
- **Breaking** (but unlikely to affect most consumers): Several APIs that were previously public but
  documented as “not intended for direct use” are no longer public.
- Extracting `Metrics<T>` in a service that isn't wrapped in a `MetricsLayer` now fails with
  `MetricsError::MissingMetricsLayer`, which replaces `MetricsError::UnknownExtension`.
  `MetricsError::MetricAlreadyOpened` has been removed, as extracting the same metrics type more
  than once is now allowed.
- If the operation handler publishes two metrics structs both having a field with the same name,
  only one of those fields will be published. (Previously, both values would be sent to `metrique`,
  with consequences that depended on the sink—for example, the EMF output may have had duplicate
  keys, which could invalidate the entire entry.)
