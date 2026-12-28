---
applies_to: ["aws-sdk-rust"]
authors: ["axm0"]
references: ["aws-sdk-rust#1288"]
breaking: false
new_feature: false
bug_fix: true
---
Fix a regression where assuming a role against an S3-compatible STS endpoint, such as MinIO, failed with "ARN must have 6 components delimited by `:`". Credentials are now returned without an account ID when the ARN is too short to contain one.
