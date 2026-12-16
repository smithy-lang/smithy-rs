---
applies_to: ["client", "server", "aws-sdk-rust"]
authors: ["lauzadis"]
references: ["smithy-rs#841"]
breaking: false
new_feature: false
bug_fix: true
---
JSON `epoch-seconds` timestamps with a fractional part are now decoded exactly. Previously, about half of all millisecond values came back one millisecond low, for example `1398796238.123` as `1398796238.122999906`.
