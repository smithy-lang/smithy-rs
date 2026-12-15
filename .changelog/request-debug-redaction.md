---
applies_to: ["client", "aws-sdk-rust"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
The `Debug` output of `aws_smithy_runtime_api::http::Request` no longer includes the body, and shows the value of each query param as its length, for example `key=** redacted (length=14) **`. The orchestrator's TRACE log of each request it sends uses this output.
