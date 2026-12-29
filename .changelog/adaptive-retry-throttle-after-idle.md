---
applies_to: ["client", "aws-sdk-rust"]
authors: ["SongHayoung"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
Fix adaptive retry dropping the send rate to 0.5 requests a second when the first throttling error of a burst arrives after an idle period. The rate limiter now counts the responses already seen in the current half-second bucket, which its measured send rate only takes in when the next bucket starts.
