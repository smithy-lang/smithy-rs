/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk.documentv2

import software.amazon.smithy.model.Model
import software.amazon.smithy.model.knowledge.OperationIndex
import software.amazon.smithy.model.knowledge.TopDownIndex
import software.amazon.smithy.model.shapes.DocumentShape
import software.amazon.smithy.model.shapes.ListShape
import software.amazon.smithy.model.shapes.MapShape
import software.amazon.smithy.model.shapes.MemberShape
import software.amazon.smithy.model.shapes.SetShape
import software.amazon.smithy.model.shapes.Shape
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.model.shapes.StructureShape
import software.amazon.smithy.model.shapes.UnionShape
import software.amazon.smithy.model.traits.ErrorTrait
import software.amazon.smithy.model.traits.SparseTrait
import software.amazon.smithy.rust.codegen.client.smithy.ClientCodegenContext
import software.amazon.smithy.rust.codegen.client.smithy.customizations.SchemaSerdeAllowlist
import software.amazon.smithy.rust.codegen.core.rustlang.RustType
import software.amazon.smithy.rust.codegen.core.rustlang.render
import software.amazon.smithy.rust.codegen.core.rustlang.stripOuter
import software.amazon.smithy.rust.codegen.core.smithy.DirectedWalker
import software.amazon.smithy.rust.codegen.core.smithy.RustSymbolProvider
import software.amazon.smithy.rust.codegen.core.smithy.generators.DocumentV2Index
import software.amazon.smithy.rust.codegen.core.smithy.rustType
import software.amazon.smithy.rust.codegen.core.smithy.traits.SyntheticInputTrait
import software.amazon.smithy.rust.codegen.core.smithy.traits.SyntheticOutputTrait
import software.amazon.smithy.rust.codegen.core.util.getTrait
import software.amazon.smithy.rust.codegen.core.util.hasTrait
import software.amazon.smithy.rust.codegen.core.util.inputShape
import software.amazon.smithy.rust.codegen.core.util.isEventStream
import software.amazon.smithy.rust.codegen.core.util.outputShape

/**
 * Collects the [DocumentV2ProjectionInventory] of one client from the context it's generated from, so the model has
 * every transform applied: mixins flattened, service errors copied to operations, operations normalized, event
 * streams normalized, and every decorator's transform.
 *
 * Members are classified by [DocumentV2Index]. The generated API is recorded as the client generates it: clients
 * without schema serde have no `DocumentV2` companions or additive union variants.
 */
object DocumentV2InventoryCollector {
    fun collect(codegenContext: ClientCodegenContext): DocumentV2ProjectionInventory {
        val model = codegenContext.model
        val service = codegenContext.serviceShape
        val symbolProvider = codegenContext.symbolProvider
        val schemaSerde = SchemaSerdeAllowlist.usesSchemaSerdeExclusively(codegenContext)
        val index = DocumentV2Index.of(model)
        val walker = DirectedWalker(model)
        val closure = walker.walkShapes(service)
        val aggregates = closure.filter { it is StructureShape || it is UnionShape }.sortedBy { it.id }

        val eventStructures =
            closure.filter { it is UnionShape && it.isEventStream() }
                .flatMap { union -> union.members().map { it.target } }
                .toSet()

        val members = mutableListOf<DocumentV2MemberEntry>()
        val keysByOwner = mutableMapOf<ShapeId, List<DocumentV2MemberKey>>()
        for (aggregate in aggregates) {
            val direct = index.directDocumentMembers(aggregate)
            if (direct.isEmpty()) continue
            val apis = generatedApis(aggregate, direct, index, symbolProvider, schemaSerde)
            val entries =
                direct.map { member ->
                    DocumentV2MemberEntry(
                        key = key(member, aggregate),
                        owner = aggregate.id,
                        originalOwner =
                            aggregate.getTrait<SyntheticInputTrait>()?.originalId
                                ?: aggregate.getTrait<SyntheticOutputTrait>()?.originalId,
                        ownerRole =
                            when {
                                aggregate.hasTrait<SyntheticInputTrait>() -> DocumentV2MemberEntry.OwnerRole.INPUT
                                aggregate.hasTrait<SyntheticOutputTrait>() -> DocumentV2MemberEntry.OwnerRole.OUTPUT
                                aggregate.hasTrait<ErrorTrait>() -> DocumentV2MemberEntry.OwnerRole.ERROR
                                aggregate.id in eventStructures -> DocumentV2MemberEntry.OwnerRole.EVENT
                                else -> DocumentV2MemberEntry.OwnerRole.TYPE
                            },
                        fingerprint = fingerprint(member, model),
                        lane = if (index.isV2Only(member)) DocumentV2Lane.V2_ONLY else DocumentV2Lane.SIDE_BY_SIDE,
                        api = apis.getValue(member.id),
                    )
                }
            members += entries
            keysByOwner[aggregate.id] = entries.map { it.key }
        }

        val duplicateKeys = members.groupBy { it.key }.filterValues { it.size > 1 }.keys
        check(duplicateKeys.isEmpty()) { "`${service.id}` has more than one member with key $duplicateKeys" }

        return DocumentV2ProjectionInventory(
            module = codegenContext.settings.moduleName,
            service = service.id,
            protocol = codegenContext.protocol,
            schemaSerde = schemaSerde,
            members = members.sortedBy { it.key },
            operations = if (members.isEmpty()) listOf() else operations(model, service.id, walker, keysByOwner),
            shapes =
                aggregates
                    .filter { !it.hasTrait<SyntheticInputTrait>() && !it.hasTrait<SyntheticOutputTrait>() }
                    .filter { aggregate -> walker.walkShapes(aggregate).any { it.id in keysByOwner } }
                    .map { it.id },
        )
    }

    /**
     * Returns the stable identity of [member], a member of [container]. Members of normalized operation inputs and
     * outputs are identified by the operation, because the normalized shape IDs are internal to code generation.
     */
    fun key(
        member: MemberShape,
        container: Shape,
    ): DocumentV2MemberKey {
        check(member.container == container.id) { "`${member.id}` isn't a member of `${container.id}`" }
        container.getTrait<SyntheticInputTrait>()?.also {
            return DocumentV2MemberKey.OperationMember(it.operation, DocumentV2OperationRole.INPUT, member.memberName)
        }
        container.getTrait<SyntheticOutputTrait>()?.also {
            return DocumentV2MemberKey.OperationMember(it.operation, DocumentV2OperationRole.OUTPUT, member.memberName)
        }
        return DocumentV2MemberKey.ShapeMember(member.id)
    }

    /** Returns the [DocumentV2Fingerprint] of [member], which must hold documents directly. */
    fun fingerprint(
        member: MemberShape,
        model: Model,
    ): DocumentV2Fingerprint {
        val ownerKind =
            when (model.expectShape(member.container)) {
                is StructureShape -> DocumentV2Fingerprint.OwnerKind.STRUCTURE
                is UnionShape -> DocumentV2Fingerprint.OwnerKind.UNION
                else -> throw IllegalArgumentException("`${member.id}` isn't a structure or union member")
            }
        val path = mutableListOf<DocumentV2PathStep>()
        var shape = model.expectShape(member.target)
        while (true) {
            shape =
                when (shape) {
                    is DocumentShape -> {
                        path += DocumentV2PathStep(DocumentV2PathStep.Kind.DOCUMENT, shape.id)
                        break
                    }
                    // `SetShape` extends `ListShape`, so it comes first.
                    is SetShape -> {
                        path += DocumentV2PathStep(DocumentV2PathStep.Kind.SET, shape.id)
                        model.expectShape(shape.member.target)
                    }

                    is ListShape -> {
                        path += DocumentV2PathStep(DocumentV2PathStep.Kind.LIST, shape.id, shape.hasTrait<SparseTrait>())
                        model.expectShape(shape.member.target)
                    }

                    is MapShape -> {
                        path +=
                            DocumentV2PathStep(
                                DocumentV2PathStep.Kind.MAP,
                                shape.id,
                                shape.hasTrait<SparseTrait>(),
                                key = shape.key.target,
                            )
                        model.expectShape(shape.value.target)
                    }

                    else -> throw IllegalArgumentException("`${member.id}` doesn't hold documents directly")
                }
        }
        return DocumentV2Fingerprint(ownerKind, path)
    }

    private fun generatedApis(
        aggregate: Shape,
        members: List<MemberShape>,
        index: DocumentV2Index,
        symbolProvider: RustSymbolProvider,
        schemaSerde: Boolean,
    ): Map<ShapeId, DocumentV2GeneratedApi> =
        when (aggregate) {
            is StructureShape -> {
                val companions =
                    if (schemaSerde) index.companions(aggregate, symbolProvider).associateBy { it.member.id } else mapOf()
                members.associate { member ->
                    val companion = companions[member.id]
                    member.id to
                        DocumentV2GeneratedApi(
                            name = symbolProvider.toMemberName(member).unescaped(),
                            type = symbolProvider.toSymbol(member).rustType().display(),
                            v2 =
                                companion?.let {
                                    DocumentV2GeneratedApi.Additive(
                                        name = it.name,
                                        type = it.type.display(),
                                        setter = it.setterName,
                                        getter = it.getterName,
                                    )
                                },
                        )
                }
            }

            is UnionShape -> {
                val variants =
                    if (schemaSerde) {
                        index.unionVariants(aggregate, symbolProvider).associateBy { it.member.id }
                    } else {
                        mapOf()
                    }
                members.associate { member ->
                    val variant = variants[member.id]
                    member.id to
                        DocumentV2GeneratedApi(
                            name = symbolProvider.toMemberName(member).unescaped(),
                            type =
                                symbolProvider.toSymbol(member).rustType().stripOuter<RustType.Option>().display(),
                            v2 =
                                variant?.let {
                                    DocumentV2GeneratedApi.Additive(
                                        name = it.variantName,
                                        type = it.type.display(),
                                        accessor = it.accessorName,
                                    )
                                },
                        )
                }
            }

            else -> throw IllegalArgumentException("`${aggregate.id}` isn't a structure or union")
        }

    private fun operations(
        model: Model,
        service: ShapeId,
        walker: DirectedWalker,
        keysByOwner: Map<ShapeId, List<DocumentV2MemberKey>>,
    ): List<DocumentV2OperationEntry> {
        val operationIndex = OperationIndex.of(model)

        fun uses(shapes: Collection<Shape>): List<DocumentV2MemberKey> =
            shapes.flatMap { keysByOwner[it.id].orEmpty() }.distinct().sorted()

        fun isEventStream(shape: Shape): Boolean = shape is UnionShape && shape.isEventStream()

        fun withoutEventStreams(root: Shape): Set<Shape> =
            walker.walkShapes(root) { rel -> !rel.neighborShape.map(::isEventStream).orElse(false) }

        fun events(root: StructureShape): Set<Shape> =
            root.members().map { model.expectShape(it.target) }.filter(::isEventStream)
                .flatMap { walker.walkShapes(it) }.toSet()

        return TopDownIndex.of(model).getContainedOperations(service).sortedBy { it.id }.mapNotNull { operation ->
            val input = operation.inputShape(model)
            val output = operation.outputShape(model)
            val errors = operationIndex.getErrors(service, operation.id).distinct().flatMap { walker.walkShapes(it) }
            val uses =
                mapOf(
                    DocumentV2UseRole.INPUT to uses(withoutEventStreams(input)),
                    DocumentV2UseRole.OUTPUT to uses(withoutEventStreams(output)),
                    DocumentV2UseRole.ERRORS to uses(errors),
                    DocumentV2UseRole.INPUT_EVENTS to uses(events(input)),
                    DocumentV2UseRole.OUTPUT_EVENTS to uses(events(output)),
                ).filterValues { it.isNotEmpty() }
            uses.takeIf { it.isNotEmpty() }?.let { DocumentV2OperationEntry(operation.id, it) }
        }
    }

    /** The type as written in source, such as `Option<Vec<Document>>`. */
    private fun RustType.display(): String = render(fullyQualified = false).replace("::<", "<")

    /** `r##type`, as symbol providers escape raw identifiers for writer templates, becomes `r#type`. */
    private fun String.unescaped(): String = if (startsWith("r##")) "r#${removePrefix("r##")}" else this
}
