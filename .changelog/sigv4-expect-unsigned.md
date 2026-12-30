---
applies_to: ["aws-sdk-rust"]
authors: ["azkrishpy"]
references: []
breaking: false
new_feature: false
bug_fix: false
---
`aws-sigv4` no longer signs an `Expect` header by default, like `transfer-encoding`. Proxies and some servers answer or remove the header, so a signed `Expect` can fail signature validation.
