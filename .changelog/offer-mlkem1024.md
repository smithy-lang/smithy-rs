---
applies_to: ["client", "aws-sdk-rust"]
authors: ["Mark-Simulacrum"]
references: []
breaking: false
new_feature: true
bug_fix: false
---
The `aws-smithy-http-client` crate now advertises ML-KEM-1024 as a supported TLS key exchange group when using the AWS-LC or AWS-LC FIPS provider for rustls. A server that strongly prefers ML-KEM-1024 can now negotiate it, although this will cost a round trip in the handshake.
