---
applies_to: ["aws-sdk-rust"]
authors: ["rcoh"]
references: []
breaking: false
new_feature: false
bug_fix: false
---
The user agent interceptor now reads `AWS_EXECUTION_ENV` once per process instead of on every request. Reading an environment variable takes a process-wide lock and allocates, which was a noticeable part of the interceptor's cost. Changes to `AWS_EXECUTION_ENV` after the first request are no longer reflected in the user agent.
