---
applies_to: ["aws-sdk-rust"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: false
---
S3 and S3 Control now validate that `Region` is a valid host label when constructing endpoints, as other services already do. The check also applies when `endpoint_url` is set, so a `Region` that is not a valid host label, for example an empty string, now fails with an `InvalidParams` error when the request is constructed.
