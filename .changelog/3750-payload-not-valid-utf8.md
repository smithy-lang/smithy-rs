---
applies_to: ["server"]
authors: ["ArihantDeva"]
references: ["smithy-lang/smithy-rs#3750"]
breaking: false
new_feature: false
bug_fix: true
---
Fixed incorrect request rejection when a `String` member bound with `@httpPayload` received a body that is not valid UTF-8. Such requests were previously reported as `PercentEncodedUriNotValidUtf8`, incorrectly implying a percent-decoding failure in the URI. They are now reported with the new `PayloadNotValidUtf8` variant of the RestJson1 and RestXml `RequestRejection` types.
