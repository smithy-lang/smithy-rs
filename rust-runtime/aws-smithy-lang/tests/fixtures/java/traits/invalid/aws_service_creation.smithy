// `@aws.api#service` values that the reference implementation cannot decode, which it reports
// while loading the model, and this crate reports while decoding the trait. Each service's
// trait has one problem.
//
// The reference implementation does not validate a model that fails to load, so problems
// that only validation finds are in other fixtures.
$version: "2"

namespace ex

use aws.api#service

@service(arnNamespace: "foo")
service MissingSdkId {
    version: "2024-01-01"
}

@service(sdkId: 1)
service NumberSdkId {
    version: "2024-01-01"
}

@service(sdkId: "Foo", arnNamespace: true)
service BooleanArnNamespace {
    version: "2024-01-01"
}

@service(sdkId: "Foo", docId: null)
service NullDocId {
    version: "2024-01-01"
}

@service(sdkId: "Foo", endpointPrefix: ["foo"])
service ListEndpointPrefix {
    version: "2024-01-01"
}
