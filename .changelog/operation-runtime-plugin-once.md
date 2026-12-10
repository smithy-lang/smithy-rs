---
applies_to: ["client", "aws-sdk-rust"]
authors: ["marcbrooker"]
references: ["smithy-rs#5143"]
breaking: false
new_feature: false
bug_fix: false
---
Generated operation runtime plugins now build their config layer and runtime components once per process instead of on every request. Neither depends on the request, so each request reuses a shared, immutable copy, which removes a batch of allocations and frees per call.
