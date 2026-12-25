---
applies_to: ["aws-sdk-rust", "client"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
The `Debug` output of `aws_smithy_runtime_api::http::Headers`, and so of the requests and responses that clients log at TRACE level and of `PresignedRequest`, now shows the value of each header as its length, except headers that describe the message or the SDK that sends it, such as `content-type`, `host`, `user-agent`, `amz-sdk-invocation-id`, `x-amz-request-id` and `x-amzn-requestid`.
