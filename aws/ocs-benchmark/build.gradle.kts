/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// Generate the five clients that the harness measures.
// Keep this file independent of `buildSrc` so the benchmark can run on an older commit.

extra["displayName"] = "Smithy :: Rust :: AWS-SDK :: OCS Benchmark"
extra["moduleName"] = "software.amazon.smithy.rust.awssdk.ocsbenchmark"

tasks["jar"].enabled = false

plugins {
    java
    alias(libs.plugins.smithy.gradle.base)
    alias(libs.plugins.smithy.gradle.jar)
}

val pluginName = "rust-client-codegen"
val workingDirUnderBuildDir = "smithyprojections/ocs-benchmark/"

configure<software.amazon.smithy.gradle.SmithyExtension> {
    outputDirectory = layout.buildDirectory.dir(workingDirUnderBuildDir).get().asFile
    // The formatter rewrites the `body` sections of the protocol tests.
    format.set(false)
}

dependencies {
    implementation(project(":aws:codegen-aws-sdk"))
    implementation(project(":aws:ocs-benchmark-codegen"))
    implementation(libs.smithy.protocol.test.traits)
    implementation(libs.smithy.protocol.traits)
    implementation(libs.smithy.aws.traits)
    implementation(libs.smithy.model)
}

data class BenchmarkClient(val service: String, val module: String)

val benchmarkClients =
    listOf(
        BenchmarkClient("com.amazonaws.sdk.benchmark#AwsJsonRpc10DataPlane", "ocs-aws-json-1-0"),
        BenchmarkClient("com.amazonaws.sdk.benchmark#SmithyRpcV2CborDataPlane", "ocs-rpc-v2-cbor"),
        BenchmarkClient("com.amazonaws.sdk.benchmark#AwsQueryDataPlane", "ocs-aws-query"),
        BenchmarkClient("com.amazonaws.sdk.benchmark#AwsRestJsonDataPlane", "ocs-rest-json-1"),
        BenchmarkClient("com.amazonaws.sdk.benchmark#AwsRestXmlDataPlane", "ocs-rest-xml"),
    )

fun jsonString(value: Any): String = "\"" + value.toString().replace("\\", "\\\\").replace("\"", "\\\"") + "\""

fun property(name: String): String? = (project.findProperty(name) ?: rootProject.findProperty(name))?.toString()

/** The `compileBdd` transform requires Smithy 1.68.0. */
fun generatorSupportsEndpointBdd(): Boolean {
    val generator =
        rootProject.projectDir
            .resolve("codegen-client/src/main/kotlin/software/amazon/smithy/rust/codegen/client/smithy/endpoint/generators/EndpointBddGenerator.kt")
    val smithyVersion =
        Regex("""smithy-version\s*=\s*"(\d+)\.(\d+)""")
            .find(rootProject.projectDir.resolve("gradle/libs.versions.toml").readText())
            ?.destructured
            ?.let { (major, minor) -> major.toInt() to minor.toInt() }
    return generator.exists() && smithyVersion != null && (smithyVersion.first > 1 || smithyVersion.second >= 68)
}

/**
 * Use the published AWS SDK crate settings from `aws/sdk/build.gradle.kts`.
 *
 * Exclude `WideTypes` because the February 2026 rpcv2Cbor baseline rejects its BigInteger and BigDecimal members.
 * None of the 71 benchmarks use this operation.
 */
fun smithyBuildJson(): String {
    val sdkDir = rootProject.projectDir.resolve("aws/sdk")
    val runtimePath = rootProject.projectDir.resolve("rust-runtime").invariantSeparatorsPath
    val awsConfigVersion = property("smithy.rs.runtime.crate.stable.version") ?: "1.0.0"
    // Published SDK models use `@endpointBdd`. Compile the rule sets only when the generator
    // supports it. Older baselines retain their rule-tree resolver.
    val compileBdd = if (generatorSupportsEndpointBdd()) ",\n                    { \"name\": \"compileBdd\" }" else ""
    val projections =
        benchmarkClients.joinToString(",\n") { client ->
            """
            ${jsonString(client.module)}: {
                "imports": ["model", "model-extras"],
                "transforms": [
                    { "name": "includeServices", "args": { "services": [${jsonString(client.service)}] } },
                    { "name": "excludeShapesBySelector", "args": { "selector": "operation[id|name = WideTypes]" } }$compileBdd
                ],
                "plugins": {
                    "$pluginName": {
                        "runtimeConfig": { "relativePath": ${jsonString(runtimePath)} },
                        "codegen": {
                            "includeFluentClient": false,
                            "includeEndpointUrlConfig": false,
                            "renameErrors": false,
                            "enableUserConfigurableRuntimePlugins": false,
                            "nullabilityCheckMode": "CLIENT_CAREFUL"
                        },
                        "service": ${jsonString(client.service)},
                        "module": ${jsonString(client.module)},
                        "moduleVersion": "0.0.1",
                        "moduleDescription": "ops/CPU-sec benchmark client",
                        "moduleAuthors": ["AWS Rust SDK Team <aws-sdk-rust@amazon.com>"],
                        "license": "Apache-2.0",
                        "customizationConfig": {
                            "awsSdk": {
                                "awsSdkBuild": true,
                                "suppressReadme": true,
                                "awsConfigVersion": ${jsonString(awsConfigVersion)},
                                "defaultConfigPath": ${jsonString(sdkDir.resolve("aws-models/sdk-default-configuration.json").invariantSeparatorsPath)},
                                "partitionsConfigPath": ${jsonString(sdkDir.resolve("aws-models/sdk-partitions.json").invariantSeparatorsPath)},
                                "timeoutDefaultsConfigPath": ${jsonString(sdkDir.resolve("sdk-timeout-defaults.json").invariantSeparatorsPath)},
                                "integrationTestPath": ${jsonString(sdkDir.resolve("integration-tests").invariantSeparatorsPath)}
                            }
                        }
                    }
                }
            }
            """.trimIndent()
        }
    return "{\n\"version\": \"1.0\",\n\"projections\": {\n$projections\n}\n}\n"
}

val generateSmithyBuild by tasks.registering {
    description = "Generate smithy-build.json"
    val output = project.projectDir.resolve("smithy-build.json")
    val content = smithyBuildJson()
    inputs.property("content", content)
    outputs.file(output)
    doLast { output.writeText(content) }
}

tasks["smithyBuild"].dependsOn(generateSmithyBuild)
tasks["smithyBuild"].inputs.dir(project.projectDir.resolve("model"))
tasks["smithyBuild"].inputs.dir(project.projectDir.resolve("model-extras"))
tasks["assemble"].dependsOn("smithyBuild")

tasks["clean"].doFirst { delete("smithy-build.json") }
