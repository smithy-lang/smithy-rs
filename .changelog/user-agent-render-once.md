---
applies_to: ["aws-sdk-rust"]
authors: ["rcoh"]
references: []
breaking: false
new_feature: false
bug_fix: false
---
Reduce the per-request CPU cost of the user agent interceptor. It renders the `user-agent` and `x-amz-user-agent` value once instead of twice, writes it straight into one buffer instead of formatting each part, and no longer clones the user agent or allocates to collect business metrics. The header values are unchanged.
