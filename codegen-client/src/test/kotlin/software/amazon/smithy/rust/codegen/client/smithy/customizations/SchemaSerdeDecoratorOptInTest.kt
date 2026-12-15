/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy.customizations

import io.kotest.assertions.throwables.shouldThrow
import io.kotest.matchers.shouldBe
import io.kotest.matchers.string.shouldContain
import org.junit.jupiter.api.Test
import software.amazon.smithy.aws.traits.protocols.AwsJson1_1Trait
import software.amazon.smithy.codegen.core.CodegenException
import software.amazon.smithy.model.Model
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.model.shapes.UnionShape
import software.amazon.smithy.protocol.traits.Rpcv2CborTrait
import software.amazon.smithy.rust.codegen.client.smithy.ClientCodegenContext
import software.amazon.smithy.rust.codegen.client.smithy.customize.ClientCodegenDecorator
import software.amazon.smithy.rust.codegen.client.smithy.customize.ClientProtocolMap
import software.amazon.smithy.rust.codegen.client.smithy.customize.CombinedClientCodegenDecorator
import software.amazon.smithy.rust.codegen.client.smithy.protocols.ClientProtocolLoader
import software.amazon.smithy.rust.codegen.client.testutil.clientIntegrationTest
import software.amazon.smithy.rust.codegen.client.testutil.testClientCodegenContext
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.testutil.ClientAdditionalSettings
import software.amazon.smithy.rust.codegen.core.testutil.IntegrationTestParams
import software.amazon.smithy.rust.codegen.core.testutil.testModule
import software.amazon.smithy.rust.codegen.core.testutil.tokioTest
import software.amazon.smithy.rust.codegen.core.testutil.unitTest

/**
 * A protocol that lives outside smithy-rs opts its services into schema-serde-exclusive generation through
 * [ClientCodegenDecorator.requiresSchemaSerde] and keeps its own traits in the generated schemas through
 * [ClientCodegenDecorator.schemaTraits], without appearing in [SchemaSerdeAllowlist].
 *
 * The fixture is an invented `test.protocols#exampleProtocol` on a service in a namespace the allowlist does not know.
 * The decorator registers the protocol, answers `true` for services on it and asks for two custom traits to be
 * retained: `test.protocols#exampleHint`, a string trait with a Java representation ([ExampleHintTrait]), and
 * `test.protocols#exampleMarker`, an annotation trait with none.
 *
 * On the schema path the codegen-side protocol only supplies the binding resolver and the timestamp default; the
 * wire format is chosen at runtime through `Config::builder().protocol(..)`, which is exactly what an out-of-tree
 * protocol relies on. The decorator therefore registers the stock awsJson1_1 factory for its protocol.
 */
class SchemaSerdeDecoratorOptInTest {
    private val protocolModel =
        """
        ${"$"}version: "2.0"
        namespace test.protocols

        /// A protocol defined outside smithy-rs.
        @protocolDefinition(traits: [exampleHint, exampleMarker])
        @trait(selector: "service")
        structure exampleProtocol {}

        /// A string trait the protocol reads from structure, union and member schemas at runtime.
        @trait(selector: ":is(structure, union, member)")
        string exampleHint

        /// An annotation trait the protocol reads from structure and union schemas at runtime.
        @trait(selector: ":is(structure, union)")
        structure exampleMarker {}
        """.trimIndent()

    private val serviceModel =
        """
        ${"$"}version: "2.0"
        namespace test.optin

        use test.protocols#exampleProtocol
        use test.protocols#exampleHint
        use test.protocols#exampleMarker

        @exampleProtocol
        service OptInService {
            version: "2024-01-01"
            operations: [GetWidget]
        }

        operation GetWidget {
            input: GetWidgetInput
            output: GetWidgetOutput
            errors: [WidgetNotFound]
        }

        @exampleHint("input-hint")
        structure GetWidgetInput {
            @exampleHint("member-hint")
            name: String
            kind: WidgetKind
        }

        @exampleHint("output-hint")
        structure GetWidgetOutput {
            widget: Widget
        }

        @exampleHint("widget-hint")
        @exampleMarker
        structure Widget {
            id: String
            kind: WidgetKind
            tags: TagList
            attributes: AttributeMap
            metadata: Document
        }

        list TagList {
            @exampleHint("list-member-hint")
            member: String
        }

        map AttributeMap {
            key: String
            @exampleHint("map-value-hint")
            value: String
        }

        @exampleHint("union-hint")
        union WidgetKind {
            gadget: String
            gizmo: Integer
            custom: Document
        }

        @error("client")
        @exampleHint("error-hint")
        structure WidgetNotFound {
            message: String
        }
        """.trimIndent()

    private val model: Model =
        Model.assembler()
            .addUnparsedModel("protocol.smithy", protocolModel)
            .addUnparsedModel("service.smithy", serviceModel)
            .assemble()
            .unwrap()

    @Test
    fun `a decorator opts a service on an external protocol into schema serde`() {
        val testDir =
            clientIntegrationTest(model, additionalDecorators = listOf(ExampleProtocolDecorator())) { codegenContext, rustCrate ->
                check(codegenContext.protocol == EXAMPLE_PROTOCOL) {
                    "the decorator's protocol must have been selected, got ${codegenContext.protocol}"
                }
                check(SchemaSerdeAllowlist.usesSchemaSerdeExclusively(codegenContext)) {
                    "the decorator's `true` must make the service schema-serde-exclusive"
                }
                // `DocumentV2Decorator`'s symbol provider can't see the decorator's answer, so `Widget.metadata`
                // gets no `DocumentV2` companion.
                check(!documentV2CompanionsEnabled(codegenContext)) {
                    "a service off the allowlist must not get `DocumentV2` companions"
                }
                rustCrate.testModule {
                    unitTest("schemas_carry_the_decorator_traits") {
                        rustTemplate(
                            """
                            use crate::operation::get_widget::GetWidget;
                            use crate::types::error::WidgetNotFound;
                            use crate::types::{Widget, WidgetKind};

                            fn hint<'s>(schema: &'s #{Schema}<'_>) -> Option<&'s str> {
                                schema
                                    .traits()?
                                    .get_fqn("test.protocols##exampleHint")?
                                    .as_any()
                                    .downcast_ref::<#{StringTrait}>()
                                    .map(#{StringTrait}::value)
                            }

                            // Structure, union, error and operation schemas all carry the decorator's string trait.
                            assert_eq!(Some("widget-hint"), hint(Widget::SCHEMA));
                            assert_eq!(Some("union-hint"), hint(WidgetKind::SCHEMA));
                            assert_eq!(Some("error-hint"), hint(WidgetNotFound::SCHEMA));
                            assert_eq!(Some("input-hint"), hint(GetWidget::INPUT_SCHEMA));
                            assert_eq!(Some("output-hint"), hint(GetWidget::OUTPUT_SCHEMA));

                            // So does a member schema, and a member without the trait does not inherit it.
                            fn member<'s>(schema: &'s #{Schema}<'_>, name: &str) -> &'s #{Schema}<'s> {
                                schema
                                    .members()
                                    .iter()
                                    .copied()
                                    .find(|member| member.member_name() == Some(name))
                                    .expect("the schema has the member")
                            }
                            assert_eq!(Some("member-hint"), hint(member(GetWidget::INPUT_SCHEMA, "name")));
                            assert_eq!(None, hint(member(GetWidget::INPUT_SCHEMA, "kind")));

                            // And the nested members of a list and a map: the list member and the map value carry
                            // theirs, the map key without the trait has none.
                            let tags = member(Widget::SCHEMA, "tags");
                            assert_eq!(Some("list-member-hint"), hint(tags.member().expect("the list member schema")));
                            let attributes = member(Widget::SCHEMA, "attributes");
                            assert_eq!(None, hint(attributes.key().expect("the map key schema")));
                            assert_eq!(Some("map-value-hint"), hint(attributes.member().expect("the map value schema")));

                            // A retained trait without a Java representation reaches the map as well.
                            assert!(Widget::SCHEMA.traits().expect("widget has traits").contains_fqn("test.protocols##exampleMarker"));
                            assert!(!WidgetKind::SCHEMA.traits().expect("union has traits").contains_fqn("test.protocols##exampleMarker"));
                            """,
                            "Schema" to RuntimeType.smithySchema(codegenContext.runtimeConfig).resolve("Schema"),
                            "StringTrait" to RuntimeType.smithySchema(codegenContext.runtimeConfig).resolve("StringTrait"),
                        )
                    }

                    // The opted-in client is a complete schema-serde client: with a protocol selected at runtime it
                    // serializes a request from `INPUT_SCHEMA` and the model facts the service runtime plugin stores.
                    tokioTest("the_client_serializes_with_a_runtime_selected_protocol") {
                        rustTemplate(
                            """
                            let (http_client, rx) = #{capture_request}(#{None});
                            let config = crate::Config::builder()
                                .http_client(http_client)
                                .endpoint_url("http://localhost:1234")
                                .behavior_version_latest()
                                .protocol(#{AwsJsonRpcProtocol}::aws_json_1_1())
                                .build();
                            let client = crate::Client::from_conf(config);

                            let _ = client
                                .get_widget()
                                .name("w-1")
                                .kind(crate::types::WidgetKind::Gadget("g".into()))
                                .send()
                                .await;
                            let request = rx.expect_request();

                            assert_eq!("POST", request.method());
                            assert_eq!(#{Some}("application/x-amz-json-1.1"), request.headers().get("Content-Type"));
                            assert_eq!(#{Some}("OptInService.GetWidget"), request.headers().get("x-amz-target"));
                            let body = std::str::from_utf8(request.body().bytes().expect("an in-memory body")).unwrap();
                            assert_eq!("{\"name\":\"w-1\",\"kind\":{\"gadget\":\"g\"}}", body);
                            """,
                            *RuntimeType.preludeScope,
                            "AwsJsonRpcProtocol" to
                                RuntimeType.smithyJson(codegenContext.runtimeConfig)
                                    .resolve("protocol::aws_json_rpc::AwsJsonRpcProtocol"),
                            "capture_request" to RuntimeType.captureRequest(codegenContext.runtimeConfig),
                        )
                    }
                }
            }

        val src = testDir.resolve("src")

        // The legacy path is not generated at all; everything else the opt-in produces is exercised by the compiled
        // tests above.
        assert(!src.resolve("protocol_serde").toFile().exists() && !src.resolve("protocol_serde.rs").toFile().exists()) {
            "no legacy `protocol_serde` module must be generated for a schema-serde-exclusive service"
        }
        assert(!src.resolve("lib.rs").toFile().readText().contains("protocol_serde")) {
            "`lib.rs` must not declare a `protocol_serde` module"
        }
    }

    /** A codegen context for the service on the external protocol, for evaluating the gate without generating. */
    private fun externalProtocolContext(vararg decorators: ClientCodegenDecorator): ClientCodegenContext =
        testClientCodegenContext(model, rootDecorator = CombinedClientCodegenDecorator(decorators.toList()))
            .copy(protocol = EXAMPLE_PROTOCOL)

    /**
     * The legacy path of this client would be awsJson1_1's serializers, which the decorator registers only for
     * binding resolution, so `disableSchemaSerde` must not silently select it.
     */
    @Test
    fun `disableSchemaSerde fails codegen for a service a decorator requires on schema serde`() {
        val exception =
            shouldThrow<CodegenException> {
                clientIntegrationTest(
                    model,
                    IntegrationTestParams(
                        additionalSettings = ClientAdditionalSettings.builder().disableSchemaSerde().toObjectNode(),
                    ),
                    additionalDecorators = listOf(ExampleProtocolDecorator()),
                ) { _, _ -> }
            }
        exception.message!! shouldContain "disableSchemaSerde"
        exception.message!! shouldContain "test.optin#OptInService"
    }

    @Test
    fun `a legacy serde answer for a service off the allowlist fails codegen once a decorator requires schema serde`() {
        val exception =
            shouldThrow<CodegenException> {
                clientIntegrationTest(
                    model,
                    additionalDecorators = listOf(ExampleProtocolDecorator(), UnionLegacySerdeDecorator()),
                ) { _, _ -> }
            }
        exception.message!! shouldContain "Conflicting serde requirements"
        exception.message!! shouldContain "`UnionLegacySerde`"
    }

    @Test
    fun `a legacy serde answer scoped to its own protocol composes with an external protocol`() {
        SchemaSerdeAllowlist.usesSchemaSerdeExclusively(
            externalProtocolContext(ExampleProtocolDecorator(), CborUnionLegacySerdeDecorator()),
        ) shouldBe true
    }

    @Test
    fun `requiresLegacySerde is asked for a service off the allowlist when a decorator requires schema serde`() {
        val legacy = RecordingLegacySerdeDecorator()
        SchemaSerdeAllowlist.usesSchemaSerdeExclusively(
            externalProtocolContext(ExampleProtocolDecorator(), legacy),
        ) shouldBe true
        legacy.asked shouldBe true
    }
}

private val EXAMPLE_PROTOCOL: ShapeId = ShapeId.from("test.protocols#exampleProtocol")
private val EXAMPLE_MARKER: ShapeId = ShapeId.from("test.protocols#exampleMarker")

/** The decorator a protocol package outside smithy-rs ships. */
private class ExampleProtocolDecorator : ClientCodegenDecorator {
    override val name: String = "ExampleProtocol"
    override val order: Byte = 0

    override fun classpathDiscoverable(): Boolean = false

    override fun protocols(
        serviceId: ShapeId,
        currentProtocols: ClientProtocolMap,
    ): ClientProtocolMap =
        currentProtocols + (EXAMPLE_PROTOCOL to ClientProtocolLoader.DefaultProtocols.getValue(AwsJson1_1Trait.ID))

    override fun requiresSchemaSerde(codegenContext: ClientCodegenContext): Boolean =
        codegenContext.protocol == EXAMPLE_PROTOCOL

    override fun schemaTraits(codegenContext: ClientCodegenContext): Set<ShapeId> =
        setOf(ExampleHintTrait.ID, EXAMPLE_MARKER)
}

/** Requires legacy serde for any model with a union, whatever the protocol. */
private class UnionLegacySerdeDecorator : ClientCodegenDecorator {
    override val name: String = "UnionLegacySerde"
    override val order: Byte = 0

    override fun classpathDiscoverable(): Boolean = false

    override fun requiresLegacySerde(codegenContext: ClientCodegenContext): Boolean =
        codegenContext.model.shapes(UnionShape::class.java).findAny().isPresent
}

/** The same answer, limited to the protocol whose legacy serializers the decorator customizes. */
private class CborUnionLegacySerdeDecorator : ClientCodegenDecorator {
    override val name: String = "CborUnionLegacySerde"
    override val order: Byte = 0

    override fun classpathDiscoverable(): Boolean = false

    override fun requiresLegacySerde(codegenContext: ClientCodegenContext): Boolean =
        codegenContext.protocol == Rpcv2CborTrait.ID &&
            codegenContext.model.shapes(UnionShape::class.java).findAny().isPresent
}

/** Requires nothing and records whether `requiresLegacySerde` was asked. */
private class RecordingLegacySerdeDecorator : ClientCodegenDecorator {
    override val name: String = "RecordingLegacySerde"
    override val order: Byte = 0
    var asked = false

    override fun classpathDiscoverable(): Boolean = false

    override fun requiresLegacySerde(codegenContext: ClientCodegenContext): Boolean {
        asked = true
        return false
    }
}
