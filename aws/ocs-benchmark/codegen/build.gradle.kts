/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

plugins {
    id("smithy-rs.kotlin-conventions")
}

description = "Codegen decorator that emits the ops/CPU-sec benchmark cases into the benchmark clients"
extra["displayName"] = "Smithy :: Rust :: AWS-SDK :: OCS Benchmark Codegen"
extra["moduleName"] = "software.amazon.smithy.rustsdk.ocsbenchmark"

dependencies {
    implementation(project(":codegen-core"))
    implementation(project(":codegen-client"))
    implementation(libs.smithy.model)
    implementation(libs.smithy.aws.traits)
    implementation(libs.smithy.protocol.traits)
    implementation(libs.smithy.protocol.test.traits)
}
