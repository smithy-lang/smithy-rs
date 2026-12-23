/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.core.smithy.generators

import com.moandjiezana.toml.TomlWriter
import software.amazon.smithy.rust.codegen.core.Version
import software.amazon.smithy.rust.codegen.core.rustlang.CargoDependency
import software.amazon.smithy.rust.codegen.core.rustlang.DependencyScope
import software.amazon.smithy.rust.codegen.core.rustlang.Feature
import software.amazon.smithy.rust.codegen.core.rustlang.RustWriter
import software.amazon.smithy.rust.codegen.core.smithy.CoreRustSettings
import software.amazon.smithy.rust.codegen.core.util.deepMergeWith

/**
 * Customizations to apply to the generated Cargo.toml file.
 *
 * This is a nested map of key/value that represents the properties in a crate manifest.
 * For example, the following
 *
 * ```kotlin
 * mapOf(
 *     "package" to mapOf(
 *         "name" to "foo",
 *         "version" to "1.0.0",
 *     )
 * )
 * ```
 *
 * is equivalent to
 *
 * ```toml
 * [package]
 * name = "foo"
 * version = "1.0.0"
 * ```
 */
typealias ManifestCustomizations = Map<String, Any?>

/**
 * Generates the crate manifest Cargo.toml file.
 */
class CargoTomlGenerator(
    private val moduleName: String,
    private val moduleVersion: String,
    private val moduleAuthors: List<String>,
    private val moduleDescription: String?,
    private val moduleLicense: String?,
    private val moduleRepository: String?,
    private val minimumSupportedRustVersion: String?,
    private val protocolId: String?,
    private val writer: RustWriter,
    private val manifestCustomizations: ManifestCustomizations = emptyMap(),
    private val dependencies: List<CargoDependency> = emptyList(),
    private val features: List<Feature> = emptyList(),
) {
    constructor(
        settings: CoreRustSettings,
        protocolId: String?,
        writer: RustWriter,
        manifestCustomizations: ManifestCustomizations,
        dependencies: List<CargoDependency>,
        features: List<Feature>,
    ) : this(
        settings.moduleName,
        settings.moduleVersion,
        settings.moduleAuthors,
        settings.moduleDescription,
        settings.license,
        settings.moduleRepository,
        settings.minimumSupportedRustVersion,
        protocolId,
        writer,
        manifestCustomizations,
        dependencies,
        features,
    )

    fun render() {
        val cargoFeatures = features.map { it.name to it.deps }.toMutableList()
        if (features.isNotEmpty()) {
            cargoFeatures.add("default" to features.filter { it.default }.map { it.name })
        }

        val cargoToml =
            mapOf(
                "package" to
                    listOfNotNull(
                        "name" to moduleName,
                        "version" to moduleVersion,
                        "authors" to moduleAuthors,
                        moduleDescription?.let { "description" to it },
                        "edition" to "2021",
                        "license" to moduleLicense,
                        "repository" to moduleRepository,
                        minimumSupportedRustVersion?.let { "rust-version" to it },
                        "metadata" to
                            listOfNotNull(
                                "smithy" to
                                    listOfNotNull(
                                        "codegen-version" to Version.fromDefaultResource().gitHash,
                                        "protocol" to protocolId,
                                    ).toMap(),
                            ).toMap(),
                    ).toMap(),
                "dependencies" to
                    dependencies.filter { it.scope == DependencyScope.Compile }
                        .associate { it.name to it.toMap() },
                "build-dependencies" to
                    dependencies.filter { it.scope == DependencyScope.Build }
                        .associate { it.name to it.toMap() },
                "dev-dependencies" to
                    dependencies.filter { it.scope == DependencyScope.Dev }
                        .associate { it.name to it.toMap() },
                "features" to cargoFeatures.toMap(),
            ).deepMergeWith(manifestCustomizations)
                .let(::listDocsBuildFeaturesExplicitly)

        writer.writeWithNoFormatting(TomlWriter().write(cargoToml))
    }

    /**
     * Replaces `[package.metadata.docs.rs] all-features = true` with the list of features a documentation
     * build may enable, when some feature may not be enabled by one.
     *
     * A documentation build compiles the dependencies of every feature it enables, and `all-features` is a
     * single switch: Cargo has no way to exclude one feature from it. A crate carrying a feature whose
     * dependencies need CMake, Go and Perl — the FIPS 140-3 validated AWS-LC module — therefore cannot be
     * documented on a host without that tooling, which is any host that only has a Rust toolchain. Naming
     * the features instead documents everything else and builds nothing extra, since both docs.rs and
     * `cargo brazil docsrs` read `features` in place of `all-features`.
     *
     * Features are left alone when none is excluded, so a crate with no such feature keeps `all-features`.
     */
    private fun listDocsBuildFeaturesExplicitly(cargoToml: Map<String, Any?>): Map<String, Any?> {
        if (features.all { it.enabledInDocsBuild }) {
            return cargoToml
        }
        // Only rewrite a table that is already there and already asks for every feature. A crate that
        // configures docs.rs some other way, or not at all, is left as it is rather than given a table it
        // never asked for.
        val docsRs =
            listOf("package", "metadata", "docs", "rs").fold(cargoToml as Any?) { table, key ->
                (table as? Map<*, *>)?.get(key)
            }
        if ((docsRs as? Map<*, *>)?.get("all-features") != true) {
            return cargoToml
        }
        return cargoToml.deepMergeWith(
            mapOf(
                "package" to
                    mapOf(
                        "metadata" to
                            mapOf(
                                "docs" to
                                    mapOf(
                                        "rs" to
                                            mapOf(
                                                "all-features" to false,
                                                "features" to features.filter { it.enabledInDocsBuild }.map { it.name },
                                            ),
                                    ),
                            ),
                    ),
            ),
        )
    }
}
