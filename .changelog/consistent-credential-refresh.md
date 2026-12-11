---
applies_to: ["aws-sdk-rust"]
authors: ["ysaito1001"]
references: ["smithy-rs#5127"]
breaking: false
new_feature: true
bug_fix: false
---
Supported AWS credential providers now continue using cached credentials after refresh failures and retry refresh with backoff. Requests rejected with `ExpiredToken` or `ExpiredTokenException` now invalidate cached credentials and are retried. Each retry attempt resolves credentials again. This improves resilience to temporary credential source outages. Credential refresh also uses standard refresh windows. During an outage, requests may reach the service and return authentication errors instead of failing client-side during credential refresh. See [the SDK Reference Guide page](https://docs.aws.amazon.com/sdkref/latest/guide/feature-credential-refresh.html) for details and the full list of providers.

The IMDS credentials provider used to provide static stability itself. Starting with `BehaviorVersion::v2026_12_14`, the default static stability cache provides it for every supported credentials provider. The IMDS credentials provider no longer provides it. If you resolve IMDS credentials and explicitly set `IdentityCache::lazy()` on the `ConfigLoader`, nothing extends expired credentials or serves them after a failed refresh. The best fix is to remove the explicit `identity_cache(..)` call, so the default static stability cache is used. If that isn't possible, use a `BehaviorVersion` older than `v2026_12_14` to keep the IMDS credentials provider's own static stability.

Before:
```rust
let config = aws_config::defaults(BehaviorVersion::latest())
    .credentials_provider(ImdsCredentialsProvider::builder().build())
    .identity_cache(IdentityCache::lazy().build())
    .load()
    .await;
```

After:
```rust
let config = aws_config::defaults(BehaviorVersion::v2026_11_17())
    .credentials_provider(ImdsCredentialsProvider::builder().build())
    .identity_cache(IdentityCache::lazy().build())
    .load()
    .await;
```
