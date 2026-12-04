---
applies_to:
- aws-sdk-rust
- client
- server
authors:
- vcjana
references: []
breaking: false
new_feature: false
bug_fix: true
---

The `Debug` output of HTTP `Headers` and `Request` in `aws-smithy-runtime-api`, which the orchestrator writes to the `transmitting request` TRACE event, now redacts header values marked sensitive with `http::HeaderValue::set_sensitive`, as well as the values of the `x-amz-s3session-token`, `x-amz-sso_bearer_token`, `x-aws-ec2-metadata-token`, `x-amz-bearer`, `authentication`, `grafana-token` and `dpop` headers. `Headers` now keeps the sensitive flag of an `http::HeaderValue` passed to `insert` or `append`, so the flag also reaches the HTTP client, and an error about a value marked sensitive no longer repeats the value. Generated clients mark values of `@sensitive` members bound with `@httpHeader` as sensitive, with both the generated and the schema-based serializers. Generated servers do the same for response headers, unless they enable `schemaSerde`; with the `unredacted-logging` feature, these values now print as `Sensitive`. The `@httpApiKey` auth scheme marks the API key header as sensitive. On HTTP/2 connections, header values marked sensitive are sent as never-indexed HPACK literals, so a value repeated on every request, such as a session token, is sent in full each time instead of as a reference to an earlier request.
