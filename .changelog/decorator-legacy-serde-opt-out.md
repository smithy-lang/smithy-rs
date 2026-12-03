---
applies_to: ["client"]
authors: ["landonxjames"]
references: ["smithy-rs#5075"]
breaking: false
new_feature: true
bug_fix: false
---

`ClientCodegenDecorator.requiresLegacySerde` lets a codegen decorator keep a
client on the legacy `protocol_serde` serializers and parsers when it customizes
them and has no schema-serde equivalent. Like the `disableSchemaSerde` codegen
setting, it can only turn schema serde off.
