/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk

import software.amazon.smithy.rust.codegen.core.rustlang.CargoDependency
import software.amazon.smithy.rust.codegen.core.rustlang.InlineDependency
import software.amazon.smithy.rust.codegen.core.rustlang.Visibility
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeConfig
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeCrateLocation
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import java.io.File
import java.nio.file.Path

fun RuntimeConfig.awsRoot(): RuntimeCrateLocation {
    val updatedPath =
        runtimeCrateLocation.path?.let { cratePath ->
            val asPath = Path.of(cratePath)
            val path =
                if (asPath.isAbsolute) {
                    asPath.parent.resolve("aws/rust-runtime").toAbsolutePath().toString()
                } else {
                    cratePath
                }
            check(File(path).exists()) { "$path must exist to generate a working SDK" }
            path
        }
    return runtimeCrateLocation.copy(
        path = updatedPath, versions = runtimeCrateLocation.versions,
    )
}

object AwsRuntimeType {
    fun presigning(): RuntimeType =
        RuntimeType.forInlineDependency(
            InlineAwsDependency.forRustFile(
                "presigning", visibility = Visibility.PUBLIC,
                // The deprecated pub *_http_02x_request methods are gated behind the `http-02x`
                // feature, so http 0.2.x is an optional dependency that the feature turns on.
                CargoDependency.Http0x.copy(optional = true),
                CargoDependency.Http1x,
                CargoDependency.HttpBody1x,
            ),
        )

    /**
     * The `PresigningMarker` the checksum interceptors look for in the config bag.
     *
     * Deliberately separate from [presigning]: that file's deprecated `*_http_02x_request` methods
     * are `#[cfg]`-gated on the `http-02x` feature, which `AwsPresigningDecorator` declares only
     * for services with presignable operations. Resolving the marker through this file keeps a
     * service that merely has checksum operations off that feature, and off the optional `http`
     * 0.2.x dependency it turns on.
     */
    internal val presigningMarkerDependency =
        InlineAwsDependency.forRustFile("presigning_marker", visibility = Visibility.PUBCRATE)

    fun presigningMarker(): RuntimeType = RuntimeType.forInlineDependency(presigningMarkerDependency)

    fun presigningInterceptor(runtimeConfig: RuntimeConfig): RuntimeType =
        RuntimeType.forInlineDependency(
            InlineAwsDependency.forRustFile(
                "presigning_interceptors",
                visibility = Visibility.PUBCRATE,
                AwsCargoDependency.awsSigv4(runtimeConfig),
                CargoDependency.smithyRuntimeApiClient(runtimeConfig),
                InlineDependency.serializationSettings(runtimeConfig),
                presigningMarkerDependency,
            ),
        )

    fun awsCredentialTypes(runtimeConfig: RuntimeConfig) = AwsCargoDependency.awsCredentialTypes(runtimeConfig).toType()

    fun awsCredentialTypesTestUtil(runtimeConfig: RuntimeConfig) =
        AwsCargoDependency.awsCredentialTypes(runtimeConfig).toDevDependency().withFeature("test-util").toType()

    fun awsSigv4(runtimeConfig: RuntimeConfig) = AwsCargoDependency.awsSigv4(runtimeConfig).toType()

    fun awsTypes(runtimeConfig: RuntimeConfig) = AwsCargoDependency.awsTypes(runtimeConfig).toType()

    fun awsRuntime(runtimeConfig: RuntimeConfig) = AwsCargoDependency.awsRuntime(runtimeConfig).toType()

    fun awsRuntimeTestUtil(runtimeConfig: RuntimeConfig) =
        AwsCargoDependency.awsRuntime(runtimeConfig).toDevDependency().withFeature("test-util").toType()

    fun awsRuntimeApi(runtimeConfig: RuntimeConfig) = AwsCargoDependency.awsRuntimeApi(runtimeConfig).toType()
}
