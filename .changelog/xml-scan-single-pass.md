---
applies_to: ["client", "aws-sdk-rust"]
authors: ["marcbrooker"]
references: []
breaking: false
new_feature: false
bug_fix: false
---
The XML fast-path scanner now reads character data in a single pass and classifies bytes with a lookup table, which makes decoding XML responses such as `ListObjectsV2` faster.
