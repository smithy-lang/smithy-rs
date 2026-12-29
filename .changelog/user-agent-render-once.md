---
applies_to: ["aws-sdk-rust"]
authors: ["rcoh"]
references: []
breaking: false
new_feature: false
bug_fix: false
---
Reduce the per-request CPU cost of the user agent interceptor. The `user-agent` and `x-amz-user-agent` headers carry the same value, which is now rendered once instead of twice, and rendering it allocates less. The header values are unchanged.
