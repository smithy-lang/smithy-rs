---
applies_to: ["client", "server"]
authors: ["landonxjames"]
references: ["smithy-rs#5096"]
breaking: false
new_feature: true
bug_fix: false
---

`aws-smithy-schema`'s `TraitMap` reads a trait the same way whether generated code stored
it as a typed entry or a schema builder running from a loaded model stored it as a
document, and generated schemas build each trait map with one allocation.

- **Shared reads:** `TraitMap::string` and `string_fqn` return the value of a static
  `StringTrait` or of a string document of either kind, so a string trait such as
  `@error` reads the same from a generated map and from one built at runtime.
  `contains` and `document` already do this for annotation and structured traits
- **Smaller maps:** `TraitMap` stores its static entries in an exact-size boxed slice
  instead of a `HashMap`, which shrinks it from 64 to 32 bytes and makes a lookup a
  short scan. It implements `FromIterator` and `Extend` for `Box<dyn Trait>`, which
  generated client code uses to build each map with one allocation, and `TraitMap::new`
  is a `const fn`
