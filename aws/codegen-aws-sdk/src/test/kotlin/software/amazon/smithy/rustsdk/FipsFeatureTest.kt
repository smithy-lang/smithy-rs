/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk

import org.junit.jupiter.api.Test
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import kotlin.io.path.readText

/**
 * The generated `aws-lc-fips` feature fans out to three runtime crates, and its checksums arm has
 * to be scoped: `dep/feat` requires `dep` to be a declared dependency, so naming
 * `aws-smithy-checksums/aws-lc-rs-fips` unconditionally would produce an invalid manifest for
 * every service crate that has no checksum operations.
 */
internal class FipsFeatureTest {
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
            """.asSmithyModel(smithyVersion = "2")

        /** A service whose operation carries `@httpChecksum`, so it depends on `aws-smithy-checksums`. */
        private val checksumModel =
            model(
                """
                @httpChecksum(
                    requestChecksumRequired: true,
                    requestAlgorithmMember: "checksumAlgorithm",
                )
                """,
            )

        /** A service with no checksum operations, which never depends on `aws-smithy-checksums`. */
        private val plainModel = model()

        /** Generates [checksumModel] and returns its `Cargo.toml`. */
        private fun checksumCargoToml() = awsSdkIntegrationTest(checksumModel).resolve("Cargo.toml").readText()

        /** Generates [plainModel] and returns its `Cargo.toml`. */
        private fun plainCargoToml() = awsSdkIntegrationTest(plainModel).resolve("Cargo.toml").readText()
    }

    @Test
    fun `aws-lc-fips feature covers tls signing and checksums for a service with checksum operations`() {
        val cargoToml = checksumCargoToml()

        assert(
            cargoToml.contains(
                """aws-lc-fips = ["aws-smithy-runtime/aws-lc-fips", "aws-runtime/aws-lc-fips", "aws-smithy-checksums/aws-lc-rs-fips"]""",
            ),
        ) {
            "Expected an `aws-lc-fips` feature fanning out to all three crypto paths.\n$cargoToml"
        }
    }

    @Test
    fun `aws-lc-fips feature omits checksums for a service without checksum operations`() {
        val cargoToml = plainCargoToml()

        assert(cargoToml.contains("""aws-lc-fips = ["aws-smithy-runtime/aws-lc-fips", "aws-runtime/aws-lc-fips"]""")) {
            "Expected an `aws-lc-fips` feature covering TLS and signing only.\n$cargoToml"
        }
        // The arm is scoped by whether the crate is a dependency at all, so the crate's absence is
        // what makes omitting it correct rather than a missed case.
        assert(!cargoToml.contains("aws-smithy-checksums")) {
            "A service with no checksum operations must not reference aws-smithy-checksums.\n$cargoToml"
        }
    }

    @Test
    fun `a documentation build does not enable aws-lc-fips`() {
        val cargoToml = checksumCargoToml()

        // `cargo doc` compiles the dependencies of every feature it enables, so documenting this feature
        // would build the AWS-LC FIPS module from source and need CMake, Go and Perl. Cargo cannot exclude
        // one feature from `--all-features`, so the manifest names the features a docs build may enable.
        assert(cargoToml.contains("all-features = false")) {
            "A crate carrying `aws-lc-fips` must not ask docs.rs for every feature.\n$cargoToml"
        }
        val docsFeatures = cargoToml.lines().first { it.startsWith("features = [") }
        assert(!docsFeatures.contains("\"aws-lc-fips\"")) {
            "A documentation build must not enable `aws-lc-fips`, but its feature list was: $docsFeatures"
        }
        assert(docsFeatures.contains("\"behavior-version-latest\"")) {
            "The remaining features must still be documented, but the list was: $docsFeatures"
        }
    }

    @Test
    fun `aws-lc-fips is not a default feature`() {
        val cargoToml = plainCargoToml()

        // The validated AWS-LC build is unavailable on some targets the SDK supports and needs
        // CMake and Go at build time, so it can only ever be opt-in.
        val defaultFeatures = cargoToml.lines().first { it.startsWith("default = [") }
        assert(!defaultFeatures.contains("\"aws-lc-fips\"")) {
            "`aws-lc-fips` must not be a default feature, but default was: $defaultFeatures"
        }
    }

    /**
     * There is no `rustcrypto` feature to assert on: `aws-sigv4` and `aws-smithy-checksums` declare
     * those crates without a feature gate, under `cfg(not(aws_sdk_fips_only))`, so a generated crate
     * has nothing to forward. Asserting its absence keeps one from being reintroduced by accident.
     */
    @Test
    fun `a generated crate has no rustcrypto feature`() {
        for ((name, cargoToml) in listOf(
            "with checksum operations" to checksumCargoToml(),
            "without checksum operations" to plainCargoToml(),
        )) {
            assert(!cargoToml.contains("rustcrypto")) {
                "A generated crate ($name) must not carry a `rustcrypto` feature: the backend is " +
                    "selected by `cfg(aws_sdk_fips_only)`, not by a Cargo feature.\n$cargoToml"
            }
        }
    }
}
