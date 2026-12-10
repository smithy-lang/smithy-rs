---
applies_to: ["aws-sdk-rust"]
authors: ["landonxjames"]
references: []
breaking: false
new_feature: true
bug_fix: false
---

The following AWS SDK clients now use schema-based serialization and
deserialization instead of the legacy per-shape `protocol_serde` code.

`awsQuery`:

- `aws-sdk-autoscaling`
- `aws-sdk-cloudformation`
- `aws-sdk-elasticbeanstalk`
- `aws-sdk-rds`
- `aws-sdk-redshift`
- `aws-sdk-ses`

`restXml`:

- `aws-sdk-route53`
- `aws-sdk-s3control`

No change in behavior or public API is expected.
