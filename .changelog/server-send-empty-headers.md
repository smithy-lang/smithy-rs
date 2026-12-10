---
applies_to: ["server", "client"]
authors: ["lauzadis"]
references: []
breaking: true
new_feature: false
bug_fix: true
---
Servers now send an empty response header for an `@httpHeader` member set to an empty value (`""` or an empty list), instead of omitting the header, so clients read the member back as empty rather than as unset. Empty strings in a header list are now sent as `""` instead of being dropped.
