---
applies_to:
- aws-sdk-rust
- client
authors:
- landonxjames
references:
- smithy-rs#4678
breaking: false
new_feature: false
bug_fix: true
---

Redact more credentials in TRACE logs. With TRACE logging enabled, the SSO credentials provider logged the IAM Identity Center access token, which `aws-sdk-sso` sends in the `x-amz-sso_bearer_token` header.

- **Header values:** The `Debug` output of `Headers` in `aws-smithy-runtime-api` and the canonical requests that `aws-sigv4` logs now also redact `x-amz-sso_bearer_token`, `x-amz-s3session-token` (S3 Express One Zone), and `authentication` (Amazon WorkDocs).
- **Signer logs:** The `Debug` output of `aws-sigv4`'s `SignableRequest`, which the signer logs before signing, now redacts the same headers. Logged canonical requests also redact the session token in the query string of presigned requests, and the session token header when `session_token_name_override` renames it.
