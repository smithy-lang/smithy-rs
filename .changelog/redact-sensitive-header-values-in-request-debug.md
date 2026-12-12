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

The `Debug` output of `Headers` in `aws-smithy-runtime-api`, which the orchestrator writes to the `transmitting request` TRACE event, now also redacts the values of the `x-aws-ec2-metadata-token`, `x-amz-bearer`, `grafana-token` and `dpop` headers. `Headers` now also keeps the sensitive flag of an `http` 0.2 `HeaderValue` passed to `insert` or `append`, and an error about a value marked sensitive no longer repeats the value. Clients that use the generated serializers, such as Amazon S3, now mark values of `@sensitive` members bound with `@httpHeader` as sensitive, as clients that use schema-based serialization already do. Generated servers do the same for response headers, unless they enable `schemaSerde`; with the `unredacted-logging` feature, these values now print as `Sensitive`. The `@httpApiKey` auth scheme marks the API key header as sensitive. On HTTP/2 connections, header values marked sensitive are sent as never-indexed HPACK literals, so a value repeated on every request is sent in full each time instead of as a reference to an earlier request.
