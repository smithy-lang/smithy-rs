/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.core.smithy.generators

import io.kotest.matchers.shouldBe
import org.junit.jupiter.api.Test
import software.amazon.smithy.model.knowledge.NullableIndex
import software.amazon.smithy.model.shapes.StructureShape
import software.amazon.smithy.model.shapes.UnionShape
import software.amazon.smithy.rust.codegen.core.rustlang.render
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import software.amazon.smithy.rust.codegen.core.testutil.testSymbolProvider
import software.amazon.smithy.rust.codegen.core.util.lookup

internal class DocumentV2IndexTest {
    private val model =
        """
        namespace com.example

        structure Holder {
            payload: Document
            @required
            requiredPayload: Document
            list: DocumentList
            sparseList: SparseDocumentList
            map: DocumentMap
            nested: DocumentMapList
            build: Document
            type: Document
            data: Data
            dataList: DataList
            choice: Choice
            name: String
        }

        structure Data {
            body: Document
        }

        structure NoDocuments {
            data: Data
            choice: Choice
        }

        union Choice {
            doc: Document
            docs: DocumentList
            sparseDocs: SparseDocumentList
            documentMap: DocumentMap
            nestedDocuments: DocumentMapList
            data: Data
            nestedChoice: NestedChoice
            text: String
        }

        union NestedChoice {
            choice: Choice
            text: String
        }

        list DocumentList { member: Document }
        @sparse list SparseDocumentList { member: Document }
        map DocumentMap { key: String, value: Document }
        list DocumentMapList { member: DocumentMap }
        list DataList { member: Data }
        """.asSmithyModel(smithyVersion = "2.0")

    private val symbolProvider =
        testSymbolProvider(
            model,
            rustReservedWordConfig = StructureGeneratorTest.rustReservedWordConfig,
            nullabilityCheckMode = NullableIndex.CheckMode.CLIENT_CAREFUL,
        )
    private val index = DocumentV2Index.of(model)

    @Test
    fun `members holding documents through lists and maps get companions`() {
        val holder = model.lookup<StructureShape>("com.example#Holder")
        val companions = index.companions(holder, symbolProvider)

        companions.map { it.member.memberName } shouldBe
            listOf("payload", "requiredPayload", "list", "sparseList", "map", "nested", "build", "type")
        companions.associate { it.member.memberName to it.type.render() } shouldBe
            mapOf(
                "payload" to "::aws_smithy_types::DocumentV2",
                "requiredPayload" to "::aws_smithy_types::DocumentV2",
                "list" to "::std::vec::Vec::<::aws_smithy_types::DocumentV2>",
                "sparseList" to
                    "::std::vec::Vec::<::std::option::Option<::aws_smithy_types::DocumentV2>>",
                "map" to
                    "::std::collections::HashMap::<::std::string::String, ::aws_smithy_types::DocumentV2>",
                "nested" to
                    "::std::vec::Vec::<::std::collections::HashMap::<::std::string::String, " +
                    "::aws_smithy_types::DocumentV2>>",
                "build" to "::aws_smithy_types::DocumentV2",
                "type" to "::aws_smithy_types::DocumentV2",
            )
        index.hasCompanions(holder) shouldBe true
    }

    @Test
    fun `companion names follow the member's accessor names`() {
        val holder = model.lookup<StructureShape>("com.example#Holder")
        val companions = index.companions(holder, symbolProvider).associateBy { it.member.memberName }

        companions.getValue("requiredPayload").let {
            it.memberName shouldBe "required_payload"
            it.name shouldBe "required_payload_v2"
            it.setterName shouldBe "set_required_payload_v2"
            it.getterName shouldBe "get_required_payload_v2"
        }
        // `build` is renamed to `build_value`, but its setter stays `set_build`.
        companions.getValue("build").let {
            it.memberName shouldBe "build_value"
            it.name shouldBe "build_value_v2"
            it.setterName shouldBe "set_build_v2"
            it.getterName shouldBe "get_build_v2"
        }
        // `type` is a raw identifier, which the `_v2` name doesn't need.
        companions.getValue("type").let {
            it.memberName shouldBe "r##type"
            it.unescapedMemberName shouldBe "type"
            it.name shouldBe "type_v2"
            it.setterName shouldBe "set_type_v2"
        }
    }

    @Test
    fun `structure and union members don't get companions`() {
        val noDocuments = model.lookup<StructureShape>("com.example#NoDocuments")
        index.hasCompanions(noDocuments) shouldBe false
        index.companions(noDocuments, symbolProvider) shouldBe emptyList()

        val data = model.lookup<StructureShape>("com.example#Data")
        index.companions(data, symbolProvider).map { it.name } shouldBe listOf("body_v2")
    }

    @Test
    fun `union members holding documents get additive V2 variants`() {
        val choice = model.lookup<UnionShape>("com.example#Choice")
        val variants = index.unionVariants(choice, symbolProvider)

        variants.map { it.member.memberName } shouldBe
            listOf("doc", "docs", "documentMap", "nestedDocuments", "sparseDocs")
        variants.associate { it.member.memberName to it.variantName } shouldBe
            mapOf(
                "doc" to "DocV2",
                "docs" to "DocsV2",
                "documentMap" to "DocumentMapV2",
                "nestedDocuments" to "NestedDocumentsV2",
                "sparseDocs" to "SparseDocsV2",
            )
        variants.associate { it.member.memberName to it.accessorName } shouldBe
            mapOf(
                "doc" to "doc_v2",
                "docs" to "docs_v2",
                "documentMap" to "document_map_v2",
                "nestedDocuments" to "nested_documents_v2",
                "sparseDocs" to "sparse_docs_v2",
            )
        variants.associate { it.member.memberName to it.type.render() } shouldBe
            mapOf(
                "doc" to "::aws_smithy_types::DocumentV2",
                "docs" to "::std::vec::Vec::<::aws_smithy_types::DocumentV2>",
                "documentMap" to
                    "::std::collections::HashMap::<::std::string::String, ::aws_smithy_types::DocumentV2>",
                "nestedDocuments" to
                    "::std::vec::Vec::<::std::collections::HashMap::<::std::string::String, " +
                    "::aws_smithy_types::DocumentV2>>",
                "sparseDocs" to
                    "::std::vec::Vec::<::std::option::Option<::aws_smithy_types::DocumentV2>>",
            )
    }

    @Test
    fun `union traversal stops at structure and union boundaries`() {
        val choice = model.lookup<UnionShape>("com.example#Choice")
        index.unionVariants(choice, symbolProvider).map { it.member.memberName } shouldBe
            listOf("doc", "docs", "documentMap", "nestedDocuments", "sparseDocs")

        val nestedChoice = model.lookup<UnionShape>("com.example#NestedChoice")
        index.unionVariants(nestedChoice, symbolProvider) shouldBe emptyList()
    }

    @Test
    fun `reachability finds affected unions through structures, lists, and other unions`() {
        val nestedChoice = model.lookup<UnionShape>("com.example#NestedChoice")
        index.hasUnionVariants(model.lookup<UnionShape>("com.example#Choice"), symbolProvider) shouldBe true
        index.hasUnionVariants(nestedChoice, symbolProvider) shouldBe false

        // `NestedChoice` reaches `Choice` through its own member, and `Holder` through a structure member.
        index.reachesUnionVariants(nestedChoice, symbolProvider) shouldBe true
        index.reachesUnionVariants(model.lookup<StructureShape>("com.example#Holder"), symbolProvider) shouldBe true
        index.reachesUnionVariants(model.lookup<StructureShape>("com.example#NoDocuments"), symbolProvider) shouldBe
            true
        // A structure with only direct documents has companions but no affected union.
        index.reachesUnionVariants(model.lookup<StructureShape>("com.example#Data"), symbolProvider) shouldBe false
    }

    @Test
    fun `a union member whose variant name is taken keeps only its original variant`() {
        val model =
            """
            namespace com.example
            union Choice {
                doc: Document
                docV2: String
                other: Document
            }
            """.asSmithyModel()
        val choice = model.lookup<UnionShape>("com.example#Choice")
        val symbolProvider = testSymbolProvider(model)
        val index = DocumentV2Index.of(model)

        index.unionVariants(choice, symbolProvider).map { it.variantName } shouldBe listOf("OtherV2")
        index.unionVariantCollisions(choice, symbolProvider) shouldBe
            listOf(DocumentV2NameCollision(choice.getMember("doc").get(), "DocV2", choice.getMember("docV2").get()))
        index.hasUnionVariants(choice, symbolProvider) shouldBe true
    }

    @Test
    fun `a union whose only variant name is taken has no V2 variants to reach`() {
        val model =
            """
            namespace com.example
            structure Holder {
                choice: Choice
            }
            union Choice {
                doc: Document
                docV2: String
            }
            """.asSmithyModel()
        val choice = model.lookup<UnionShape>("com.example#Choice")
        val symbolProvider = testSymbolProvider(model)
        val index = DocumentV2Index.of(model)

        index.unionVariants(choice, symbolProvider) shouldBe emptyList()
        index.unionVariantCollisions(choice, symbolProvider).map { it.member.memberName } shouldBe listOf("doc")
        index.hasUnionVariants(choice, symbolProvider) shouldBe false
        index.reachesUnionVariants(model.lookup<StructureShape>("com.example#Holder"), symbolProvider) shouldBe false
    }

    @Test
    fun `a member whose companion name is taken doesn't get a companion`() {
        val model =
            """
            namespace com.example
            structure Holder {
                payload: Document
                payloadV2: String
                other: Document
            }
            """.asSmithyModel()
        val holder = model.lookup<StructureShape>("com.example#Holder")
        val symbolProvider = testSymbolProvider(model)
        val index = DocumentV2Index.of(model)

        index.companions(holder, symbolProvider).map { it.name } shouldBe listOf("other_v2")
        index.companionCollisions(holder, symbolProvider) shouldBe
            listOf(
                DocumentV2NameCollision(holder.getMember("payload").get(), "payload_v2", holder.getMember("payloadV2").get()),
            )
        // `hasCompanions` only looks at the model.
        index.hasCompanions(holder) shouldBe true
    }

    @Test
    fun `a member whose companion setter name is taken doesn't get a companion`() {
        val model =
            """
            namespace com.example
            structure Holder {
                payload: Document
                @documentation("Its setter is `set_set_payload_v2`, but its value method is `set_payload_v2`.")
                setPayloadV2: String
            }
            """.asSmithyModel()
        val holder = model.lookup<StructureShape>("com.example#Holder")
        val symbolProvider = testSymbolProvider(model)
        val index = DocumentV2Index.of(model)

        index.companions(holder, symbolProvider) shouldBe emptyList()
        index.companionCollisions(holder, symbolProvider).map { it.name to it.owner.memberName } shouldBe
            listOf("set_payload_v2" to "setPayloadV2")
    }
}
