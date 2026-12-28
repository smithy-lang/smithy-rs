---
applies_to: ["aws-sdk-rust", "client"]
authors: ["yychen23"]
references: ["smithy-rs#4874"]
breaking: false
new_feature: false
bug_fix: true
---
Documenting a generated client crate no longer requires CMake, Go and Perl. A generated crate asked docs.rs for `all-features`, which since the `aws-lc-fips` feature was added enabled the FIPS 140-3 validated AWS-LC module and built it from source; `cargo doc` compiles the dependencies of every feature it enables, and Cargo cannot exclude one feature from `--all-features`. The generated manifest now names the features a documentation build may enable, leaving the FIPS arm out. Enabling `aws-lc-fips` yourself is unchanged, and so is every other build.
