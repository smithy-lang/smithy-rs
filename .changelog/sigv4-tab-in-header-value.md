---
applies_to: ["aws-sdk-rust"]
authors: ["aajtodd"]
references: ["aws-sdk-rust#1487"]
breaking: false
new_feature: false
bug_fix: true
---
SigV4 and SigV4a now treat a horizontal tab in a signed header value like a space when building the canonical request, so a value such as a `Content-Type` of `text/plain;\tcharset=utf-8` no longer fails with `SignatureDoesNotMatch`.
