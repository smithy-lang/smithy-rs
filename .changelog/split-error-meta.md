---
applies_to: ["client", "aws-sdk-rust"]
authors: ["yychen23"]
references: []
breaking: false
new_feature: false
bug_fix: false
---
For a service with more than 250 operations, the `From` impls converting operation errors into the crate's top-level `Error` are now generated into each operation's own module, next to the operation error they convert, instead of all together in `error_meta.rs`. Using `Error` is unchanged and no files are added. For `aws-sdk-ec2` this takes `error_meta.rs` from 1.02 MiB to under 3 KB, back below the 1 MiB limit on generated files. Services at or below 250 operations are unaffected.
