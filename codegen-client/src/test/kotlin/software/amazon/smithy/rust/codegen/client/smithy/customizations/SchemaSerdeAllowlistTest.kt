/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy.customizations

import io.kotest.matchers.shouldBe
import org.junit.jupiter.api.Test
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
    fun `disableSchemaSerde vetoes a decorator that requires schema serde`() {
        SchemaSerdeAllowlist.usesSchemaSerdeExclusively(context(notAllowlisted, requiresSchemaSerde = true, disableSchemaSerde = true)) shouldBe false
        SchemaSerdeAllowlist.usesSchemaSerdeExclusively(context(allowlisted, requiresSchemaSerde = true, disableSchemaSerde = true)) shouldBe false
    }
}
