---
applies_to: ["client", "aws-sdk-rust"]
authors: ["rcoh"]
references: []
breaking: false
new_feature: false
bug_fix: false
---
`Headers::append` and `Headers::try_append` no longer convert an `http::HeaderName` key to a `String` and parse it back, the same as `insert` and `try_insert`. This saves about 80 ns per call for keys such as `http::header::USER_AGENT`, which the AWS SDK user agent interceptor appends on every request.
