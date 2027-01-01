---
applies_to: ["client"]
authors: ["hippi345"]
references: ["smithy-lang/smithy-rs#4173"]
breaking: false
new_feature: false
bug_fix: true
---
`RecordingClient` no longer hangs on requests that have a body. The channel body it uses reported the end of the stream as soon as the sender was dropped, even when a frame was still buffered, so hyper 1.x skipped the body and the server waited for it forever.
