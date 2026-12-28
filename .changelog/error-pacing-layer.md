---
applies_to: ["server"]
authors: ["whitbur"]
references: ["smithy-rs#5173"]
breaking: false
new_feature: true
bug_fix: false
---
Add `ErrorPacingLayer` to `aws-smithy-http-server-util`. Once server errors become frequent, it holds each fast `5xx` response until a configured minimum latency has passed, so a failing host doesn't look less busy than its peers to load balancers that route by requests in progress. It does nothing until both of its settings are configured. With the `metrics` feature, it records `error_pacing_delay` and `error_pacing_error_rate` for each server error it counts.
