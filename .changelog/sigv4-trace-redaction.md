---
applies_to: ["aws-sdk-rust"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
The `aws-sigv4` TRACE events written while signing a request now show the value of each query param as its length, except the params the signer adds, such as `X-Amz-Date` and `X-Amz-Credential`, and also redact the values of the `x-aws-ec2-metadata-token`, `x-amz-bearer`, `grafana-token` and `dpop` headers, and of 14 headers whose values AWS service models mark `@sensitive`, such as `x-amz-server-side-encryption-context`. The `Debug` output of `SignableRequest` now shows the query param values in its URI the same way, the `Debug` output of `SigningInstructions` now redacts the `X-Amz-Signature` and session token query params and the `authorization` header, and the `Debug` output of `SigningOutput` now redacts the signature.
