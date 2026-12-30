// `@httpApiKeyAuth` values that the reference implementation accepts.
$version: "2"

namespace ex

@httpApiKeyAuth(name: "X-Api-Key", in: "header")
service Header {
    version: "2024-01-01"
}

@httpApiKeyAuth(name: "api_key", in: "query")
service Query {
    version: "2024-01-01"
}

@httpApiKeyAuth(name: "Authorization", in: "header", scheme: "ApiKey")
service Scheme {
    version: "2024-01-01"
}

// Unknown properties are only a warning.
@httpApiKeyAuth(name: "X-Api-Key", in: "header", future: 1)
service UnknownProperty {
    version: "2024-01-01"
}
