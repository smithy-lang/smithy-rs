---
applies_to: ["client", "aws-sdk-rust"]
authors: ["yychen23"]
references: ["smithy-rs#5067"]
breaking: true
new_feature: false
bug_fix: false
---
Generated crates no longer pull `http` 0.2.x into their dev-dependencies unasked: with default features, or with none, they resolve only the 1.x generation in both normal and dev scope. Reaching the pre-1.x crates now takes one of the opt-in features (`legacy-test-util`, `legacy-https-client`, or `http-02x`), so a `--all-features` build still compiles them. Two things previously put them in the dev tree unconditionally:

- Generated crates with integration tests carried a dev-dependency on `aws-smithy-http-client` with `legacy-test-util`, because `dvr::ReplayingClient::take_requests` returns `http_02x::Request`. It is replaced by **`take_requests_http_1x`**, which returns the requests as recorded, under plain `test-util`.
- `aws-smithy-protocol-test` defaults to its `http-02x` feature. `aws-smithy-http-client`'s `test-util` and every http 1.x generated crate now turn those defaults off and ask for `http-1x` instead.

`take_requests` is deprecated and renamed to **`take_requests_http_02x`**; it still converts to `http` 0.2.x and still lives behind `legacy-test-util`. Migrate to `take_requests_http_1x` to skip the conversion, or to `take_requests_http_02x` to keep the old return type.

**Breaking change:** `aws-smithy-http-client`'s `test-util` now selects the other generation of `aws-smithy-protocol-test`'s header helpers. Passing an `http` 1.x `HeaderMap` to a helper such as `validate_headers` compiles where it previously did not; passing an `http` 0.2.x one no longer compiles, failing with an unsatisfied `GetNormalizedHeader` bound. Enable `legacy-test-util`, which asks `aws-smithy-protocol-test` for its 0.2.x helpers as well, or name the feature yourself:

```toml
aws-smithy-protocol-test = { version = "...", features = ["http-02x"] }
```

The same applies to a hand-written test in a generated crate, which gets `aws-smithy-protocol-test` with `http-1x` instead of the default.
