---
applies_to: ["client", "aws-sdk-rust"]
authors: ["rcoh"]
references: []
breaking: false
new_feature: false
bug_fix: false
---
When the global telemetry provider is the default no-op provider, the client metrics interceptors no longer do per-request work whose results the no-op provider would discard: timestamps, attribute maps, and request and response body wrapping. The provider-neutral `CaptureHttpAttemptTelemetry` is still installed on every attempt. Installing a real provider with `set_telemetry_provider` turns metrics back on for existing clients, and switching back to the no-op provider turns them off again.
