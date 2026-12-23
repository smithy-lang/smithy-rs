---
applies_to: ["aws-sdk-rust", "client"]
authors: ["yychen23"]
references: ["smithy-rs#4874"]
breaking: false
new_feature: false
bug_fix: false
---
`aws-config`, `aws-runtime`, `aws-sigv4`, `aws-smithy-checksums` and `aws-smithy-runtime` now name the features their documentation build enables, leaving out the arm that selects the FIPS 140-3 validated build of AWS-LC, as `aws-smithy-http-client` has done since #4040. Documenting those crates no longer needs CMake, Go and Perl on hosts that lack them, and the documented API is unchanged: it is identical with and without that feature.
