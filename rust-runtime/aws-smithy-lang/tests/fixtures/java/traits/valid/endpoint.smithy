// `@endpoint` values that the reference implementation accepts.
$version: "2"

namespace ex

service Service {
    version: "2024-01-01"
    operations: [Literal, OneLabel, TwoLabels, UnknownProperty]
}

@endpoint(hostPrefix: "data.")
operation Literal {}

@endpoint(hostPrefix: "{Bucket}.")
operation OneLabel {
    input := {
        @required
        @hostLabel
        Bucket: String
    }
}

@endpoint(hostPrefix: "{Bucket}-data.{_key1}.")
operation TwoLabels {
    input := {
        @required
        @hostLabel
        Bucket: String

        @required
        @hostLabel
        _key1: String
    }
}

// Unknown properties are only a warning.
@endpoint(hostPrefix: "data.", future: 1)
operation UnknownProperty {}
