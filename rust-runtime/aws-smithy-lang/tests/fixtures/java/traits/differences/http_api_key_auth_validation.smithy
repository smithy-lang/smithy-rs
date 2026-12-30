// `@httpApiKeyAuth` values that decode, but that the reference implementation's validators
// reject. Decoding the trait doesn't check them.
$version: "2"

namespace ex

// A scheme is only allowed when the key is sent in a header.
@httpApiKeyAuth(name: "api_key", in: "query", scheme: "ApiKey")
service SchemeInQuery {
    version: "2024-01-01"
}
