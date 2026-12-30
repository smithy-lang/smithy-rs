---
applies_to: ["client"]
authors: ["haydenbaker", "nated0g"]
references: ["smithy-rs#4338"]
breaking: false
new_feature: false
bug_fix: true
---
Fix a duplicate `set_meta` definition on the builder of an error shape that has a `meta` member. That member's field is already named `meta_value`, and its builder accessors now match (`set_meta_value`, `get_meta_value`). Accessors on other shapes and for other members are unchanged.
