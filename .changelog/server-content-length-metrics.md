---
applies_to: ["server"]
authors: ["wleslie"]
references: []
breaking: false
new_feature: true
bug_fix: false
---
Standard server metrics now include the sizes of request and response bodies, in bytes. They count
the body data itself, so they are measured even for bodies sent with chunked transfer encoding,
which have no `Content-Length` header.

`RequestMetrics` in `aws-smithy-http-server` has two new methods:

- `request_body_read_length()`: the request body data the service read, as it entered the service
  (before any decompression or other transformation by layers or plugins inside the service).
- `response_body_sent_length()`: the response body data the service sent, as it left the service, or
  `None` if the service produced no response.

`aws-smithy-http-server-metrics`'s `MetricsLayer` publishes them as
`smithy_server_request_body_read_length` and `smithy_server_response_body_sent_length`. They can be
disabled with `disable_default_request_body_read_length_metric()` and
`disable_default_response_body_sent_length_metric()` on `MetricsLayerBuilder`.
