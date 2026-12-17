---
applies_to: ["server"]
authors: ["lauzadis"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
The `ValidationException` message for a `uniqueItems` violation no longer lists the indices of the duplicate items, matching the Smithy protocol tests.
