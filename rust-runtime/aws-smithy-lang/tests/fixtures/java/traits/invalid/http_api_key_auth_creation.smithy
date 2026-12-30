// `@httpApiKeyAuth` values that the reference implementation cannot decode, which it reports
// while loading the model, and this crate reports while decoding the trait. Each service's
// trait has one problem.
//
// The reference implementation does not validate a model that fails to load, so problems
// that only validation finds are in other fixtures.
$version: "2"

namespace ex

@httpApiKeyAuth(in: "header")
service MissingName {
    version: "2024-01-01"
}

@httpApiKeyAuth(name: "X-Api-Key")
service MissingIn {
    version: "2024-01-01"
}

@httpApiKeyAuth(name: "X-Api-Key", in: "Header")
service UnknownIn {
    version: "2024-01-01"
}

@httpApiKeyAuth(name: 1, in: "header")
service NumberName {
    version: "2024-01-01"
}

@httpApiKeyAuth(name: "X-Api-Key", in: "header", scheme: true)
service BooleanScheme {
    version: "2024-01-01"
}
