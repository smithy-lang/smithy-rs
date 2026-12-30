---
applies_to: ["aws-sdk-rust"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
The `aws-sigv4` TRACE events written while signing a request, and the `Debug` output of `SignableRequest`, now show the value of each header as its length, except headers that describe the request or the SDK that sends it, such as `host`, `content-type`, `content-length`, `x-amz-date`, `x-amz-content-sha256`, the `x-amz-checksum-*` headers and `amz-sdk-invocation-id`.
