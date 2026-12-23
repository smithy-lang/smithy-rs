---
applies_to: ["client", "server"]
authors: ["planethunter86"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
`codegen-serde` now generates `Serialize` for `bigInteger` and `bigDecimal` members, written as a string holding the exact value, which the generated `Deserialize` implementations already read. Previously, code generation failed with `NoSuchElementException: Key class ...BigIntegerShape is missing in the map` for any model whose serialized shapes reached one.
