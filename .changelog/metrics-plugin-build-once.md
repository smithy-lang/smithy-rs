---
applies_to: ["client", "aws-sdk-rust"]
authors: ["rcoh"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
`MetricsRuntimePlugin` no longer rebuilds its interceptors and re-creates its five histograms on every request. The interceptors are built once with the plugin, and the instruments are created once per global telemetry provider and reused until the provider is replaced.
