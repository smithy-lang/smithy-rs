/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy.customizations

import io.kotest.assertions.throwables.shouldThrow
import io.kotest.matchers.shouldBe
import io.kotest.matchers.string.shouldContain
import org.junit.jupiter.api.Test
import software.amazon.smithy.codegen.core.CodegenException
import software.amazon.smithy.model.Model
import software.amazon.smithy.rust.codegen.client.smithy.ClientCodegenConfig
import software.amazon.smithy.rust.codegen.client.smithy.customize.ClientCodegenDecorator
import software.amazon.smithy.rust.codegen.client.smithy.customize.CombinedClientCodegenDecorator
import software.amazon.smithy.rust.codegen.client.testutil.testClientCodegenContext
import software.amazon.smithy.rust.codegen.client.testutil.testClientRustSettings
import software.amazon.smithy.rust.codegen.client.testutil.testSchemaSerdeDecorator
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel

/**
 * How [SchemaSerdeAllowlist.usesSchemaSerdeExclusively] combines the `disableSchemaSerde` setting, the decorators'
 * [ClientCodegenDecorator.requiresSchemaSerde] and [ClientCodegenDecorator.requiresLegacySerde] answers and the
 * built-in allowlist.
 */
class SchemaSerdeAllowlistTest {
    /** The test context's default `test#Service` on `test#Protocol`: the allowlist knows neither. */
    private val notAllowlisted = "namespace empty".asSmithyModel()

    /** The dedicated test namespace that is always allowlisted. */
    private val allowlisted =
        """
        namespace smithy.rust.codegen.test.schemaheaders
        service Service { version: "1" }
        """.asSmithyModel()

    private fun context(
        model: Model,
        requiresSchemaSerde: Boolean = false,
        requiresLegacySerde: Boolean = false,
        disableSchemaSerde: Boolean = false,
    ) = testClientCodegenContext(
        model,
        settings = testClientRustSettings(codegenConfig = ClientCodegenConfig(disableSchemaSerde = disableSchemaSerde)),
        rootDecorator =
            CombinedClientCodegenDecorator(
                listOf(testSchemaSerdeDecorator("Answering", requiresSchemaSerde, requiresLegacySerde)),
            ),
    )

    @Test
    fun `a decorator that requires nothing defers to the allowlist`() {
        SchemaSerdeAllowlist.usesSchemaSerdeExclusively(context(notAllowlisted)) shouldBe false
        SchemaSerdeAllowlist.usesSchemaSerdeExclusively(context(allowlisted)) shouldBe true
    }

    @Test
    fun `requiring schema serde opts a service in that the allowlist does not know`() {
        SchemaSerdeAllowlist.usesSchemaSerdeExclusively(context(notAllowlisted, requiresSchemaSerde = true)) shouldBe true
    }

    @Test
    fun `requiring legacy serde opts an allowlisted service out`() {
        SchemaSerdeAllowlist.usesSchemaSerdeExclusively(context(allowlisted, requiresLegacySerde = true)) shouldBe false
    }

    @Test
    fun `disableSchemaSerde fails codegen for a service a decorator requires on schema serde`() {
        for (model in listOf(notAllowlisted, allowlisted)) {
            val exception =
                shouldThrow<CodegenException> {
                    SchemaSerdeAllowlist.usesSchemaSerdeExclusively(
                        context(model, requiresSchemaSerde = true, disableSchemaSerde = true),
                    )
                }
            exception.message!! shouldContain "disableSchemaSerde"
        }
    }

    @Test
    fun `disableSchemaSerde still turns schema serde off when no decorator requires it`() {
        SchemaSerdeAllowlist.usesSchemaSerdeExclusively(context(allowlisted, disableSchemaSerde = true)) shouldBe false
    }
}
