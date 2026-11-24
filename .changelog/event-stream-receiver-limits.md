---
applies_to: ["client", "server", "aws-sdk-rust"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
Event stream receivers now check a message's prelude as soon as it arrives. A message whose prelude checksum does not match, or that declares more than 128 KiB of headers or 24 MiB of payload, is rejected without waiting for the rest of it. These are the limits the AWS SDKs for Java and Python apply. After a message fails to decode, the receiver ends the stream: the next `recv()` returns `Ok(None)`. Data frames shorter than 8 KiB are now copied into one buffer instead of being kept one by one.
