---
applies_to: ["client", "aws-sdk-rust"]
authors: ["landonxjames"]
references: ["smithy-rs#5089"]
breaking: false
new_feature: false
bug_fix: true
---

Fixed a hang in the identity cache. A request that stopped being polled while it loaded
credentials, without being dropped, blocked every other request that shared the cache. This
happened, for example, when a request was buffered in `buffer_unordered` and the stream's
consumer awaited another request on the same client.

- **Shared loads:** concurrent cache misses now share one load, and any waiting request can
  drive it to completion. The lazy identity cache does this for credentials and token
  providers, including custom `ProvideCredentials` and `ProvideToken` implementations. The SSO,
  Login, IMDS token, and S3 Express session caches in `aws-config` and the S3 crate do it too.
- **Custom `ResolveIdentity` implementations:** a request no longer waits for another request's
  identity resolution. Requests that miss the cache at the same time can each call the resolver,
  and the first identity to finish is cached.
- **`ExpiringCache`:** `get_or_load_coalesced` shares one owned load between concurrent
  callers. The existing `get_or_load` method retains its original deduplication behavior for
  compatibility with published generated SDKs. The lazy identity cache uses an independent-load,
  first-winner fallback for borrowed identity resolvers so one request never waits for another.
- **Load timeout:** the identity cache's load timeout now starts when the identity resolution
  starts, not when the request found the cache empty.
