// `@endpoint` values that decode, but that the reference implementation's validators reject
// because of the operation they are applied to. Decoding the trait doesn't check them.
$version: "2"

namespace ex

service Service {
    version: "2024-01-01"
    operations: [UnboundLabel, InvalidHostName]
}

@endpoint(hostPrefix: "{Bucket}.")
operation UnboundLabel {}

@endpoint(hostPrefix: "data_.")
operation InvalidHostName {}
