---
applies_to: ["aws-sdk-rust"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
The `aws-sigv4` TRACE events written while signing a request now redact sensitive header and query param values, such as SSE-C customer keys and the session token, including a session token signed under an overridden name such as the S3 Express `x-amz-s3session-token`. The values of the `x-amz-sso_bearer_token`, `x-aws-ec2-metadata-token`, `x-amz-bearer`, `authentication`, `grafana-token` and `dpop` headers are redacted too. The `Debug` output of `SignableRequest` and `SigningInstructions` applies the same redaction.
