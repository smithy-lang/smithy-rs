---
applies_to: ["client", "aws-sdk-rust"]
authors: ["marcbrooker"]
references: ["smithy-rs#5142"]
breaking: false
new_feature: false
bug_fix: false
---
The orchestrator now iterates interceptors by reference instead of cloning each `SharedInterceptor` for every hook, which avoids atomic reference count updates on state shared between concurrent requests. `RuntimeComponents` and `RuntimeComponentsBuilder` gain an `interceptors_ref()` method; `interceptors()` is unchanged.
