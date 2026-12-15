---
applies_to: ["client", "server"]
authors: ["landonxjames"]
references: ["smithy-rs#5096"]
breaking: false
new_feature: true
bug_fix: false
---

`aws-smithy-schema`'s `TraitMap` has typed lookups, and can hold traits whose
shape IDs are not `'static`, such as the traits of a model loaded at runtime.

- **Typed lookups:** `TraitMap::get_as` and `get_as_fqn` return the static
  entry with a given ID if it has the requested type. `get_typed` finds a
  wrapper that represents one trait, such as `SensitiveTrait`, by its type
  alone, through the new `IdentifiedTrait` trait. `Schema::get_fallback_trait_as`
  and `get_typed_fallback_trait` do the same for a schema's fallback trait map
- **Runtime entries:** `TraitMap::insert_runtime_document` stores a `Document`
  value under a shape ID the map holds as an `Arc<str>`, so maps can share one
  allocation per distinct trait ID, and `extend_runtime_documents` adds several
  with one allocation. `resolve` and `resolve_fqn` return a `ResolvedTrait` for
  a static or runtime entry, and `document` and `document_fqn` return a value
  stored as a runtime entry or a static `DocumentTrait`. Inserting either kind
  replaces an entry of either kind with the same ID. `get` still returns only
  static entries, while `contains`, `len`, and `is_empty` count both kinds
