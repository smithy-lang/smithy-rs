---
applies_to: ["aws-sdk-rust"]
authors: ["Ygnas"]
references: ["smithy-rs#5135"]
breaking: false
new_feature: true
bug_fix: false
---
`aws-sigv4`'s new `openssl` feature signs SigV4 and SigV4a requests with OpenSSL instead of
the default RustCrypto backend. `aws-sigv4` doesn't enable `openssl/vendored`, but another
dependency can. Set `OPENSSL_NO_VENDOR=1` at build time to use the system installation.
Whether signing uses a FIPS-validated module depends on the OpenSSL installation and its
runtime configuration. An `aws-lc-rs` feature still takes precedence when both are enabled.

With `aws_sdk_fips_only` set, `aws-sigv4` builds without `p256` and `ecdsa` as runtime
dependencies, even when `sigv4a` is enabled.

The feature is on `aws-sigv4` itself. Unlike `aws-lc-rs-fips`, which generated SDK crates and
`aws-config` reach through `aws-runtime`'s `aws-lc-fips`, nothing forwards this one yet, so
selecting it means depending on `aws-sigv4` directly.
