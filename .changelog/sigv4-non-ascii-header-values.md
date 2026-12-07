---
applies_to: ["aws-sdk-rust"]
authors: ["dnsmth"]
references: ["smithy-rs#708"]
breaking: false
new_feature: false
bug_fix: true
---
`aws-sigv4` signs header values that contain non-ASCII characters again when built against `http` 1.6.0. `http` 1.6.0 made `HeaderValue::from_str` reject non-ASCII characters, so signing a request with such a header value (for example S3 user metadata) failed with `InvalidHeaderValue` while building the canonical request. Header values and the session token are now converted with `HeaderValue::from_bytes`, which still accepts them.
