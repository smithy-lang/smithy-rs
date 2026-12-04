---
applies_to: ["aws-sdk-rust"]
authors: ["aajtodd"]
references: ["aws-sdk-rust#1482"]
breaking: false
new_feature: false
bug_fix: true
---
`EnvConfigValue` in `aws-runtime` now treats an environment variable or shared config file value that is empty or only whitespace as unset, and checks the next source in precedence order instead. This applies to every setting `aws-config` and generated clients load through it: endpoint URLs, retry settings, the bearer token from `AWS_BEARER_TOKEN_<SERVICE>`, `s3_disable_express_session_auth`, and the FIPS, dual-stack, account ID endpoint mode, checksum, request compression, auth scheme preference, SigV4a signing region set, clock skew, app ID and `ignore_configured_endpoint_urls` settings. Before, an empty `AWS_ENDPOINT_URL`, `AWS_ENDPOINT_URL_<SERVICE>`, profile `endpoint_url` or `services` section `endpoint_url` panicked with `URL was unset` during endpoint resolution, including inside credential providers that call STS, and an empty `AWS_MAX_ATTEMPTS` or `AWS_RETRY_MODE` panicked while loading config. An empty `AWS_BEARER_TOKEN_<SERVICE>` used to switch the client to bearer auth with an empty token; it is now ignored like an unset variable, so the client uses `AWS_BEARER_TOKEN` if that is set and otherwise its other credentials. Settings that rejected an empty value with a warning now ignore it without a warning. Errors and logs for a service-specific environment variable now name the variable instead of repeating its value. Settings that `aws-config` reads directly, such as `AWS_REGION` and the IMDS and container credential settings, are unchanged.
