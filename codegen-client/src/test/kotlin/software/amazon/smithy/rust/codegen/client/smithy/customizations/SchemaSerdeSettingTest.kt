/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy.customizations

import io.kotest.matchers.shouldBe
import org.junit.jupiter.api.Test
import software.amazon.smithy.model.Model
import software.amazon.smithy.model.node.ObjectNode
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.protocol.traits.Rpcv2CborTrait
import software.amazon.smithy.rust.codegen.client.smithy.ClientCodegenConfig
import software.amazon.smithy.rust.codegen.client.smithy.ClientCodegenContext
import software.amazon.smithy.rust.codegen.client.smithy.customize.ClientCodegenDecorator
import software.amazon.smithy.rust.codegen.client.smithy.customize.CombinedClientCodegenDecorator
import software.amazon.smithy.rust.codegen.client.smithy.customize.ConditionalDecorator
import software.amazon.smithy.rust.codegen.client.testutil.clientIntegrationTest
import software.amazon.smithy.rust.codegen.client.testutil.testClientCodegenContext
import software.amazon.smithy.rust.codegen.client.testutil.testClientRustSettings
import software.amazon.smithy.rust.codegen.core.testutil.ClientAdditionalSettings
import software.amazon.smithy.rust.codegen.core.testutil.IntegrationTestParams
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import java.nio.file.Path

/**
 * Tests the two ways a single client opts out of schema-based serde even when its protocol is
 * enabled in [SchemaSerdeAllowlist]: the `disableSchemaSerde` codegen setting, and a decorator
 * that overrides [ClientCodegenDecorator.requiresLegacySerde].
 *
 * The models live in the dedicated schema-serde test namespace, so they are on the allowlist
 * independently of production rollout state. That is what makes the opt-out cases meaningful:
 * the opt-out has to turn schema serde *off* for a service that would otherwise use it. (The
 * previous `com.example` namespace was never allowlisted, so the opt-out case passed trivially
 * and the "enabled" case was skipped.)
 */
class SchemaSerdeSettingTest {
    private val model =
        """
        namespace smithy.rust.codegen.test.schemaheaders
        use aws.protocols#awsJson1_0

        @awsJson1_0
        service TestService {
            operations: [TestOp],
            version: "1"
        }

        @optionalAuth
        operation TestOp {
            input: TestInput,
            output: TestOutput,
        }
        structure TestInput { foo: String }
        structure TestOutput { bar: String }
        """.asSmithyModel()

    /**
     * rpcv2Cbor is the protocol whose promotion to schema serde broke decorators that customize
     * the legacy CBOR serializers and parsers, which is what `requiresLegacySerde` exists for.
     */
    private val cborModel =
        """
        namespace smithy.rust.codegen.test.schemaheaders
        use smithy.protocols#rpcv2Cbor

        @rpcv2Cbor
        service TestService {
            operations: [TestOp],
            version: "1"
        }

        operation TestOp {
            input: TestInput,
            output: TestOutput,
        }
        structure TestInput { foo: String }
        structure TestOutput { bar: String }
        """.asSmithyModel()

    private class LegacySerdeDecorator(private val required: Boolean) : ClientCodegenDecorator {
        override val name: String = "LegacySerdeDecorator($required)"
        override val order: Byte = 0

        override fun requiresLegacySerde(codegenContext: ClientCodegenContext): Boolean = required
    }

    /** Fails the test if the gate asks it, to prove that the gate didn't need to. */
    private class UnaskedDecorator : ClientCodegenDecorator {
        override val name: String = "UnaskedDecorator"
        override val order: Byte = 0

        override fun requiresLegacySerde(codegenContext: ClientCodegenContext): Boolean =
            error("requiresLegacySerde should not be called when the answer can't change the result")
    }

    /** A codegen context for evaluating the gate directly, without generating a crate. */
    private fun gateContext(
        testModel: Model = cborModel,
        protocol: ShapeId = Rpcv2CborTrait.ID,
        disableSchemaSerde: Boolean = false,
        decorators: List<ClientCodegenDecorator> = listOf(),
    ): ClientCodegenContext =
        testClientCodegenContext(
            testModel,
            settings =
                testClientRustSettings(
                    codegenConfig = ClientCodegenConfig(disableSchemaSerde = disableSchemaSerde),
                ),
            rootDecorator = CombinedClientCodegenDecorator(decorators),
        ).copy(protocol = protocol)

    /** Concatenation of every generated `.rs` file, for coarse presence/absence assertions. */
    private fun generatedSources(testDir: Path): String =
        testDir.resolve("src").toFile().walkTopDown()
            .filter { it.isFile && it.extension == "rs" }
            .joinToString("\n") { it.readText() }

    private fun generate(
        testModel: Model = model,
        disableSchemaSerde: Boolean? = null,
        decorators: List<ClientCodegenDecorator> = listOf(),
        expectSchemaSerde: Boolean,
    ): Path =
        clientIntegrationTest(
            testModel,
            params =
                IntegrationTestParams(
                    cargoCommand = "cargo check",
                    // `CoreAdditionalSettings.toObjectNode` reduces over its settings, so an empty
                    // builder is not a valid "leave everything at its default" value.
                    additionalSettings =
                        disableSchemaSerde?.let {
                            ClientAdditionalSettings.builder()
                                .disableSchemaSerde(it)
                                .build()
                                .toObjectNode()
                        } ?: ObjectNode.builder().build(),
                ),
            additionalDecorators = decorators,
        ) { context, _ ->
            check(SchemaSerdeAllowlist.usesSchemaSerdeExclusively(context) == expectSchemaSerde) {
                "expected usesSchemaSerdeExclusively == $expectSchemaSerde for this fixture"
            }
        }

    private fun assertSchemaSerde(testDir: Path) {
        val sources = generatedSources(testDir)
        assert(sources.contains("pub const SCHEMA:")) {
            "Expected generated shapes to carry a `SCHEMA` constant when schema serde is enabled."
        }
        assert(sources.contains("pub fn protocol(")) {
            "Expected the service config to expose a `protocol` accessor when schema serde is enabled."
        }
        assert(testDir.resolve("src/schema_serde.rs").toFile().exists()) {
            "Expected the `schema_serde` module to be generated when schema serde is enabled."
        }
    }

    private fun assertLegacySerde(testDir: Path) {
        val sources = generatedSources(testDir)
        assert(!sources.contains("pub const SCHEMA:")) {
            "Expected no `SCHEMA` constants when schema serde is off."
        }
        assert(!sources.contains("pub fn protocol(")) {
            "Expected no `protocol` config accessor when schema serde is off."
        }
        assert(!testDir.resolve("src/schema_serde.rs").toFile().exists()) {
            "Expected no `schema_serde` module when schema serde is off."
        }
        assert(testDir.resolve("src/protocol_serde.rs").toFile().exists()) {
            "Expected the legacy `protocol_serde` module to be generated when schema serde is off."
        }
    }

    @Test
    fun `schema serde is generated by default for an allowlisted service`() {
        assertSchemaSerde(generate(disableSchemaSerde = null, expectSchemaSerde = true))
    }

    @Test
    fun `disableSchemaSerde falls back to the legacy protocol_serde path`() {
        assertLegacySerde(generate(disableSchemaSerde = true, expectSchemaSerde = false))
    }

    @Test
    fun `an rpcv2Cbor client uses schema serde when no decorator requires legacy serde`() {
        assertSchemaSerde(
            generate(
                testModel = cborModel,
                decorators = listOf(LegacySerdeDecorator(false)),
                expectSchemaSerde = true,
            ),
        )
    }

    @Test
    fun `a decorator that requires legacy serde generates the legacy protocol_serde path`() {
        assertLegacySerde(
            generate(
                testModel = cborModel,
                decorators = listOf(LegacySerdeDecorator(true)),
                expectSchemaSerde = false,
            ),
        )
    }

    @Test
    fun `the gate follows a decorator that requires legacy serde`() {
        SchemaSerdeAllowlist.usesSchemaSerdeExclusively(gateContext()) shouldBe true
        SchemaSerdeAllowlist.usesSchemaSerdeExclusively(
            gateContext(decorators = listOf(LegacySerdeDecorator(false))),
        ) shouldBe true
        SchemaSerdeAllowlist.usesSchemaSerdeExclusively(
            gateContext(decorators = listOf(LegacySerdeDecorator(true))),
        ) shouldBe false
    }

    @Test
    fun `combined decorators require legacy serde if any of them does`() {
        val context = gateContext()

        fun combined(vararg required: Boolean) =
            CombinedClientCodegenDecorator(required.map { LegacySerdeDecorator(it) })

        combined().requiresLegacySerde(context) shouldBe false
        combined(false, false).requiresLegacySerde(context) shouldBe false
        combined(false, true, false).requiresLegacySerde(context) shouldBe true
        combined(true).requiresLegacySerde(context) shouldBe true
        // A combined decorator nested in another, as `AwsCodegenDecorator` is.
        CombinedClientCodegenDecorator(listOf(LegacySerdeDecorator(false), combined(true)))
            .requiresLegacySerde(context) shouldBe true
    }

    @Test
    fun `a conditional decorator forwards requiresLegacySerde only when its predicate matches`() {
        val context = gateContext()
        ConditionalDecorator(LegacySerdeDecorator(true)) { _, _ -> true }
            .requiresLegacySerde(context) shouldBe true
        ConditionalDecorator(LegacySerdeDecorator(true)) { _, _ -> false }
            .requiresLegacySerde(context) shouldBe false
    }

    @Test
    fun `decorators are not asked when the setting or the allowlist already turns schema serde off`() {
        val unasked = listOf(UnaskedDecorator())
        SchemaSerdeAllowlist.usesSchemaSerdeExclusively(
            gateContext(disableSchemaSerde = true, decorators = unasked),
        ) shouldBe false
        // With no service in the model, the context falls back to `test#Service`. Neither its
        // namespace nor `test#Protocol` is allowlisted.
        SchemaSerdeAllowlist.usesSchemaSerdeExclusively(
            gateContext(
                testModel = "namespace empty".asSmithyModel(),
                protocol = ShapeId.from("test#Protocol"),
                decorators = unasked,
            ),
        ) shouldBe false
    }
}
