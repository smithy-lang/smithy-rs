---
applies_to: ["client", "aws-sdk-rust"]
authors: ["aajtodd"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
Upload stalled stream protection no longer fails a request whose body is not yet ready to produce more data. Such a request could fail with "minimum throughput was specified at 1 B/s, but throughput of 0 B/s was observed" once the body waited longer than the grace period. A request body that never produces more data is no longer ended by stalled stream protection; use an operation timeout to bound it.
