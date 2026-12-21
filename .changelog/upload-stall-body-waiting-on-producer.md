---
applies_to: ["client", "aws-sdk-rust"]
authors: ["aajtodd"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
Upload stalled stream protection no longer fails a request whose body is not yet ready to produce more data. Such a request could fail with "minimum throughput was specified at 1 B/s, but throughput of 0 B/s was observed" once the body waited longer than the grace period. With this change, stalled stream protection no longer ends an upload because its request body never produces more data. And if a request body waits to produce more data, stalled stream protection detects a server that stops reading only once the HTTP client stops taking data from the body, which can take several MiB. Use an operation timeout to bound such uploads, or an operation attempt timeout to bound each attempt.
