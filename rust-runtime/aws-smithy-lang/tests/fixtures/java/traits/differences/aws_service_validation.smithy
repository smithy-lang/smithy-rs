// `@aws.api#service` values that decode, but that the reference implementation's validators
// reject. Decoding the trait doesn't check them.
$version: "2"

namespace ex

use aws.api#service

// `SdkServiceIdValidator`: an SDK ID must not end with "Service".
@service(sdkId: "Foo Service")
service SdkIdEndsWithService {
    version: "2024-01-01"
}

// `CloudWatchNamespaceValidator`: a CloudWatch namespace should start with `AWS/`.
@service(sdkId: "Foo", cloudWatchNamespace: "Foo")
service CloudWatchNamespaceWithoutPrefix {
    version: "2024-01-01"
}

// The trait's pattern allows a final line terminator, but `CloudWatchNamespaceValidator`'s
// doesn't.
@service(sdkId: "Foo", cloudWatchNamespace: "AWS/Foo\n")
service CloudWatchNamespaceWithNewline {
    version: "2024-01-01"
}

// 254 UTF-16 code units, which the trait allows, but `CloudWatchNamespaceValidator` requires
// PascalCase.
@service(sdkId: "Foo", cloudWatchNamespace: "AWS/😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀😀")
service LongCloudWatchNamespace {
    version: "2024-01-01"
}
