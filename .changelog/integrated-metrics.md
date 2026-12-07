---
applies_to: ["server"]
authors: ["wleslie"]
references: ["smithy-rs#5001"]
breaking: true
new_feature: true
bug_fix: false
---
`aws-smithy-http-server` can now collect *standard server metrics* for each request. Because metrics
are collected from within the server itself, this change enables collection of certain kinds of
metrics that would be impossible to collect via external `Layer`s and `Plugin`s. Further details in
[RFC
49](https://smithy-lang.github.io/smithy-rs/design/rfcs/rfc0049_integrated_server_metrics.html).

`aws-smithy-http-server-metrics`'s `MetricsLayer` publishes these metrics when they are enabled.
`DefaultMetricsPlugin` is no longer necessary and has been removed (breaking change).

```rust
use aws_smithy_http_server_metrics::MetricsLayer;
use tower::Layer;

let config = PokemonServiceConfig::builder()
    .enable_standard_metrics()
    .build();
let app = PokemonService::builder(config)
    /* operation handlers... */
    .build()?;
let app = MetricsLayer::new().layer(app);
```

There are some minor changes to the way `aws-smithy-http-server-metrics` publishes metrics:

- Metrics are now published for unrouted requests. The `operation` field will be absent, naturally.
- Classification of requests into `success`, `client_error`, or `server_error` is now based on the
  modeled result, rather than inferred from the HTTP status code of the serialized response.
- `operation_time` is no longer published, and `disable_default_operation_time_metric` has been
  removed. Two new timings are published instead:
    - `total_time`: the time from when the request reached the service until its response was fully
      sent.
    - `processing_time`: `total_time`, minus the time spent waiting for the request body to arrive
      and sending the response. Unlike `operation_time`, it is not distorted by slow clients.
- `outstanding_requests` now counts all requests, even unrouted ones, and each request is now
  counted for its entire duration, including the time it takes to send the response back to the
  client.
- `service_version` is no longer published for services that don't have a version. (Previously an
  empty string was published.)
- `http_status_code` reflects the final status code sent to the client. (Previously, outer layers
  could modify the status code, and these modifications would not be reflected in
  `http_status_code`.)


`aws-smithy-http-server` also exposes a new `RequestMetrics` API to allow other metrics-publishing
libraries (not just `aws-smithy-http-server-metrics`) to consume the collected metrics.

```rust
use aws_smithy_http_server::metrics::RequestExt;
request.on_finish(|metrics| {
    if let Some(metrics) = metrics {
        // Publish `metrics`.
    }
});
```

In addition to the removal of `DefaultMetricsPlugin`, the following changes to
`aws-smithy-http-server` are technically also breaking, but unlikely to affect most applications:

- The fully parameterized type of generated services has changed. This is a breaking change if your
  service's code spells out the complete name of the service type.
    - Before: `PokemonService<RoutingService<RestRouter<Route>, RestJson1>>`
    - After: `PokemonService<MetricsService<RoutingService<RestRouter<Route<RequestBody>>, RestJson1>>>`
- `MetricsService` converts each request's body to a `RequestBody` before passing the request on.
  With generated serde, layers and HTTP plugins configured on the service now receive
  `http::Request<RequestBody>`, as they already did with schema-based serde. Middleware that is
  generic over the request body type is unaffected; middleware written for a specific body type,
  such as `hyper::body::Incoming`, must be updated.
- With generated serde, the builder constructors (`PokemonService::builder` and the deprecated
  `builder_with_plugins` and `builder_without_plugins`) no longer have a request body type
  parameter: the builder's body type is always `RequestBody`.
- For services that directly use the `Router` trait API: the `Ok` variant of `Router::match_route`'s
  return type is now wrapped in the `RouteMatch` struct.
- `RestRouter`, `AwsJsonRouter` and `RpcV2CborRouter` no longer implement `FromIterator`, and
  `AwsJsonRouter::from_owned` and `RpcV2CborRouter::from_owned` are removed. These were
  implementation details that were not intended to become part of the public API.

`aws-smithy-http-server` moves to 0.70.0 because of these changes. `aws-smithy-http-server-metrics`
moves to 0.5.0, to depend on it. This new version of `aws-smithy-http-server-metrics` removes the
`aws-smithy-http-server-065` and `aws-smithy-legacy-http-server` features, as it now requires
functionality that is not present in older versions of `aws-smithy-http-server`.
