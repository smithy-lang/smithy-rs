---
applies_to: ["aws-sdk-rust", "client", "server"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
The TRACE events written while `aws-sigv4` signs an event stream message, and while `aws-smithy-http` and `aws-smithy-legacy-http` send or receive one, now show the length of the message instead of its bytes.
