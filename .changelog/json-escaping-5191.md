---
applies_to: ["client", "server", "aws-sdk-rust"]
authors: ["GNP50"]
references: ["smithy-rs#5191"]
breaking: false
new_feature: false
bug_fix: false
---
Faster JSON string serialization: escaped strings are written directly into the output buffer.
