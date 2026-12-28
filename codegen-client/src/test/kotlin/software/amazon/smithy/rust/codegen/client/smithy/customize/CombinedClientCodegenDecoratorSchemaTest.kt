/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy.customize

import io.kotest.assertions.throwables.shouldThrow
import io.kotest.matchers.shouldBe
import io.kotest.matchers.string.shouldContain
import org.junit.jupiter.api.Test
import software.amazon.smithy.codegen.core.CodegenException
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.rust.codegen.client.testutil.testClientCodegenContext
import software.amazon.smithy.rust.codegen.client.testutil.testSchemaSerdeDecorator

/**
 * How [CombinedClientCodegenDecorator] folds the schema-serde answers of several decorators.
 */
class CombinedClientCodegenDecoratorSchemaTest {
    private val context = testClientCodegenContext()

    private fun decorator(
        name: String,
        requiresSchemaSerde: Boolean = false,
        requiresLegacySerde: Boolean = false,
        traits: Set<ShapeId> = emptySet(),
    ) = testSchemaSerdeDecorator(name, requiresSchemaSerde, requiresLegacySerde, traits)

    private fun combined(vararg decorators: ClientCodegenDecorator) =
        CombinedClientCodegenDecorator(decorators.toList())

    @Test
    fun `the defaults require nothing and retain nothing extra`() {
        val plain =
            object : ClientCodegenDecorator {
                override val name: String = "Plain"
                override val order: Byte = 0
            }
        plain.requiresSchemaSerde(context) shouldBe false
        plain.schemaTraits(context) shouldBe emptySet()
        combined(plain).requiresSchemaSerde(context) shouldBe false
        combined(plain).schemaTraits(context) shouldBe emptySet()
        combined().requiresSchemaSerde(context) shouldBe false
    }

    @Test
    fun `one decorator requiring schema serde is enough`() {
        combined(decorator("Requiring", requiresSchemaSerde = true), decorator("Silent")).requiresSchemaSerde(context) shouldBe true
        combined(decorator("Silent"), decorator("Requiring", requiresSchemaSerde = true)).requiresSchemaSerde(context) shouldBe true
    }

    @Test
    fun `requiring schema serde and legacy serde at once is a codegen error naming both`() {
        val exception =
            shouldThrow<CodegenException> {
                combined(
                    decorator("Schema", requiresSchemaSerde = true),
                    decorator("Silent"),
                    decorator("Legacy", requiresLegacySerde = true),
                ).requiresSchemaSerde(context)
            }
        exception.message!! shouldContain "`Schema`"
        exception.message!! shouldContain "`Legacy`"
        exception.message!! shouldContain context.serviceShape.id.toString()
    }

    @Test
    fun `a decorator requiring legacy serde alone is not a conflict`() {
        combined(decorator("Legacy", requiresLegacySerde = true), decorator("Silent")).requiresSchemaSerde(context) shouldBe false
    }

    @Test
    fun `schema traits are the union of every decorator's traits`() {
        val a = ShapeId.from("test#a")
        val b = ShapeId.from("test#b")
        val c = ShapeId.from("test#c")
        combined(
            decorator("First", traits = setOf(a, b)),
            decorator("Second"),
            decorator("Third", traits = setOf(b, c)),
        ).schemaTraits(context) shouldBe setOf(a, b, c)
    }
}
