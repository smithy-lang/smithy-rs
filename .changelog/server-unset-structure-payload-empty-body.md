---
applies_to: ["server"]
authors: ["lauzadis"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
An unset `@httpPayload` member that targets a structure is now sent as an empty response body instead of an empty structure (e.g. `{}`), so clients read the member back as unset.
