// `@aws.api#service` values that the reference implementation accepts.
$version: "2"

namespace ex

use aws.api#service

// Every omitted property defaults from the service name. The defaults are not checked
// against the trait definition: `foo_bar` doesn't match `ArnNamespace`'s pattern.
@service(sdkId: "Foo Bar")
service Foo_Bar {
    version: "2024-01-01"
}

// No version: the default doc ID ends with `-`.
@service(sdkId: "Unversioned")
service Unversioned {}

// `cloudTrailEventSource` and `endpointPrefix` default from `arnNamespace`.
@service(sdkId: "Arn Only", arnNamespace: "arn-only.v2")
service ArnOnly {
    version: "2024-01-01"
}

@service(
    sdkId: "Everything"
    arnNamespace: "everything"
    cloudFormationName: "Everything1"
    cloudTrailEventSource: "everything.amazonaws.com"
    docId: "everything-doc"
    endpointPrefix: "api.everything"
    cloudWatchNamespace: "AWS/Everything"
)
service Everything {
    version: "2024-01-01"
}

// Unknown properties are only a warning.
@service(sdkId: "Unknown Property", future: 1)
service UnknownProperty {
    version: "2024-01-01"
}
