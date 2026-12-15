---
applies_to: ["aws-sdk-rust"]
authors: ["rcoh"]
references: []
breaking: false
new_feature: false
bug_fix: false
---
`aws-sigv4` signs a request with about 40% fewer heap allocations and 12-26% less CPU time. The canonical request is hashed as it is written instead of being built as a `String` first, header names and values are no longer copied into temporary strings, and signing dates are formatted without `format!`. Signatures and every other output are unchanged.
