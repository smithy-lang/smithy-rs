---
applies_to: ["aws-sdk-rust"]
authors: ["landonxjames"]
references: []
breaking: false
new_feature: true
bug_fix: false
---

AWS SDK clients that use the `awsJson1_0`, `restJson1`, or `rpcv2Cbor` protocol
now use schema-based serialization and deserialization instead of the legacy
per-shape `protocol_serde` code.

These protocols are now fully enabled. Every client that uses them, including
clients added in the future, uses schema-based serde.

No change in behavior or public API is expected.
