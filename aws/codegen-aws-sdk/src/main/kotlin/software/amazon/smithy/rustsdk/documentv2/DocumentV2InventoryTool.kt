/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk.documentv2

import software.amazon.smithy.model.SourceException
import software.amazon.smithy.model.node.ArrayNode
import software.amazon.smithy.model.node.Node
import software.amazon.smithy.model.node.ObjectNode
import java.io.PrintStream
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import kotlin.system.exitProcess

/**
 * Command-line entry point for the `DocumentV2` inventory tasks in `aws/sdk/build.gradle.kts`.
 *
 * - `merge --sources <file> --out <file> --report <file> [--as-baseline]` combines the inventory of each projection
 *   into one [DocumentV2Inventory] and a Markdown report. `--sources` names a JSON file, written by the Gradle task,
 *   that lists each projection's module, inventory file, and model files, and the build's provenance.
 *   `--as-baseline` also checks that the result can be a compatibility baseline.
 * - `diff --baseline <file> --current <file> --report <file>` compares a current inventory with a baseline, writes
 *   a Markdown report, and exits with status 1 when the [DocumentV2Drift] has failures.
 */
object DocumentV2InventoryTool {
    @JvmStatic
    fun main(args: Array<String>) {
        exitProcess(run(args.toList(), System.out))
    }

    /** Runs a command and returns the exit status: 0 on success, 1 for drift failures, and 2 for usage errors. */
    fun run(
        args: List<String>,
        out: PrintStream,
    ): Int {
        val command = args.firstOrNull()
        return try {
            val options = Options.parse(args.drop(1))
            when (command) {
                "merge" -> merge(options, out)
                "diff" -> diff(options, out)
                else -> {
                    out.println("usage: merge --sources <file> --out <file> --report <file> [--as-baseline]")
                    out.println("       diff --baseline <file> --current <file> --report <file>")
                    2
                }
            }
        } catch (e: IllegalArgumentException) {
            out.println("error: ${e.message}")
            2
        } catch (e: SourceException) {
            out.println("error: ${e.message}")
            2
        }
    }

    private fun merge(
        options: Options,
        out: PrintStream,
    ): Int {
        val sources = read(options.path("sources")).expectObjectNode()
        val projections =
            sources.expectArrayMember("projections").map { node ->
                val projection = node.expectObjectNode()
                val module = projection.expectStringMember("module").value
                val file = Paths.get(projection.expectStringMember("inventory").value)
                require(Files.exists(file)) {
                    "`$module` has no inventory at $file. Run smithyBuild with `-Paws.sdk.documentV2.inventory=true`."
                }
                val inventory = DocumentV2ProjectionInventory.fromNode(read(file))
                require(inventory.module == module) { "$file is the inventory of `${inventory.module}`, not `$module`" }
                inventory to projection.getArrayMember("modelFiles").orElse(ArrayNode.arrayNode())
            }

        val withMembers = projections.filter { (inventory, _) -> inventory.members.isNotEmpty() }
        val provenance =
            sources.getObjectMember("provenance").orElse(Node.objectNode()).toBuilder()
                .withMember(
                    "modelFiles",
                    ObjectNode.builder().apply {
                        withMembers.sortedBy { it.first.module }.forEach { (inventory, files) ->
                            withMember(inventory.module, files)
                        }
                    }.build(),
                )
                .build()
        val inventory = DocumentV2Inventory.merge(projections.map { it.first }, provenance)
        if (options.flag("as-baseline")) {
            inventory.validateAsBaseline()
            val missing = listOf("awsSdkRustTag", "awsSdkRustCommit").filter { !provenance.getStringMember(it).isPresent }
            require(missing.isEmpty()) { "a baseline must record ${missing.joinToString(" and ")}" }
        }

        write(options.path("out"), DocumentV2InventoryJson.print(inventory.toNode()))
        write(options.path("report"), DocumentV2Reports.inventory(inventory))
        out.println(
            "Merged ${inventory.scannedModules.size} projections: ${inventory.projections.size} have " +
                "${inventory.projections.sumOf { it.members.size }} members that hold documents.",
        )
        return 0
    }

    private fun diff(
        options: Options,
        out: PrintStream,
    ): Int {
        val baseline = DocumentV2Inventory.fromNode(read(options.path("baseline")))
        baseline.validateAsBaseline()
        val current = DocumentV2Inventory.fromNode(read(options.path("current")))
        val drift = DocumentV2Drift.compare(baseline, current)
        write(options.path("report"), DocumentV2Reports.drift(drift, baseline, current))
        for (failure in drift.failures) {
            out.println("${failure.kind} ${failure.module} ${failure.key ?: ""}: ${failure.detail}")
        }
        out.println(
            "${drift.failures.size} failures, ${drift.findings(DocumentV2Drift.Kind.ADDED).size} members added, " +
                "${drift.findings(DocumentV2Drift.Kind.REMOVED).size} removed.",
        )
        return if (drift.failures.isEmpty()) 0 else 1
    }

    private fun read(path: Path): Node = DocumentV2InventoryJson.parse(Files.readString(path), path.toString())

    private fun write(
        path: Path,
        text: String,
    ) {
        path.toAbsolutePath().parent?.also { Files.createDirectories(it) }
        Files.writeString(path, text)
    }

    private class Options(private val values: Map<String, String>, private val flags: Set<String>) {
        fun path(name: String): Path =
            Paths.get(values[name] ?: throw IllegalArgumentException("missing `--$name <file>`"))

        fun flag(name: String): Boolean = name in flags

        companion object {
            private val booleanFlags = setOf("as-baseline")

            fun parse(args: List<String>): Options {
                val values = mutableMapOf<String, String>()
                val flags = mutableSetOf<String>()
                var i = 0
                while (i < args.size) {
                    val arg = args[i]
                    require(arg.startsWith("--")) { "unexpected argument `$arg`" }
                    val name = arg.removePrefix("--")
                    if (name in booleanFlags) {
                        flags += name
                        i += 1
                    } else {
                        require(i + 1 < args.size) { "`$arg` needs a value" }
                        values[name] = args[i + 1]
                        i += 2
                    }
                }
                return Options(values, flags)
            }
        }
    }
}
