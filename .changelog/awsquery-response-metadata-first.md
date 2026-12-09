---
applies_to: ["client", "aws-sdk-rust"]
authors: ["Mukunth1004"]
references: ["smithy-rs#5051"]
breaking: false
new_feature: false
bug_fix: true
---
Clients for awsQuery services, such as STS, IAM and SNS, now parse a response whose `<OperationResult>` element is not the first child of `<OperationResponse>`. Elements before it, such as `<ResponseMetadata>`, are skipped. Previously the response failed to parse, for example when an S3-compatible STS endpoint returned `ResponseMetadata` first.
