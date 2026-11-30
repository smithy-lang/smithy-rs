/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk.documentv2

import io.kotest.matchers.shouldBe
import io.kotest.matchers.string.shouldContain
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.assertThrows
import org.junit.jupiter.api.io.TempDir
import software.amazon.smithy.aws.traits.protocols.AwsJson1_1Trait
import software.amazon.smithy.aws.traits.protocols.RestJson1Trait
import software.amazon.smithy.model.node.ExpectationNotMetException
import software.amazon.smithy.model.node.Node
import software.amazon.smithy.model.node.ObjectNode
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.rustsdk.documentv2.DocumentV2Drift.Kind
import java.io.ByteArrayOutputStream
import java.io.PrintStream
import java.nio.file.Files
import java.nio.file.Path

class DocumentV2DriftTest {
    private val provenance = DocumentV2InventoryCollectorTest.provenance
    private val document = DocumentV2PathStep(DocumentV2PathStep.Kind.DOCUMENT, ShapeId.from("smithy.api#Document"))

    private fun key(name: String) = DocumentV2MemberKey.ShapeMember(ShapeId.from("ns#Owner\$$name"))

    private fun operationKey(name: String) =
        DocumentV2MemberKey.OperationMember(ShapeId.from("ns#PutThing"), DocumentV2OperationRole.INPUT, name)

    private fun member(
        key: DocumentV2MemberKey,
        path: List<DocumentV2PathStep> = listOf(document),
        lane: DocumentV2Lane = DocumentV2Lane.SIDE_BY_SIDE,
    ) = DocumentV2MemberEntry(
        key = key,
        owner = ShapeId.from("ns#Owner"),
        ownerRole = DocumentV2MemberEntry.OwnerRole.TYPE,
        fingerprint = DocumentV2Fingerprint(DocumentV2Fingerprint.OwnerKind.STRUCTURE, path),
        lane = lane,
        api = DocumentV2GeneratedApi("payload", "Option<Document>"),
    )

    private fun projection(
        module: String,
        vararg members: DocumentV2MemberEntry,
        protocol: ShapeId = RestJson1Trait.ID,
        schemaSerde: Boolean = true,
        service: String = "ns#Service",
    ) = DocumentV2ProjectionInventory(
        module,
        ShapeId.from(service),
        protocol,
        schemaSerde,
        members.sortedBy { it.key },
        listOf(),
        listOf(),
    )

    private fun inventory(
        vararg projections: DocumentV2ProjectionInventory,
        alsoScanned: List<String> = listOf(),
    ) = DocumentV2Inventory(
        provenance,
        (projections.map { it.module } + alsoScanned).sorted(),
        projections.filter { it.members.isNotEmpty() }.sortedBy { it.module },
    )

    private fun DocumentV2Drift.kinds(): List<Pair<Kind, String>> =
        findings.map {
            it.kind to "${it.module} ${it.key ?: ""}".trim()
        }

    @Test
    fun `an unchanged build keeps every baseline member`() {
        val baseline = inventory(projection("aws-sdk-a", member(key("a")), member(operationKey("b"))))
        val drift = DocumentV2Drift.compare(baseline, baseline)
        drift.findings shouldBe listOf()
        drift.unchanged shouldBe mapOf("aws-sdk-a" to 2)
    }

    @Test
    fun `member changes`() {
        val list = DocumentV2PathStep(DocumentV2PathStep.Kind.LIST, ShapeId.from("ns#Docs"))
        val baseline =
            inventory(
                projection(
                    "aws-sdk-a",
                    member(key("kept")),
                    member(key("removed")),
                    member(key("retargeted"), listOf(list, document)),
                    member(key("lost")),
                ),
            )
        val current =
            inventory(
                projection(
                    "aws-sdk-a",
                    member(key("kept")),
                    member(key("retargeted"), listOf(list.copy(sparse = true), document)),
                    member(key("lost"), lane = DocumentV2Lane.V2_ONLY),
                    member(operationKey("new")),
                    service = "ns#Renamed",
                ),
            )
        val drift = DocumentV2Drift.compare(baseline, current)
        drift.kinds() shouldBe
            listOf(
                Kind.SERVICE_CHANGED to "aws-sdk-a",
                Kind.LOST_COMPATIBILITY to "aws-sdk-a member:ns#Owner\$lost",
                Kind.REMOVED to "aws-sdk-a member:ns#Owner\$removed",
                Kind.PATH_CHANGED to "aws-sdk-a member:ns#Owner\$retargeted",
                Kind.ADDED to "aws-sdk-a operation:ns#PutThing:input:new",
            )
        drift.failures.map { it.kind } shouldBe listOf(Kind.LOST_COMPATIBILITY, Kind.PATH_CHANGED)
        drift.findings(Kind.PATH_CHANGED).single().detail shouldContain "sparse list<document>"
        drift.findings(Kind.ADDED).single().detail shouldContain "will use DocumentV2 only"
        drift.unchanged shouldBe mapOf("aws-sdk-a" to 1)
    }

    @Test
    fun `a protocol change and added members without schema serde fail`() {
        val baseline = inventory(projection("aws-sdk-a", member(key("kept")), schemaSerde = false))
        val current =
            inventory(
                projection(
                    "aws-sdk-a",
                    member(key("kept")),
                    member(key("new"), lane = DocumentV2Lane.V2_ONLY),
                    protocol = AwsJson1_1Trait.ID,
                    schemaSerde = false,
                ),
            )
        val drift = DocumentV2Drift.compare(baseline, current)
        drift.kinds() shouldBe
            listOf(
                Kind.PROTOCOL_CHANGED to "aws-sdk-a",
                Kind.ADDED to "aws-sdk-a member:ns#Owner\$new",
                Kind.REQUIRES_SCHEMA_SERDE to "aws-sdk-a",
            )
        drift.findings(Kind.ADDED).single().detail shouldContain "; uses DocumentV2 only"
    }

    @Test
    fun `crate changes`() {
        val baseline =
            inventory(
                projection("aws-sdk-gone", member(key("a"))),
                projection("aws-sdk-emptied", member(key("b"))),
                alsoScanned = listOf("aws-sdk-grew"),
            )
        val current =
            inventory(
                projection("aws-sdk-grew", member(key("c"))),
                projection("aws-sdk-new", member(key("d")), schemaSerde = false),
                alsoScanned = listOf("aws-sdk-emptied"),
            )
        val drift = DocumentV2Drift.compare(baseline, current)
        drift.kinds() shouldBe
            listOf(
                Kind.REMOVED to "aws-sdk-emptied member:ns#Owner\$b",
                Kind.NOT_SCANNED to "aws-sdk-gone",
                Kind.ADDED to "aws-sdk-grew member:ns#Owner\$c",
                Kind.ADDED to "aws-sdk-new member:ns#Owner\$d",
                Kind.REQUIRES_SCHEMA_SERDE to "aws-sdk-new",
            )
        drift.findings(Kind.ADDED).map { it.detail.split("; ")[1] } shouldBe
            listOf("in a crate that had no documents at the baseline", "in a crate that the baseline didn't scan")
        drift.unchanged shouldBe mapOf()
    }

    @Test
    fun `the drift report lists failures first`() {
        val baseline = inventory(projection("aws-sdk-a", member(key("x"))))
        val current = inventory(projection("aws-sdk-a", member(key("x"), lane = DocumentV2Lane.V2_ONLY)))
        val report = DocumentV2Reports.drift(DocumentV2Drift.compare(baseline, current), baseline, current)
        report shouldContain "| Failures | 1 |"
        report shouldContain "## Failures\n\n| Crate | Member | Kind | Detail |\n|---|---|---|---|\n" +
            "| `aws-sdk-a` | `Owner\$x` | LOST_COMPATIBILITY |"
    }

    @Test
    fun `inventories are parsed strictly`() {
        val node = inventory(projection("aws-sdk-a", member(key("x")))).toNode()
        DocumentV2Inventory.fromNode(node) shouldBe inventory(projection("aws-sdk-a", member(key("x"))))
        assertThrows<ExpectationNotMetException> {
            DocumentV2Inventory.fromNode(node.toBuilder().withMember("extra", true).build())
        }
        assertThrows<ExpectationNotMetException> {
            DocumentV2Inventory.fromNode(node.toBuilder().withMember("schemaVersion", 2).build())
        }
        assertThrows<ExpectationNotMetException> {
            DocumentV2Inventory(null, listOf(), listOf()).validateAsBaseline()
        }
    }

    @Test
    fun `merge and diff commands`(
        @TempDir dir: Path,
    ) {
        fun write(
            name: String,
            node: Node,
        ): Path = dir.resolve(name).also { Files.writeString(it, DocumentV2InventoryJson.print(node)) }

        val withMembers = write("a.json", projection("aws-sdk-a", member(key("x"))).toNode())
        val empty = write("b.json", projection("aws-sdk-b").toNode())
        val modelFiles = Node.fromNodes(Node.objectNode().withMember("path", "a.json").withMember("sha256", "00"))

        fun sources(
            vararg projections: Pair<String, Path>,
            provenance: ObjectNode = this.provenance,
        ) = write(
            "sources.json",
            Node.objectNode()
                .withMember("provenance", provenance)
                .withMember(
                    "projections",
                    Node.fromNodes(
                        projections.map { (module, file) ->
                            Node.objectNode()
                                .withMember("module", module)
                                .withMember("inventory", file.toString())
                                .withMember("modelFiles", modelFiles)
                        },
                    ),
                ),
        )

        fun tool(vararg args: String): Pair<Int, String> {
            val out = ByteArrayOutputStream()
            val status = DocumentV2InventoryTool.run(args.toList(), PrintStream(out, true))
            return status to out.toString()
        }

        val merged = dir.resolve("out/inventory.json")
        val report = dir.resolve("out/inventory.md")
        val mergeArgs =
            arrayOf("merge", "--sources", sources("aws-sdk-a" to withMembers, "aws-sdk-b" to empty).toString())
        tool(*mergeArgs, "--out", merged.toString(), "--report", report.toString(), "--as-baseline").first shouldBe 0
        val inventory = DocumentV2Inventory.fromNode(Node.parse(Files.readString(merged)))
        inventory.scannedModules shouldBe listOf("aws-sdk-a", "aws-sdk-b")
        inventory.projections.map { it.module } shouldBe listOf("aws-sdk-a")
        inventory.provenance!!.expectObjectMember("modelFiles").members.keys.map { it.value } shouldBe
            listOf("aws-sdk-a")
        Files.readString(report) shouldContain "| Crates scanned | 2 |"

        // A baseline must say which release it came from.
        val untagged = sources("aws-sdk-a" to withMembers, provenance = Node.objectNode())
        tool("merge", "--sources", "$untagged", "--out", "$merged", "--report", "$report", "--as-baseline").let {
            it.first shouldBe 2
            it.second shouldContain "a baseline must record awsSdkRustTag and awsSdkRustCommit"
        }
        // Each inventory file must belong to its module.
        val mismatched = sources("aws-sdk-c" to withMembers)
        tool("merge", "--sources", "$mismatched", "--out", "$merged", "--report", "$report").let {
            it.first shouldBe 2
            it.second shouldContain "is the inventory of `aws-sdk-a`, not `aws-sdk-c`"
        }

        val drift = dir.resolve("drift.md")
        tool("diff", "--baseline", "$merged", "--current", "$merged", "--report", "$drift").first shouldBe 0
        val lost =
            write("lost.json", inventory(projection("aws-sdk-a", member(key("x"), lane = DocumentV2Lane.V2_ONLY))).toNode())
        tool("diff", "--baseline", "$merged", "--current", "$lost", "--report", "$drift").let {
            it.first shouldBe 1
            it.second shouldContain "LOST_COMPATIBILITY aws-sdk-a member:ns#Owner\$x"
        }
        Files.readString(drift) shouldContain "## Failures"
        tool("nonsense").first shouldBe 2
    }
}
