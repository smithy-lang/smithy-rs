---
applies_to: ["client", "server", "aws-sdk-rust"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
Event stream receivers now check each message's length prefix as soon as it arrives, so a message whose length prefix fails its checksum is rejected without waiting for the rest of it. Servers also reject a message that declares more than 128 KiB of headers or 24 MiB of payload, as the event stream specification requires of services. Clients don't apply these limits. After a message fails to decode, the receiver ends the stream: the next `recv()` returns `Ok(None)`. Data frames shorter than 8 KiB are now copied into one buffer instead of being kept one by one.
