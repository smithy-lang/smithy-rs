---
applies_to: ["client", "aws-sdk-rust"]
authors: ["axm0"]
references: ["aws-sdk-rust#1387"]
breaking: false
new_feature: false
bug_fix: true
---
Path-style S3 requests now go to the right URL when the endpoint URL has a path without a trailing slash. With `https://example.com/storage/v1/s3` as the endpoint URL, requests for `my-bucket` went to `/storage/v1/s3my-bucket` instead of `/storage/v1/s3/my-bucket`.
