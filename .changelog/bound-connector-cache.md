---
applies_to: ["client", "aws-sdk-rust"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
HTTP clients built with `aws_smithy_http_client::Builder` or `hyper_014::HyperClientBuilder` keep a connector, with its own connection pool, for each combination of connect and read timeouts they are used with. They now keep at most 32 of these connectors, removing one of the least recently used to make room for a new one. Previously they kept every connector until the client was dropped.
