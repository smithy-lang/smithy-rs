---
applies_to: ["server"]
authors: ["adwsingh"]
references: []
breaking: true
new_feature: false
bug_fix: true
---
`MetricsLayer` accepts requests with any body type, so it can run below middleware that re-bodies
requests. `init_metrics` closures receive the request head (`http::request::Parts`) instead of the
request and can no longer read or replace the body. `types::HttpRequest` is removed: name
`http::Request<B>` for a request and `types::HttpRequestParts` for the head.
