---
applies_to: ["client", "aws-sdk-rust"]
authors: ["axm0"]
references: ["aws-sdk-rust#1392"]
breaking: false
new_feature: false
bug_fix: true
---
Fix `SendApiAsset` in AWS Data Exchange, and other operations with an `@httpPrefixHeaders` output that use schema-based serialization, failing a successful response when a header is repeated. The repeated values are now joined with `, ` into one map entry.
