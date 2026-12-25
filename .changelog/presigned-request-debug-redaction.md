---
applies_to: ["aws-sdk-rust"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
The `Debug` output of `PresignedRequest` now prints its request in an `http_request` field, in place of the `method`, `uri` and `headers` fields, as the `Debug` output of `aws_smithy_runtime_api::http::Request` does. That output shows the value of each query param of the URI as its length, for example `X-Amz-Signature=** redacted (length=64) **`. `PresignedRequest::uri` still returns the full presigned URL.
