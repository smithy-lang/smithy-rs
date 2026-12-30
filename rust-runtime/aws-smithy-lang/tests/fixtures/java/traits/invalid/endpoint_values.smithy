// `@endpoint` values that the reference implementation decodes, but rejects when it validates
// the value against the trait's definition.
$version: "2"

namespace ex

@endpoint(hostPrefix: "")
operation EmptyHostPrefix {}
