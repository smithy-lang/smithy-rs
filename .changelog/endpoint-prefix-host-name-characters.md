---
applies_to: ["client", "aws-sdk-rust"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
`EndpointPrefix::new` in `aws-smithy-runtime-api` now only accepts host-name characters (ASCII letters, digits, `-`, and `.`). A prefix with any other character returns an `InvalidEndpointError`.
