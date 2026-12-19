---
applies_to: ["client", "aws-sdk-rust"]
authors: ["rcoh"]
references: []
breaking: false
new_feature: true
bug_fix: false
---
Add `aws_smithy_observability::global::is_current_telemetry_provider(&Weak<TelemetryProvider>)`, which checks whether a provider is still the global one without taking a lock or touching its reference count. Callers can cache values derived from the provider, hold a `Weak` to it, and rebuild when it is replaced.
