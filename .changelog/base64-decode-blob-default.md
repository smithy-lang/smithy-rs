---
applies_to: ["client", "server"]
authors: ["lauzadis"]
references: ["smithy-rs#5071"]
breaking: false
new_feature: false
bug_fix: true
---
The `@default` value of a blob member is now base64-decoded, as the [Smithy spec](https://smithy.io/2.0/spec/type-refinement-traits.html#default-value-constraints) requires. Previously, the bytes of the base64-encoded string itself were used as the default, so `@default("YWJj")` produced the bytes `YWJj` instead of `abc`.
