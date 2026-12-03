---
applies_to: ["aws-sdk-rust"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
The `auth_token` modules in `aws-sdk-dsql` and `aws-sdk-rds` now check the config when it is built. `Config::builder().build()` returns an error for a hostname that is not a host name or IP address (DSQL also accepts a `:port` suffix) and for an RDS port above 65535. The RDS generator percent-encodes the username in the token, so usernames that contain characters such as `+`, `%` or a space are signed as given. Both generators now sign the host as it is written in the token. Before, a hostname with uppercase letters, or an IP address or port written another way such as `127.1` or `:05432`, gave a token signed for a different host. Token generation returns an error instead of panicking when the token URL cannot be built.
