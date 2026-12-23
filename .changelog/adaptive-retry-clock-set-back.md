---
applies_to:
- aws-sdk-rust
- client
authors:
- carrollco
references:
- smithy-rs#5153
breaking: false
new_feature: false
bug_fix: true
---

Fix adaptive retry stalling after the system clock is set back. The client rate limiter reads time from the `TimeSource`, a wall clock, and took a step back as negative elapsed time: the token bucket went into debt and the next request waited about as long as the clock moved (30 s for a 30 s step), and a step larger than the time since the last throttle dropped the fill rate to its 0.5 per second minimum. The limiter now reads the clock while holding its lock, so concurrent requests cannot hand it readings out of order, and a step back counts as no elapsed time, as it already does in `TokenBucket`'s time-based refill.
