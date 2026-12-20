---
applies_to: ["client", "server", "aws-sdk-rust"]
authors: ["aad1tyaaaaa"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
`i64::try_from(Number::Float(2^63))` and `u64::try_from(Number::Float(2^64))` now return an error instead of `i64::MAX` and `u64::MAX`. Those float values are one past the integer range, but the conversion check compared them through `f64`, where `i64::MAX` and `u64::MAX` round up to the same values.
