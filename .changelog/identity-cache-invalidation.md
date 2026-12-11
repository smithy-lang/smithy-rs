---
applies_to: ["client"]
authors: ["ysaito1001"]
references: ["smithy-rs#5127"]
breaking: false
new_feature: true
bug_fix: false
---
Add `ResolveCachedIdentity::invalidate`. A service can reject a cached identity, and an identity cache can then use this method to mark that identity for refresh. The method receives the rejected identity, the runtime components and the config bag. Its default implementation does nothing, so existing identity caches keep working unchanged.
