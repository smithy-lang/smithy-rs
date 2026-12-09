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

Redact request headers bound to `@sensitive` members in TRACE logs. Clients that use schema-based serialization now mark these header values as sensitive, and the `Debug` output of `Headers` in `aws-smithy-runtime-api` redacts any value marked sensitive. Previously only a fixed list of header names was redacted.

- **Covered:** the request headers of services using the awsJson1_0, awsJson1_1, or restJson1 protocols, plus the services allowlisted for schema-based serialization. Examples are Amazon Lex session and request attributes, Amazon Bedrock request metadata, and Amazon SageMaker custom attributes.
- **Not covered:** response headers, the headers of services that still use the generated serializers (such as Amazon S3), and the signer's TRACE output. The fixed list of header names still applies to all of them.
