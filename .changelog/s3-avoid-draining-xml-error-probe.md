---
applies_to: ["client", "aws-sdk-rust"]
authors: ["ChrisX101010"]
references: ["smithy-rs#5134"]
breaking: false
new_feature: false
bug_fix: true
---
Avoid tokenizing successful S3 XML response bodies twice when checking for a top-level error.
