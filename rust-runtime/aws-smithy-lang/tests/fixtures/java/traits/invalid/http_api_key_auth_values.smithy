// `@httpApiKeyAuth` values that the reference implementation decodes, but rejects when it
// validates the value against the trait's definition.
$version: "2"

namespace ex

@httpApiKeyAuth(name: "", in: "header")
service EmptyName {
    version: "2024-01-01"
}

@httpApiKeyAuth(name: "Authorization", in: "header", scheme: "")
service EmptyScheme {
    version: "2024-01-01"
}
