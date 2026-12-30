/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk.ocsbenchmark

import software.amazon.smithy.model.Model
import software.amazon.smithy.model.node.Node
import software.amazon.smithy.model.node.ObjectNode
import software.amazon.smithy.model.shapes.MemberShape
import software.amazon.smithy.model.shapes.OperationShape
import software.amazon.smithy.model.shapes.ShapeType
import software.amazon.smithy.model.shapes.StructureShape
import software.amazon.smithy.model.traits.EnumTrait
import software.amazon.smithy.model.traits.HttpLabelTrait
import software.amazon.smithy.model.traits.RequiredTrait

/** Build the smallest valid input for a response case from URI labels and required members. */
internal object MinimalInput {
    private const val MAX_DEPTH = 8
    private const val PLACEHOLDER_EPOCH_SECONDS = 1_700_000_000L

    fun forOperation(
        model: Model,
        operation: OperationShape,
    ): ObjectNode = forStructure(model, model.expectShape(operation.inputShape, StructureShape::class.java), 0)

    private fun forStructure(
        model: Model,
        structure: StructureShape,
        depth: Int,
    ): ObjectNode {
        val builder = Node.objectNodeBuilder()
        for (member in structure.members()) {
            if (member.hasTrait(RequiredTrait::class.java) || member.hasTrait(HttpLabelTrait::class.java)) {
                builder.withMember(member.memberName, placeholder(model, member, depth + 1))
            }
        }
        return builder.build()
    }

    @Suppress("DEPRECATION")
    private fun placeholder(
        model: Model,
        member: MemberShape,
        depth: Int,
    ): Node {
        if (depth > MAX_DEPTH) {
            return Node.objectNode()
        }
        val target = model.expectShape(member.target)
        return when (target.type) {
            ShapeType.BLOB -> Node.from("")
            ShapeType.BOOLEAN -> Node.from(true)
            ShapeType.STRING ->
                target.getTrait(EnumTrait::class.java)
                    .map { Node.from(it.values.first().value) as Node }
                    .orElseGet { Node.from("test-" + member.memberName.lowercase()) }
            ShapeType.ENUM -> Node.from(target.asEnumShape().get().enumValues.values.first())
            ShapeType.INT_ENUM -> Node.from(target.asIntEnumShape().get().enumValues.values.first())
            ShapeType.BYTE, ShapeType.SHORT, ShapeType.INTEGER, ShapeType.LONG, ShapeType.FLOAT, ShapeType.DOUBLE,
            ShapeType.BIG_INTEGER, ShapeType.BIG_DECIMAL,
            -> Node.from(1)
            ShapeType.TIMESTAMP -> Node.from(PLACEHOLDER_EPOCH_SECONDS)
            ShapeType.DOCUMENT -> Node.objectNode()
            ShapeType.LIST, ShapeType.SET -> Node.arrayNode()
            ShapeType.MAP -> Node.objectNode()
            ShapeType.STRUCTURE -> forStructure(model, target.asStructureShape().get(), depth)
            ShapeType.UNION -> {
                val first = target.asUnionShape().get().members().first()
                Node.objectNodeBuilder().withMember(first.memberName, placeholder(model, first, depth + 1)).build()
            }
            else -> throw IllegalArgumentException("cannot make a placeholder for ${member.id} targeting ${target.type}")
        }
    }
}
