---
applies_to: ["aws-sdk-rust"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
The `aws-sigv4` TRACE events written while signing a request now also redact the session token query param under any name that `session_token_name_override` gives it, and the values of the `x-aws-ec2-metadata-token`, `x-amz-bearer`, `grafana-token` and `dpop` headers. The `Debug` output of `SignableRequest` now also redacts the session token in the query string of its URI, and the `Debug` output of `SigningInstructions` now redacts the session token query param and the `authorization` header.
