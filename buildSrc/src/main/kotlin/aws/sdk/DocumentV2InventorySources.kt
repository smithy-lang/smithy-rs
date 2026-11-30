/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package aws.sdk

import software.amazon.smithy.model.node.ArrayNode
import software.amazon.smithy.model.node.Node
import software.amazon.smithy.model.node.ObjectNode
import java.io.File
import java.security.MessageDigest
import java.util.concurrent.TimeUnit

/** Where the models and generator of a `DocumentV2` inventory came from. */
data class DocumentV2InventorySource(
    /** The `aws-sdk-rust` release tag of the models, if they came from a release. */
    val awsSdkRustTag: String?,
    /** The `aws-sdk-rust` commit of the models. */
    val awsSdkRustCommit: String?,
    /** The Smithy version the inventory was collected with. */
    val smithyVersion: String,
)

/**
 * Writes the sources file that `DocumentV2InventoryTool merge` reads.
 *
 * It lists, for each projection, the module, the inventory file that the `rust-document-v2-inventory` plugin
 * writes, and the model files with their SHA-256 hashes. Its `provenance` records the source of the models and the
 * smithy-rs commit, and a hash over every model and configuration file. When the models come from an `aws-sdk-rust`
 * checkout outside [rootDir], the release tag, commit, and generator revision are read from it unless [source]
 * gives them.
 */
fun writeDocumentV2InventorySources(
    services: AwsServices,
    rootDir: File,
    projectionsDir: File,
    pluginName: String,
    inventoryFileName: String,
    source: DocumentV2InventorySource,
    out: File,
) {
    val modelsDir = services.partitionsConfigPath.absoluteFile.parentFile
    // Models inside this checkout, such as `aws/sdk/aws-models`, don't come from an `aws-sdk-rust` release.
    val externalModels = !modelsDir.normalize().startsWith(rootDir.absoluteFile.normalize())

    fun modelsGit(vararg args: String): String? = if (externalModels) git(modelsDir, *args) else null

    val configFiles =
        listOf(services.partitionsConfigPath, services.defaultConfigPath, services.timeoutDefaultsConfigPath)
    val hashes = mutableMapOf<String, String>()

    fun fileNode(file: File): ObjectNode {
        val path = relativePath(file, rootDir, modelsDir)
        val sha256 = sha256(file.readBytes())
        hashes[path] = sha256
        return ObjectNode.builder().withMember("path", path).withMember("sha256", sha256).build()
    }

    val projections =
        services.services.map { service ->
            ObjectNode.builder()
                .withMember("module", service.crate())
                .withMember(
                    "inventory",
                    projectionsDir.resolve("${service.module}/$pluginName/$inventoryFileName").absolutePath,
                )
                .withMember("modelFiles", ArrayNode.fromNodes(service.modelFiles().map(::fileNode)))
                .build()
        }
    val configNodes = configFiles.map(::fileNode)
    val bundle = hashes.toSortedMap().entries.joinToString("") { (path, sha256) -> "$path $sha256\n" }

    val releaseGenerator =
        modelsDir.parentFile?.resolve("versions.toml")?.takeIf { externalModels && it.isFile }?.readLines()
            ?.firstOrNull { it.startsWith("smithy_rs_revision") }
            ?.substringAfter("=")?.trim()?.trim('\'', '"')
    val provenance =
        ObjectNode.builder()
            .apply {
                (source.awsSdkRustTag ?: modelsGit("describe", "--tags", "--exact-match"))
                    ?.also { withMember("awsSdkRustTag", it) }
                (source.awsSdkRustCommit ?: modelsGit("rev-parse", "HEAD"))
                    ?.also { withMember("awsSdkRustCommit", it) }
                releaseGenerator?.also { withMember("releaseSmithyRsCommit", it) }
                git(rootDir, "rev-parse", "HEAD")?.also { withMember("smithyRsCommit", it) }
                git(rootDir, "status", "--porcelain", "--untracked-files=no")
                    ?.also { withMember("smithyRsDirty", it.isNotEmpty()) }
            }
            .withMember("smithyVersion", source.smithyVersion)
            .withMember("modelBundleSha256", sha256(bundle.toByteArray()))
            .withMember("configFiles", ArrayNode.fromNodes(configNodes))
            .build()

    out.parentFile.mkdirs()
    out.writeText(
        Node.prettyPrintJson(
            ObjectNode.builder()
                .withMember("provenance", provenance)
                .withMember("projections", ArrayNode.fromNodes(projections))
                .build(),
            "  ",
        ) + "\n",
    )
}

private fun relativePath(
    file: File,
    vararg roots: File,
): String {
    val absolute = file.absoluteFile.normalize()
    for (root in roots) {
        val base = root.absoluteFile.normalize()
        if (absolute.startsWith(base)) return absolute.relativeTo(base).invariantSeparatorsPath
    }
    return absolute.name
}

private fun sha256(bytes: ByteArray): String =
    MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

/** Runs `git` in [dir] and returns its trimmed output, or null if [dir] isn't in a git checkout. */
private fun git(
    dir: File,
    vararg args: String,
): String? {
    if (!dir.isDirectory) return null
    val process =
        ProcessBuilder(listOf("git", *args)).directory(dir).redirectError(ProcessBuilder.Redirect.DISCARD).start()
    val output = process.inputStream.bufferedReader().readText()
    if (!process.waitFor(60, TimeUnit.SECONDS) || process.exitValue() != 0) return null
    return output.trim()
}
