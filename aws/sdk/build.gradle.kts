/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

import aws.sdk.AwsServices
import aws.sdk.Membership
import aws.sdk.discoverServices
import aws.sdk.docsLandingPage
import aws.sdk.parseMembership

extra["displayName"] = "Smithy :: Rust :: AWS-SDK"
extra["moduleName"] = "software.amazon.smithy.rust.awssdk"

plugins {
    java
    alias(libs.plugins.smithy.gradle.base)
    alias(libs.plugins.smithy.gradle.jar)
}

tasks.jar.configure {
    enabled = false
}

configure<software.amazon.smithy.gradle.SmithyExtension> {
    smithyBuildConfigs = files(layout.buildDirectory.file("smithy-build.json"))
    allowUnknownTraits = true
}

val properties = PropertyRetriever(rootProject, project)

val crateHasherToolPath = rootProject.projectDir.resolve("tools/ci-build/crate-hasher")
val publisherToolPath = rootProject.projectDir.resolve("tools/ci-build/publisher")
val sdkVersionerToolPath = rootProject.projectDir.resolve("tools/ci-build/sdk-versioner")
val awsConfigPath = rootProject.projectDir.resolve("aws/rust-runtime/aws-config")
val rustRuntimePath = rootProject.projectDir.resolve("rust-runtime")
val awsRustRuntimePath = rootProject.projectDir.resolve("aws/rust-runtime")
val awsSdkPath = rootProject.projectDir.resolve("aws/sdk")
val outputDir = layout.buildDirectory.dir("aws-sdk").get()
val sdkOutputDir = outputDir.dir("sdk")
val checkedInSdkLockfile = rootProject.projectDir.resolve("aws/sdk/Cargo.lock")
val generatedSdkLockfile = outputDir.file("Cargo.lock")


dependencies {
    implementation(project(":aws:codegen-aws-sdk"))
    implementation(libs.smithy.protocol.test.traits)
    implementation(libs.smithy.aws.traits)
    implementation(libs.smithy.aws.iam.traits)
    implementation(libs.smithy.aws.cloudformation.traits)
}

// Class and functions for service and protocol membership for SDK generation

val awsServices: AwsServices by lazy {
    discoverServices(properties.get("aws.sdk.models.path"), loadServiceMembership())
}
val crateVersioner by lazy { aws.sdk.CrateVersioner.defaultFor(rootProject, properties) }

fun getRustMSRV(): String = properties.get("rust.msrv") ?: throw Exception("Rust MSRV missing")
fun getPreviousReleaseVersionManifestPath(): String? = properties.get("aws.sdk.previous.release.versions.manifest")
fun getNullabilityCheckMode(): String = properties.get("nullability.check.mode") ?: "CLIENT_CAREFUL"

fun loadServiceMembership(): Membership {
    val membershipOverride = properties.get("aws.services")?.let { parseMembership(it) }
    println(membershipOverride)
    val fullSdk =
        parseMembership(properties.get("aws.services") ?: throw Exception("aws.services list missing"))
    return membershipOverride ?: fullSdk
}

fun generateSmithyBuild(services: AwsServices, pluginName: String = "rust-client-codegen"): String {
    val awsConfigVersion = properties.get(CrateSet.STABLE_VERSION_PROP_NAME)
        ?: throw IllegalStateException("missing ${CrateSet.STABLE_VERSION_PROP_NAME} for aws-config version")
    val debugMode = properties.get("debugMode").toBoolean()
    val serviceProjections = services.services.map { service ->
        val files = service.modelFiles().map { extraFile ->
            software.amazon.smithy.utils.StringUtils.escapeJavaString(
                extraFile.absolutePath,
                "",
            )
        }
        val moduleName = "aws-sdk-${service.module}"
        val defaultConfigPath =
            services.defaultConfigPath.let { software.amazon.smithy.utils.StringUtils.escapeJavaString(it, "") }
        val partitionsConfigPath =
            services.partitionsConfigPath.let { software.amazon.smithy.utils.StringUtils.escapeJavaString(it, "") }
        val timeoutDefaultsConfigPath =
            services.timeoutDefaultsConfigPath.let { software.amazon.smithy.utils.StringUtils.escapeJavaString(it, "") }
        val integrationTestPath = project.projectDir.resolve("integration-tests")
            .let { software.amazon.smithy.utils.StringUtils.escapeJavaString(it, "") }
        """
            "${service.module}": {
                "imports": [${files.joinToString()}],

                "plugins": {
                    "$pluginName": {
                        "runtimeConfig": {
                            "relativePath": "../"
                        },
                        "codegen": {
                            "includeFluentClient": false,
                            "includeEndpointUrlConfig": false,
                            "renameErrors": false,
                            "debugMode": $debugMode,
                            "enableUserConfigurableRuntimePlugins": false,
                            "nullabilityCheckMode": "${getNullabilityCheckMode()}"
                        },
                        "service": "${service.service}",
                        "module": "$moduleName",
                        "moduleVersion": "${crateVersioner.decideCrateVersion(moduleName, service)}",
                        "moduleAuthors": ["AWS Rust SDK Team <aws-sdk-rust@amazon.com>", "Russell Cohen <rcoh@amazon.com>"],
                        "moduleDescription": "${service.moduleDescription}",
                        "moduleRepository": "https://github.com/awslabs/aws-sdk-rust",
                        "license": "Apache-2.0",
                        "minimumSupportedRustVersion": "${getRustMSRV()}",
                        "customizationConfig": {
                            "awsSdk": {
                                "awsSdkBuild": true,
                                "awsConfigVersion": "$awsConfigVersion",
                                "defaultConfigPath": $defaultConfigPath,
                                "partitionsConfigPath": $partitionsConfigPath,
                                "timeoutDefaultsConfigPath": $timeoutDefaultsConfigPath,
                                "integrationTestPath": $integrationTestPath
                            }
                        }
                        ${service.extraConfig ?: ""}
                    }
                }
            }
        """.trimIndent()
    }
    val projections = serviceProjections.joinToString(",\n")
    return """
    {
        "version": "1.0",
        "projections": { $projections }
    }
    """
}

// DocumentV2 compatibility baseline tooling. See `software.amazon.smithy.rustsdk.documentv2.DocumentV2Inventory`.
//
// - `./gradlew :aws:sdk:documentV2Inventory` writes `build/document-v2-inventory/document-v2-inventory.{json,md}`,
//   the inventory of every member whose generated Rust type holds documents directly, and the operations and shapes
//   that reach them. Pass `-Paws.sdk.models.path=<aws-sdk-rust>/aws-models` to scan a release's models, and
//   `-Paws.sdk.documentV2.asBaseline=true` to check that the result can be a compatibility baseline. The release
//   tag and commit are read from the `aws-sdk-rust` checkout, or from `-Paws.sdk.documentV2.sourceTag` and
//   `-Paws.sdk.documentV2.sourceCommit`.
// - `./gradlew :aws:sdk:documentV2Drift -Paws.sdk.documentV2.baseline=<file>` also compares the inventory with a
//   baseline, writes `build/document-v2-inventory/drift.md`, and fails if the drift needs review.
//
// Both replace code generation with the inventory plugin, so they can't run in the same build as `assemble`.
val documentV2InventoryPlugin = "rust-document-v2-inventory"
val documentV2InventoryDir = layout.buildDirectory.dir("document-v2-inventory").get()
val documentV2InventoryFile = documentV2InventoryDir.file("document-v2-inventory.json").asFile
val documentV2InventoryTool = "software.amazon.smithy.rustsdk.documentv2.DocumentV2InventoryTool"
val documentV2AsBaseline = properties.get("aws.sdk.documentV2.asBaseline").toBoolean()
val documentV2Source =
    aws.sdk.DocumentV2InventorySource(
        awsSdkRustTag = properties.get("aws.sdk.documentV2.sourceTag"),
        awsSdkRustCommit = properties.get("aws.sdk.documentV2.sourceCommit"),
        smithyVersion = libs.versions.smithy.version.get(),
    )
val documentV2Baseline: String? = properties.get("aws.sdk.documentV2.baseline")

/**
 * Task to generate smithyBuild.json dynamically
 */
tasks.register("generateSmithyBuild") {
    description = "generate smithy-build.json"
    inputs.property("servicelist", awsServices.services.toString())
    inputs.dir(projectDir.resolve("aws-models"))
    inputs.file(projectDir.resolve("sdk-timeout-defaults.json"))
    outputs.file(layout.buildDirectory.file("smithy-build.json"))

    doFirst {
        // `documentV2Inventory` runs the same projections with the inventory plugin, which writes each client's
        // DocumentV2 inventory instead of generating it.
        val pluginName =
            if (gradle.taskGraph.hasTask("${project.path}:documentV2Inventory")) {
                documentV2InventoryPlugin
            } else {
                "rust-client-codegen"
            }
        layout.buildDirectory.file("smithy-build.json").get().asFile
            .writeText(generateSmithyBuild(awsServices, pluginName))
    }
    // TODO(https://github.com/smithy-lang/smithy-rs/issues/3599)
    outputs.upToDateWhen { false }
}

gradle.taskGraph.whenReady {
    if (hasTask("${project.path}:documentV2Inventory") && hasTask("${project.path}:relocateServices")) {
        throw GradleException("`documentV2Inventory` and `documentV2Drift` replace code generation; run them alone")
    }
}

tasks.register<JavaExec>("documentV2Inventory") {
    description = "Write the DocumentV2 inventory of the SDK's projections"
    dependsOn("smithyBuild")
    classpath = sourceSets["main"].runtimeClasspath
    mainClass.set(documentV2InventoryTool)
    val sources = documentV2InventoryDir.file("sources.json").asFile
    args(
        listOfNotNull(
            "merge",
            "--sources", sources.absolutePath,
            "--out", documentV2InventoryFile.absolutePath,
            "--report", documentV2InventoryDir.file("document-v2-inventory.md").asFile.absolutePath,
            "--as-baseline".takeIf { documentV2AsBaseline },
        ),
    )
    doFirst {
        aws.sdk.writeDocumentV2InventorySources(
            services = awsServices,
            rootDir = rootProject.projectDir,
            projectionsDir = layout.buildDirectory.dir("smithyprojections/sdk").get().asFile,
            pluginName = documentV2InventoryPlugin,
            inventoryFileName = documentV2InventoryFile.name,
            source = documentV2Source,
            out = sources,
        )
    }
    outputs.upToDateWhen { false }
}

tasks.register<JavaExec>("documentV2Drift") {
    description = "Compare the SDK's DocumentV2 inventory with a compatibility baseline"
    dependsOn("documentV2Inventory")
    classpath = sourceSets["main"].runtimeClasspath
    mainClass.set(documentV2InventoryTool)
    doFirst {
        val baseline =
            documentV2Baseline
                ?: throw GradleException("pass the baseline to compare with as `-Paws.sdk.documentV2.baseline=<file>`")
        args(
            "diff",
            "--baseline", file(baseline).absolutePath,
            "--current", documentV2InventoryFile.absolutePath,
            "--report", documentV2InventoryDir.file("drift.md").asFile.absolutePath,
        )
    }
    outputs.upToDateWhen { false }
}

tasks.register("generateIndexMd") {
    dependsOn("jar")

    inputs.property("servicelist", awsServices.services.toString())
    val indexMd = outputDir.file("index.md").asFile
    outputs.file(indexMd)
    doLast {
        project.docsLandingPage(awsServices, indexMd)
    }
}

tasks.register("relocateServices") {
    description = "relocate AWS services to their final destination"
    dependsOn("jar")

    doLast {
        awsServices.services.forEach {
            logger.info("Relocating ${it.module}...")
            copy {
                from(layout.buildDirectory.dir("smithyprojections/sdk/${it.module}/rust-client-codegen"))
                into(sdkOutputDir.dir(it.module))
            }

            copy {
                from(projectDir.resolve("integration-tests/${it.module}/tests"))
                into(sdkOutputDir.dir(it.module).dir("tests"))
            }

            copy {
                from(projectDir.resolve("integration-tests/${it.module}/benches"))
                into(sdkOutputDir.dir(it.module).dir("benches"))
            }
        }
    }
    inputs.dir(layout.buildDirectory.dir("smithyprojections/sdk"))
    outputs.dir(sdkOutputDir)
}

tasks.register("relocateTests") {
    description = "relocate the root integration tests and rewrite path dependencies"
    dependsOn("jar")

    doLast {
        if (awsServices.rootTests.isNotEmpty()) {
            copy {
                val testDir = projectDir.resolve("integration-tests")
                from(testDir)
                awsServices.rootTests.forEach { test ->
                    include(test.path.toRelativeString(testDir) + "/**")
                }
                into(outputDir.dir("tests"))
                exclude("**/target")
                filter { line -> line.replace("build/aws-sdk/sdk/", "sdk/") }
            }
        }
    }
    for (test in awsServices.rootTests) {
        inputs.dir(test.path)
    }
    outputs.dir(outputDir)
}

/**
 * The aws/rust-runtime crates depend on local versions of the Smithy core runtime enabling local compilation. However,
 * those paths need to be replaced in the final build. We should probably fix this with some symlinking.
 */
fun rewritePathDependency(line: String): String {
    // some runtime crates are actually dependent on the generated bindings:
    return line.replace("../sdk/build/aws-sdk/sdk/", "")
        // others use relative dependencies::
        .replace("../../rust-runtime/", "")
}

tasks.register<Copy>("copyAllRuntimes") {
    dependsOn("jar")
    from("$rootDir/aws/rust-runtime") {
        CrateSet.AWS_SDK_RUNTIME.forEach { include("${it.name}/**") }
    }
    from("$rootDir/rust-runtime") {
        CrateSet.AWS_SDK_SMITHY_RUNTIME.forEach { include("${it.name}/**") }
    }
    exclude("**/target")
    exclude("**/Cargo.lock")
    exclude("**/node_modules")
    into(sdkOutputDir)
}

tasks.register("relocateAwsRuntime") {
    dependsOn("copyAllRuntimes")
    doLast {
        // Patch the Cargo.toml files
        CrateSet.AWS_SDK_RUNTIME.forEach { module ->
            patchFile(sdkOutputDir.file("${module.name}/Cargo.toml").asFile) { line ->
                rewriteRuntimeCrateVersion(
                    properties.get(module.versionPropertyName)!!,
                    line.let(::rewritePathDependency),
                )
            }
        }
    }
}
tasks.register("relocateRuntime") {
    dependsOn("copyAllRuntimes")
    doLast {
        // Patch the Cargo.toml files
        CrateSet.AWS_SDK_SMITHY_RUNTIME.forEach { module ->
            patchFile(sdkOutputDir.file("${module.name}/Cargo.toml").asFile) { line ->
                rewriteRuntimeCrateVersion(properties.get(module.versionPropertyName)!!, line)
            }
        }
    }
}

tasks.register<Copy>("relocateChangelog") {
    dependsOn("jar")
    from("$rootDir/aws")
    include("SDK_CHANGELOG.md")
    into(outputDir)
    rename("SDK_CHANGELOG.md", "CHANGELOG.md")
}

fun generateCargoWorkspace(services: AwsServices): String {
    return """
    |[workspace]
    |resolver = "2"
    |exclude = [${"\n"}${services.excludedFromWorkspace().joinToString(",\n") { "|    \"$it\"" }}
    |]
    |members = [${"\n"}${services.includedInWorkspace().joinToString(",\n") { "|    \"$it\"" }}
    |]
    """.trimMargin()
}

tasks.register("generateCargoWorkspace") {
    description = "generate Cargo.toml workspace file"
    doFirst {
        outputDir.asFile.mkdirs()
        outputDir.file("Cargo.toml").asFile.writeText(generateCargoWorkspace(awsServices))
        rootProject.rootDir.resolve("clippy-root.toml").copyTo(outputDir.file("clippy.toml").asFile, overwrite = true)
    }
    inputs.property("servicelist", awsServices.moduleNames.toString())
    for (test in awsServices.rootTests) {
        inputs.dir(test.path)
    }
    outputs.file(outputDir.file("Cargo.toml"))
    outputs.file(outputDir.file("clippy.toml"))
    outputs.upToDateWhen { false }
}

tasks.register<ExecRustBuildTool>("fixManifests") {
    description = "Run the publisher tool's `fix-manifests` sub-command on the generated services"
    dependsOn("relocateServices")
    dependsOn("relocateRuntime")
    dependsOn("relocateAwsRuntime")
    dependsOn("relocateTests")

    inputs.dir(publisherToolPath)
    outputs.dir(outputDir)

    toolPath = publisherToolPath
    binaryName = "publisher"
    arguments = mutableListOf("fix-manifests", "--location", outputDir.asFile.absolutePath)
}

tasks.register<ExecRustBuildTool>("hydrateReadme") {
    description = "Run the publisher tool's `hydrate-readme` sub-command to create the final AWS Rust SDK README file"
    dependsOn("generateVersionManifest")

    inputs.dir(publisherToolPath)
    inputs.file(rootProject.projectDir.resolve("aws/SDK_README.md.hb"))
    outputs.file(outputDir.file("README.md").asFile.absolutePath)

    toolPath = publisherToolPath
    binaryName = "publisher"
    arguments = listOf(
        "hydrate-readme",
        "--versions-manifest", outputDir.file("versions.toml").toString(),
        "--msrv", getRustMSRV(),
        "--input", rootProject.projectDir.resolve("aws/SDK_README.md.hb").toString(),
        "--output", outputDir.file("README.md").asFile.absolutePath,
    )
}

tasks.register<RequireRustBuildTool>("requireCrateHasher") {
    description = "Ensures the crate-hasher tool is available"
    inputs.dir(crateHasherToolPath)
    toolPath = crateHasherToolPath
}

tasks.register<ExecRustBuildTool>("generateVersionManifest") {
    description = "Generate the SDK version.toml file"
    dependsOn("requireCrateHasher")
    dependsOn("fixManifests")

    inputs.dir(publisherToolPath)

    toolPath = publisherToolPath
    binaryName = "publisher"
    arguments = mutableListOf(
        "generate-version-manifest",
        "--input-location",
        sdkOutputDir.asFile.absolutePath,
        "--output-location",
        outputDir.asFile.absolutePath,
        "--smithy-build",
        layout.buildDirectory.file("smithy-build.json").get().asFile.normalize().absolutePath,
    ).apply {
        getPreviousReleaseVersionManifestPath()?.let { manifestPath ->
            add("--previous-release-versions")
            add(manifestPath)
        }
    }
}

tasks.smithyBuild.configure {
    inputs.file(layout.buildDirectory.file("smithy-build.json"))
    inputs.dir(projectDir.resolve("aws-models"))
    inputs.file(projectDir.resolve("sdk-timeout-defaults.json"))
    dependsOn("generateSmithyBuild")
    dependsOn("generateCargoWorkspace")
    outputs.upToDateWhen { false }
}

tasks.assemble.configure {
    dependsOn(
        "deleteSdk",
        "jar",
        "relocateServices",
        "relocateRuntime",
        "relocateAwsRuntime",
        "relocateTests",
        "generateIndexMd",
        "fixManifests",
        "generateVersionManifest",
        "hydrateReadme",
        "relocateChangelog",
    )
    finalizedBy("copyCheckedInSdkLockfile")
    outputs.upToDateWhen { false }
}

tasks.register<Copy>("copyCheckedInSdkLockfile") {
    description = "Copy the checked-in SDK lockfile to the build directory"
    this.outputs.upToDateWhen { false }
    from(checkedInSdkLockfile)
    into(outputDir)
}

tasks.register<Copy>("replaceCheckedInSdkLockfile") {
    description = "Replace the checked-in SDK lockfile by copying the one in the build directory back to `aws/sdk`"
    dependsOn("copyCheckedInSdkLockfile")
    dependsOn("downgradeAwsSdkLockfile")
    this.outputs.upToDateWhen { false }
    from(generatedSdkLockfile)
    into(awsSdkPath)
}

project.registerCargoCommandsTasks(outputDir.asFile)
project.registerGenerateCargoConfigTomlTask(outputDir.asFile)

// The task name "test" is already registered by one of our plugins
tasks.register("sdkTest") {
    description = "Run Cargo clippy/test/docs against the generated SDK."
    dependsOn("assemble")
    finalizedBy(Cargo.CLIPPY.toString, Cargo.TEST.toString, Cargo.DOCS.toString)
}

/**
 * Generate tasks for pinning broken dependencies to bypass compatibility issues
 *
 * Some dependencies may have compatibility issues that prevent updating to the latest versions.
 * In such cases, we pin these dependencies to the last known working versions.
 *
 * To update broken dependencies (maybe for CI/CD with the latest versions), run a task with the flag, e.g.,
 * `./gradlew -Paws.sdk.force.update.broken.dependencies aws:sdk:cargoUpdateAllLockfiles`
 */
fun Project.registerDowngradeFor(
    dir: File,
    name: String,
): TaskProvider<Exec> {
    return tasks.register<Exec>("downgrade${name}Lockfile") {
        onlyIf {
            properties["aws.sdk.force.update.broken.dependencies"] == null
        }
        executable = "sh" // noop to avoid execCommand == null
        doLast {
            val crateNameToLastKnownWorkingVersions =
                mapOf(
                    "libfuzzer-sys" to "0.4.7", // TODO(https://github.com/rust-fuzz/libfuzzer/issues/126)
                    "crc-fast" to "1.9.0", // TODO(https://github.com/smithy-lang/smithy-rs/issues/3981)
                    "serde_json" to "1.0.146", // TODO(https://github.com/serde-rs/json/issues/1309)
                )

            crateNameToLastKnownWorkingVersions.forEach { (crate, version) ->
                // doesn't matter even if the specified crate does not exist in the lockfile
                exec {
                    workingDir(dir)
                    commandLine("sh", "-c", "cargo update $crate --precise $version || true")
                }
            }
        }
    }
}

val downgradeAwsConfigLockfile = registerDowngradeFor(awsConfigPath, "AwsConfig")
val downgradeAwsRuntimeLockfile = registerDowngradeFor(awsRustRuntimePath, "AwsRustRuntime")
val downgradeSmithyRuntimeLockfile = registerDowngradeFor(rustRuntimePath, "RustRuntime")
val downgradeAwsSdkLockfile = registerDowngradeFor(outputDir.asFile, "AwsSdk")

// Tasks for updating individual Cargo.lock files
fun Project.registerCargoUpdateFor(
    dir: File,
    name: String,
    dependsOn: List<String> = emptyList(),
): TaskProvider<Exec> {
    return tasks.register<Exec>("cargoUpdate${name}Lockfile") {
        dependsOn(dependsOn)
        workingDir(dir)
        environment("RUSTFLAGS", "--cfg aws_sdk_unstable")
        commandLine("cargo", "update")
        finalizedBy("downgrade${name}Lockfile")
    }
}

val cargoUpdateAwsConfigLockfile = registerCargoUpdateFor(awsConfigPath, "AwsConfig", listOf("assemble"))
val cargoUpdateAwsRuntimeLockfile = registerCargoUpdateFor(awsRustRuntimePath, "AwsRustRuntime")
val cargoUpdateSmithyRuntimeLockfile = registerCargoUpdateFor(rustRuntimePath, "RustRuntime")

/**
 * Updates the lockfile located in the `aws/sdk` directory.
 *
 * Previously, we would run `cargo generate-lockfile` in the `aws-sdk-rust` repository and then copy the resulting
 * `Cargo.lock` into the `smithy-rs` repository. This approach introduced a delay, as new dependencies added to runtime
 * crates would not be reflected in the SDK lockfile until the runtime crates were released to the `aws-sdk-rust`
 * repository.
 *
 * We now generate a lockfile directly in `aws/sdk/build/aws-sdk`, which suffices for our CI/CD purposes, as it covers
 * the crate dependencies used by the SDK:
 * - Smithy runtime crates and inlineables
 * - Smithy codegen decorators
 * - Aws runtime crates and inlineables
 * - Aws SDK codegen decorators
 * - Service customizations (as long as we have their models in `aws/sdk/aws-models`)
 */
val cargoUpdateAwsSdkLockfile = tasks.register<Exec>("cargoUpdateAwsSdkLockfile") {
    dependsOn("assemble")
    workingDir(outputDir)
    environment("RUSTFLAGS", "--cfg aws_sdk_unstable")
    commandLine("cargo", "update")
    finalizedBy(
        "downgradeAwsSdkLockfile",
        "replaceCheckedInSdkLockfile",
    )
}

tasks.register<Exec>("syncAwsSdkLockfile") {
    description = """
       Synchronize the SDK lockfile to ensure that it includes all dependencies specified in runtime lockfiles.
    """
    dependsOn("assemble")
    workingDir(outputDir)
    environment("RUSTFLAGS", "--cfg aws_sdk_unstable")
    // Using `cargo generate-lockfile` or `cargo update` is not suitable here, as they update dependencies to their
    // latest versions. Instead, we need to preserve the existing dependencies in the SDK lockfile while incorporating
    // new dependencies introduced by runtime crates. This can be achieved by running `cargo check` with the lockfile
    // copied to the `aws/sdk/build/aws-sdk` directory.
    commandLine("cargo", "check", "--all-features")
    doLast {
        // We avoid using `replaceCheckedInSdkLockfile` in favor of `copy` to prevent dependency on
        // `downgradeAwsSdkLockfile`. Downgrading dependencies is unnecessary when synchronizing the SDK lockfile with
        // runtime lockfiles.
        copy {
            from(generatedSdkLockfile)
            into(awsSdkPath)
        }
    }
}

// Parent task to update all the Cargo.lock files
tasks.register("cargoUpdateAllLockfiles") {
    description = """
        Update Cargo.lock files for aws-config, aws/rust-runtime, rust-runtime, and the workspace created by the
        assemble task.
    """
    finalizedBy(
        cargoUpdateAwsSdkLockfile,
        cargoUpdateAwsConfigLockfile,
        cargoUpdateAwsRuntimeLockfile,
        cargoUpdateSmithyRuntimeLockfile,
    )
}

tasks.register<Delete>("deleteSdk") {
    delete(
        fileTree(outputDir) {
            // Delete files but keep directories so that terminals don't get messed up in local development
            include("**/*.*")
        },
    )
}
tasks["clean"].dependsOn("deleteSdk")
tasks["clean"].doFirst {
    delete(layout.buildDirectory.file("smithy-build.json"))
}
