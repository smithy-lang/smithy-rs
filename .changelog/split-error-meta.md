---
applies_to: ["client", "aws-sdk-rust"]
authors: ["yychen23"]
references: ["smithy-rs#5075"]
breaking: false
new_feature: false
bug_fix: false
---
For a service with more than 250 operations, the `From` impls converting operation errors into the crate's top-level `Error` now live in one private `error_meta` submodule per operation instead of a single `error_meta.rs`. Using `Error` is unchanged; the largest generated file for `aws-sdk-ec2` drops from 1.02 MiB to 0.03 MiB, back under the 1 MiB limit on generated files. Services at or below 250 operations are unaffected.
