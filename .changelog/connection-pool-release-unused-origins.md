---
applies_to: ["client", "aws-sdk-rust"]
authors: ["vcjana"]
references: ["smithy-rs#5164"]
breaking: false
new_feature: false
bug_fix: true
---
Fix memory growth in the opt-in connection pool when it sends requests to many distinct origins. When the pool adds state for new origins, it now releases the state of earlier origins that no request or connection uses. Origins with a `max_connections_per_host` limit keep their state until the pool is dropped.
