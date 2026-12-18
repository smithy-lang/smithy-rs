---
applies_to: ["client", "aws-sdk-rust"]
authors: ["azkrishpy"]
references: []
breaking: false
new_feature: true
bug_fix: false
---
`aws-smithy-http-client` now honors `Expect: 100-continue` on HTTP/1.1 requests. A request carrying the header holds its body until the server sends `100 Continue`. If a final response arrives first, the body is never sent and the connection is closed. If neither arrives within `expect_continue_timeout` (one second by default), the body is sent anyway, as RFC 9110 allows. Over HTTP/2, where Hyper does not report `100 Continue`, and without an async sleep implementation, the body is sent without waiting. The wait is configurable on `Builder`, `ConnectorBuilder` and the connection-pool `Builder`. The connection pool sends such requests only over HTTP/1.
