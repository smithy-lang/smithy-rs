---
applies_to: ["client", "server", "aws-sdk-rust"]
authors: ["aad1tyaaaaa"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
Fix parsing of `epoch-seconds` and `date-time` timestamp list headers that have whitespace around the commas, e.g. `1576540098, 1576540099`. Only `http-date` lists accepted the space, so a timestamp list header written by the schema serializer could not be read back. `date-time` lists with UTC offsets other than `Z` now parse as well.
