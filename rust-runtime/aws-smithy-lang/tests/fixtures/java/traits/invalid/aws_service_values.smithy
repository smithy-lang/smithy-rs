// `@aws.api#service` values that the reference implementation decodes, but rejects when it
// validates the value against the trait's definition.
$version: "2"

namespace ex

use aws.api#service

@service(sdkId: "Foo", arnNamespace: "")
service EmptyArnNamespace {
    version: "2024-01-01"
}

@service(sdkId: "Foo", arnNamespace: "Foo")
service UppercaseArnNamespace {
    version: "2024-01-01"
}

@service(sdkId: "Foo", arnNamespace: "foo_bar")
service UnderscoreArnNamespace {
    version: "2024-01-01"
}

@service(sdkId: "Foo", arnNamespace: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
service LongArnNamespace {
    version: "2024-01-01"
}

@service(sdkId: "Foo", cloudFormationName: "F")
service ShortCloudFormationName {
    version: "2024-01-01"
}

@service(sdkId: "Foo", cloudFormationName: "foo")
service LowercaseCloudFormationName {
    version: "2024-01-01"
}

@service(sdkId: "Foo", cloudFormationName: "Foo-Bar")
service HyphenCloudFormationName {
    version: "2024-01-01"
}

@service(sdkId: "Foo", cloudWatchNamespace: "")
service EmptyCloudWatchNamespace {
    version: "2024-01-01"
}

@service(sdkId: "Foo", cloudWatchNamespace: ":AWS/Foo")
service ColonCloudWatchNamespace {
    version: "2024-01-01"
}

@service(sdkId: "Foo", cloudWatchNamespace: "AWS/\nFoo")
service MultilineCloudWatchNamespace {
    version: "2024-01-01"
}

// 256 UTF-16 code units in 128 characters.
@service(sdkId: "Foo", cloudWatchNamespace: "😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀")
service LongCloudWatchNamespace {
    version: "2024-01-01"
}
