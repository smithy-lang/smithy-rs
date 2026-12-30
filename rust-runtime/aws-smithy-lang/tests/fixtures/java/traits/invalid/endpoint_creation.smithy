// `@endpoint` values that the reference implementation cannot decode, which it reports while
// loading the model, and this crate reports while decoding the trait. Each operation's trait
// has one problem.
//
// The reference implementation does not validate a model that fails to load, so problems
// that only validation finds are in other fixtures.
$version: "2"

namespace ex

@endpoint(hostPrefix: "{a}{b}.")
operation AdjacentLabels {}

@endpoint(hostPrefix: "{a}.{b")
operation UnclosedLabel {}

@endpoint(hostPrefix: "{a{b}.")
operation NestedBrace {}

@endpoint(hostPrefix: "a}.")
operation ClosingBrace {}

@endpoint(hostPrefix: "{}.")
operation EmptyLabel {}

@endpoint(hostPrefix: "{a+}.")
operation GreedyLabel {}

@endpoint(hostPrefix: "{1a}.")
operation InvalidLabel {}

@endpoint(hostPrefix: "{a}.{A}.")
operation DuplicateLabels {}

@endpoint({})
operation MissingHostPrefix {}

@endpoint(hostPrefix: 1)
operation HostPrefixNotAString {}
