---
applies_to: ["aws-sdk-rust"]
authors: ["RayanAAY-ops"]
references: ["aws-sdk-rust#1494"]
breaking: false
new_feature: false
bug_fix: true
---
`EcsCredentialsProvider` now respects the `connect_timeout` and `read_timeout` set on its builder.
