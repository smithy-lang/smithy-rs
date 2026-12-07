---
applies_to: ["aws-sdk-rust"]
authors: ["landonxjames"]
references: []
breaking: false
new_feature: true
bug_fix: false
---

The following AWS SDK client now uses schema-based serialization and
deserialization instead of the legacy per-shape `protocol_serde` code.

`awsQuery`:

- `aws-sdk-cloudsearch`

No change in behavior or public API is expected.
