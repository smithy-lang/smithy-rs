---
applies_to: ["client", "aws-sdk-rust"]
authors: ["yychen23"]
references: []
breaking: false
new_feature: false
bug_fix: false
---
For a service with more than 250 operations, the `From` impls converting operation errors into the crate's top-level `Error` are now generated into each operation's own module, next to the operation error they convert, instead of all together in `error_meta.rs`. Using `Error` is unchanged, and no new files are added. This brings the largest generated file for `aws-sdk-ec2` back under the 1 MiB limit on generated files. Services at or below 250 operations are unaffected.
