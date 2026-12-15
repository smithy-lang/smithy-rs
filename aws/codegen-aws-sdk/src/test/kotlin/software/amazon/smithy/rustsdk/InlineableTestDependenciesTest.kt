/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk

import org.junit.jupiter.api.Test
import software.amazon.smithy.model.Model
import software.amazon.smithy.rust.codegen.client.smithy.customize.ClientCodegenDecorator
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import software.amazon.smithy.rustsdk.customize.dsql.DsqlDecorator
import software.amazon.smithy.rustsdk.customize.rds.RdsDecorator
import kotlin.io.path.exists
import kotlin.io.path.readText

/**
 * These inlineables have `#[cfg(test)]` modules using `#[tokio::test]`, so they need to declare tokio
 * as a dev-dependency. Otherwise tokio only shows up by luck: from protocol test codegen, or from
 * `IntegrationTestDependencies` when the service has a dir in `aws/sdk/integration-tests/`.
 *
 * The models below have neither, so without the dev-dependency `cargo test` fails to build while
 * `cargo build` succeeds.
 *
 * `endpoint_discovery` has the same gap, but generating it needs a `DescribeEndpoints` operation, so
 * it's verified against the real `aws-sdk-timestreamwrite` crate instead.
 */
internal class InlineableTestDependenciesTest {
    companion object {
        private fun model(operations: String = "") =
            """
            namespace test

            use aws.api#service
            use aws.auth#sigv4
            use aws.protocols#httpChecksum
            use aws.protocols#restJson1
            use smithy.rules#endpointRuleSet

            @service(sdkId: "dontcare")
            @restJson1
            @sigv4(name: "dontcare")
            @auth([sigv4])
            @endpointRuleSet({
                "version": "1.0",
                "rules": [{ "type": "endpoint", "conditions": [], "endpoint": { "url": "https://example.com" } }],
                "parameters": {
                    "Region": { "required": false, "type": "String", "builtIn": "AWS::Region" },
                }
            })
            service TestService {
                version: "2023-01-01",
                operations: [SomeOperation]
            }

            @http(uri: "/SomeOperation", method: "POST")
            @optionalAuth
            $operations
            operation SomeOperation {
                input: SomeInput,
                output: SomeOutput
            }

            @input
            structure SomeInput {
                @httpHeader("x-amz-request-algorithm")
                checksumAlgorithm: ChecksumAlgorithm

                @httpHeader("x-amz-response-validation-mode")
                validationMode: ValidationMode

                @httpHeader("x-amz-checksum-crc32")
                ChecksumCRC32: String

                @httpPayload
                @required
                body: Blob
            }

            @output
            structure SomeOutput {}

            enum ChecksumAlgorithm {
                CRC32
            }

            enum ValidationMode {
                ENABLED
            }
            """.asSmithyModel(smithyVersion = "2")

        /** A model whose only operation opts into both request and response checksums. */
        private val checksumModel =
            model(
                """
                @httpChecksum(
                    requestChecksumRequired: true,
                    requestAlgorithmMember: "checksumAlgorithm",
                    requestValidationModeMember: "validationMode",
                    responseAlgorithms: ["CRC32"]
                )
                """,
            )

        private val plainModel = model()
    }

    private fun assertCargoTestBuilds(
        model: Model,
        decorators: List<ClientCodegenDecorator> = listOf(),
    ) {
        awsSdkIntegrationTest(model, additionalDecorators = decorators)
    }

    @Test
    fun httpRequestAndResponseChecksumInlineables() {
        assertCargoTestBuilds(checksumModel)
    }

    /**
     * The checksum interceptors read `PresigningMarker` from the config bag. It used to live in the
     * `presigning` module, whose deprecated `*_http_02x_request` methods are `#[cfg]`-gated on the
     * `http-02x` feature that `AwsPresigningDecorator` declares only for presignable services. A
     * service with checksum operations and no presignable ones therefore got the cfg without the
     * feature, which `-D warnings` rejects as `unexpected_cfgs`.
     *
     * The marker now has its own module, so the checksum path no longer reaches `presigning`.
     */
    @Test
    fun `a checksum service without presignable operations stays off the presigning module`() {
        val crate = awsSdkIntegrationTest(checksumModel)
        val cargoToml = crate.resolve("Cargo.toml").readText()

        assert(crate.resolve("src/presigning_marker.rs").exists()) {
            "The checksum interceptors need `PresigningMarker`, so its module must be generated."
        }
        assert(!crate.resolve("src/presigning.rs").exists()) {
            "No presignable operation, so `presigning.rs` and its http 0.2.x gates must not be generated."
        }
        // Declaring the feature is not an alternative fix: it names `dep:http`, which only
        // `presigning.rs` brings in, so a manifest declaring it here would be invalid.
        assert(!cargoToml.contains("http-02x")) {
            "A service with no presignable operation must not declare `http-02x`.\n$cargoToml"
        }
    }

    @Test
    fun dsqlAuthTokenInlineable() {
        assertCargoTestBuilds(plainModel, decorators = listOf(DsqlDecorator()))
    }

    @Test
    fun rdsAuthTokenInlineable() {
        assertCargoTestBuilds(plainModel, decorators = listOf(RdsDecorator()))
    }
}
