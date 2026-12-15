---
applies_to: ["client", "aws-sdk-rust"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
`ProxyConfig::with_basic_auth` now sends the user name and password exactly as given, including reserved URL characters such as `@`, `:`, `/`, `?`, `#` and `%`, and non-ASCII characters. Values that were percent-encoded by hand to work around this, such as `%40` for `@`, are now sent literally, so pass them unencoded. In `aws-smithy-http-client`, a connector built without a TLS provider now fails HTTPS requests that its proxy configuration matches, because those requests need a TLS provider.
