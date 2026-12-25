---
applies_to: ["aws-sdk-rust", "client"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
When an endpoint URL holds user info, such as `https://user:password@example.com`, the `Debug` output of the endpoint `Params` of a generated client, of `aws_smithy_types::endpoint::Endpoint`, of `aws_smithy_runtime_api::http::Request` and of `aws_sigv4::http_request::SignableRequest` now shows the user info as its length. `aws-sigv4` also leaves the user info out of the `host` header that it signs, as HTTP clients do when they send the request.
