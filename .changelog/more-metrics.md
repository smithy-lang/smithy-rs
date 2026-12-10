---
applies_to: ["server"]
authors: ["wleslie"]
references: []
breaking: false
new_feature: true
bug_fix: false
---
New standard server metrics are available:

| Metric | Description |
|--------|-------------|
| `smithy_server_request_body_read_length` | Bytes of request body data the service read |
| `smithy_server_response_body_sent_length` | Bytes of response body data the service sent |
| `smithy_server_success_processing_time` | `smithy_server_processing_time`, published only for requests that succeeded |
| `smithy_server_internal_server_error` | Whether the request failed because of the server, with a response that wasn't serialized from a modeled error, such as a response constructed by a layer or HTTP plugin |

A panic that unwinds out of the Smithy service or its response body is now classified as a server
error, with an `OutcomeSource::Internal` source, whether or not middleware surrounding the service
catches it. Previously, a panic in the handler left the request without an outcome, so
`smithy_server_success`, `smithy_server_client_error`, `smithy_server_server_error` and
`smithy_server_internal_server_error` were absent, and a panic while sending the response body kept
the response's outcome, even if it was a success.

Refer to the `aws-smithy-http-server-metrics` crate root documentation for details about these and
other standard server metrics.
