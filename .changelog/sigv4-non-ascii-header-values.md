---
applies_to: ["client", "server", "aws-sdk-rust"]
authors: ["dnsmth", "landonxjames"]
references: ["smithy-rs#5111", "smithy-rs#5115", "smithy-rs#708"]
breaking: false
new_feature: false
bug_fix: true
---
Header values that contain non-ASCII characters, such as S3 user metadata, can be sent and signed again when built against `http` 1.6.0. `http` 1.6.0 made `HeaderValue`'s string conversions reject non-ASCII characters, which broke these values in several places. Each now converts the value's UTF-8 bytes, which accepts the same values as `http` 1.5.0:

- **Generated serializers:** `@httpHeader` and `@httpPrefixHeaders` values failed with an `InvalidField` build error in clients and servers.
- **`aws-smithy-http-server`:** schema-based servers failed to serialize a response with a non-ASCII `@httpHeader` or `@httpPrefixHeaders` value.
- **`aws-smithy-runtime-api`:** `Headers::try_insert` and `try_append` returned an error for a non-ASCII value, and `insert` and `append` panicked on a non-ASCII `String`. `HeaderValue`'s `FromStr` and `TryFrom<String>` failed the same way.
- **`aws-smithy-runtime`:** applying an endpoint whose headers contain a non-ASCII value failed with `invalid header value`, and HTTP bearer auth rejected a non-ASCII token.
- **`aws-sigv4`:** building the canonical request failed with `InvalidHeaderValue`.
- **`aws-runtime`:** applying the signature panicked on a session token that contains a non-ASCII character. Every request failed when `AWS_EXECUTION_ENV` contained a non-ASCII character, and `InvocationId::new` panicked on a non-ASCII value.
- **`aws-config`:** the ECS credentials provider rejected a non-ASCII `AWS_CONTAINER_AUTHORIZATION_TOKEN`. A token read from `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE` was already accepted.
- **`aws-smithy-http-client`:** the `test-util` DVR `ReplayingClient` panicked when replaying a recorded non-ASCII header value.
