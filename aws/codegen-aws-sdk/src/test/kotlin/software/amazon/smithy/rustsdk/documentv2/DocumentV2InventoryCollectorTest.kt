/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk.documentv2

import io.kotest.matchers.shouldBe
import org.junit.jupiter.api.Test
import software.amazon.smithy.build.MockManifest
import software.amazon.smithy.build.PluginContext
import software.amazon.smithy.model.Model
import software.amazon.smithy.model.node.Node
import software.amazon.smithy.model.node.ObjectNode
import software.amazon.smithy.model.shapes.ServiceShape
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.rust.codegen.client.smithy.ClientRustSettings
import software.amazon.smithy.rust.codegen.client.smithy.customize.ClientCodegenDecorator
import software.amazon.smithy.rust.codegen.core.smithy.traits.DocumentV2OnlyTrait
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import java.nio.file.Files
import java.nio.file.Paths

/**
 * Runs [DocumentV2InventoryPlugin] over small models that cover each kind of member that holds documents, and
 * compares the merged inventory and report with golden files in `src/test/resources/document-v2-inventory/`.
 *
 * To update the golden files after an intended change, run the test with `UPDATE_DOCUMENT_V2_GOLDEN=1` and review
 * the diff.
 */
class DocumentV2InventoryCollectorTest {
    companion object {
        private val schemaSerdeModel =
            """
            ${"$"}version: "2"
            namespace smithy.rust.codegen.test.schemaheaders

            use aws.protocols#restJson1

            @restJson1
            service DocService {
                version: "2024-01-01"
                operations: [PutThing, GetThing, StreamThing, Plain]
                errors: [ServiceError]
            }

            /// A document alias.
            document JsonValue

            list DocList { member: Document }

            @sparse
            map SparseDocMap { key: String, value: Document }

            map NestedDocs { key: String, value: DocList }

            @mixin
            structure DocMixin {
                mixed: Document
            }

            /// Used by more than one operation. Holds a document of its own, and one from its mixin.
            structure SharedShape with [DocMixin] {
                own: JsonValue
                name: String
            }

            union Choice {
                json: Document
                text: String
                jsonList: DocList
            }

            @error("server")
            structure ServiceError {
                info: Document
            }

            @error("client")
            structure ThingError {
                details: Document
            }

            @http(uri: "/thing", method: "POST")
            operation PutThing {
                input := {
                    payload: Document
                    alias: JsonValue
                    list: DocList
                    sparseMap: SparseDocMap
                    nested: NestedDocs
                    shared: SharedShape
                    @required
                    type: Document
                    name: String
                }
            }

            @readonly
            @http(uri: "/thing", method: "GET")
            operation GetThing {
                output := {
                    choice: Choice
                    shared: SharedShape
                }
                errors: [ThingError]
            }

            structure ChunkEvent {
                data: Document
            }

            @error("client")
            structure StreamError {
                details: Document
            }

            @streaming
            union ThingEvents {
                chunk: ChunkEvent
                oops: StreamError
            }

            @http(uri: "/stream", method: "POST")
            operation StreamThing {
                output := {
                    @httpPayload
                    events: ThingEvents
                }
            }

            @http(uri: "/plain", method: "POST")
            operation Plain {
                input := { name: String }
            }
            """.asSmithyModel(smithyVersion = "2")

        private val legacyModel =
            """
            ${"$"}version: "2"
            namespace com.example.legacy

            use aws.protocols#restJson1

            @restJson1
            service LegacyService {
                version: "2024-01-01"
                operations: [Echo]
            }

            union Doc {
                json: Document
            }

            @http(uri: "/echo", method: "POST")
            operation Echo {
                input := { doc: Document }
                output := { doc: Doc }
            }
            """.asSmithyModel(smithyVersion = "2")

        val provenance: ObjectNode =
            ObjectNode.builder()
                .withMember("awsSdkRustTag", "release-test")
                .withMember("awsSdkRustCommit", "0000000000000000000000000000000000000000")
                .build()

        private fun service(model: Model): ShapeId = model.serviceShapes.single().id

        fun collect(
            model: Model,
            module: String,
            vararg decorators: ClientCodegenDecorator,
        ): DocumentV2ProjectionInventory {
            val manifest = MockManifest()
            val settings =
                Node.objectNodeBuilder()
                    .withMember("service", service(model).toString())
                    .withMember("module", module)
                    .withMember("moduleVersion", "1.0.0")
                    .withMember("moduleDescription", "test")
                    .withMember("moduleAuthors", Node.fromStrings("test@example.com"))
                    .withMember("runtimeConfig", Node.objectNodeBuilder().withMember("relativePath", "../").build())
                    .build()
            val context = PluginContext.builder().model(model).fileManifest(manifest).settings(settings).build()
            DocumentV2InventoryPlugin().executeWithDecorator(context, *decorators)
            val text = manifest.expectFileString(DocumentV2InventoryPlugin.FILE_NAME)
            val inventory =
                DocumentV2ProjectionInventory.fromNode(
                    DocumentV2InventoryJson.parse(text, DocumentV2InventoryPlugin.FILE_NAME),
                )
            // The file is canonical.
            DocumentV2InventoryJson.print(inventory.toNode()) shouldBe text
            return inventory
        }

        /** The inventory of both golden models, merged as `aws/sdk` merges a build's projections. */
        fun goldenInventory(): DocumentV2Inventory =
            DocumentV2Inventory.merge(
                listOf(
                    collect(schemaSerdeModel, "aws-sdk-docservice"),
                    collect(legacyModel, "aws-sdk-legacy"),
                    collect(
                        "namespace com.example.empty\nuse aws.protocols#restJson1\n@restJson1\nservice Empty {}"
                            .asSmithyModel(),
                        "aws-sdk-empty",
                    ),
                ),
                provenance,
            )

        fun goldenFile(name: String): String =
            Files.readString(Paths.get(javaClass.getResource("/document-v2-inventory/$name")!!.toURI()))
    }

    private fun assertGolden(
        name: String,
        actual: String,
    ) {
        if (System.getenv("UPDATE_DOCUMENT_V2_GOLDEN") != null) {
            val path = Paths.get("src/test/resources/document-v2-inventory/$name")
            Files.createDirectories(path.parent)
            Files.writeString(path, actual)
            return
        }
        actual shouldBe goldenFile(name)
    }

    @Test
    fun `collects the golden inventory`() {
        val inventory = goldenInventory()
        assertGolden("inventory.json", DocumentV2InventoryJson.print(inventory.toNode()))
        assertGolden("inventory.md", DocumentV2Reports.inventory(inventory))
    }

    @Test
    fun `collection is deterministic`() {
        DocumentV2InventoryJson.print(goldenInventory().toNode()) shouldBe
            DocumentV2InventoryJson.print(goldenInventory().toNode())
    }

    @Test
    fun `the golden inventory reads back unchanged`() {
        val text = goldenFile("inventory.json")
        val inventory = DocumentV2Inventory.fromNode(DocumentV2InventoryJson.parse(text, "inventory.json"))
        DocumentV2InventoryJson.print(inventory.toNode()) shouldBe text
        inventory.validateAsBaseline()
    }

    @Test
    fun `members marked DocumentV2 only are recorded with their V2 API`() {
        val marked =
            listOf(
                ShapeId.from("smithy.rust.codegen.test.schemaheaders#ThingError\$details"),
                ShapeId.from("smithy.rust.codegen.test.schemaheaders#Choice\$jsonList"),
            )
        val decorator =
            object : ClientCodegenDecorator {
                override val name: String = "MarkDocumentV2Only"
                override val order: Byte = 0

                override fun classpathDiscoverable(): Boolean = false

                override fun transformModel(
                    service: ServiceShape,
                    model: Model,
                    settings: ClientRustSettings,
                ): Model = DocumentV2OnlyTrait.markMembers(model, marked)
            }
        val inventory = collect(schemaSerdeModel, "aws-sdk-docservice", decorator)
        val unmarked = collect(schemaSerdeModel, "aws-sdk-docservice")

        val error = inventory.member(DocumentV2MemberKey.ShapeMember(marked[0]))!!
        error.lane shouldBe DocumentV2Lane.V2_ONLY
        error.api shouldBe DocumentV2GeneratedApi("details", "Option<DocumentV2>")
        val variant = inventory.member(DocumentV2MemberKey.ShapeMember(marked[1]))!!
        variant.lane shouldBe DocumentV2Lane.V2_ONLY
        variant.api shouldBe DocumentV2GeneratedApi("JsonList", "Vec<DocumentV2>")

        // Only the marked members change. Their keys and fingerprints don't depend on the lane.
        inventory.members.map { it.key to it.fingerprint } shouldBe unmarked.members.map { it.key to it.fingerprint }
        inventory.members.filter { it.key.member() !in marked } shouldBe
            unmarked.members.filter { it.key.member() !in marked }
        inventory.operations shouldBe unmarked.operations
        val withMarks = DocumentV2Inventory.merge(listOf(inventory), provenance)
        val failure = runCatching { withMarks.validateAsBaseline() }.exceptionOrNull()!!
        failure.message!!.contains("ThingError\$details") shouldBe true
    }

    private fun DocumentV2MemberKey.member(): ShapeId? = (this as? DocumentV2MemberKey.ShapeMember)?.member
}
