---
applies_to: ["client", "aws-sdk-rust"]
authors: ["marcbrooker"]
references: ["smithy-rs#5143"]
breaking: false
new_feature: false
bug_fix: false
---
Generated operation runtime plugins now build their config layer and runtime components once per process instead of on every request. Neither depends on the request, so each request reuses a shared, immutable copy, which removes a batch of allocations and frees per call.

If you write your own client codegen decorators: code they emit into the `AdditionalRuntimePluginConfig`, `AdditionalInterceptors` and `RetryClassifiers` operation sections now runs once per process, and every request and client of the operation shares the result. That code must only produce values fixed at codegen time, and interceptors registered there must keep per-request state in the config bag's interceptor state rather than on themselves.
