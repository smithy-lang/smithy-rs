/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy.customizations

import software.amazon.smithy.aws.traits.protocols.AwsJson1_0Trait
import software.amazon.smithy.aws.traits.protocols.AwsJson1_1Trait
import software.amazon.smithy.aws.traits.protocols.AwsQueryTrait
import software.amazon.smithy.aws.traits.protocols.RestJson1Trait
import software.amazon.smithy.aws.traits.protocols.RestXmlTrait
import software.amazon.smithy.codegen.core.CodegenException
import software.amazon.smithy.model.shapes.ServiceShape
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.model.traits.XmlNamespaceTrait
import software.amazon.smithy.protocol.traits.Rpcv2CborTrait
import software.amazon.smithy.rust.codegen.client.smithy.ClientCodegenContext
import software.amazon.smithy.rust.codegen.client.smithy.ClientRustSettings
import software.amazon.smithy.rust.codegen.client.smithy.customize.ClientCodegenDecorator
import software.amazon.smithy.rust.codegen.client.smithy.generators.ServiceRuntimePluginCustomization
import software.amazon.smithy.rust.codegen.client.smithy.generators.ServiceRuntimePluginSection
import software.amazon.smithy.rust.codegen.client.smithy.generators.config.ConfigCustomization
import software.amazon.smithy.rust.codegen.client.smithy.generators.config.ServiceConfig
import software.amazon.smithy.rust.codegen.core.rustlang.Writable
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.rustlang.writable
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType.Companion.preludeScope
import software.amazon.smithy.rust.codegen.core.smithy.generators.SchemaStructureCustomization
import software.amazon.smithy.rust.codegen.core.smithy.generators.StructureCustomization
import software.amazon.smithy.rust.codegen.core.util.dq
import software.amazon.smithy.rust.codegen.core.util.expectTrait

/**
 * Determines whether schema-based serialization/deserialization should be used
 * for a given codegen context. This controls both:
 * - Whether the schema path is the sole serialization path (no fallback to old codegen)
 * - Whether the old protocol_serde code is generated
 *
 * The allowlist supports two dimensions:
 * - Protocol trait IDs: all services using a given protocol are allowed
 * - Service namespaces: all services in these namespaces are allowed regardless of protocol
 *
 * During phased rollout, protocols/services can be added incrementally.
 * Once all protocols are listed, the allowlist can be removed entirely.
 *
 * A [ClientCodegenDecorator] can turn schema serde on ahead of the allowlist through
 * [ClientCodegenDecorator.requiresSchemaSerde], which is how a protocol that lives outside this
 * repository opts its services in; see [usesSchemaSerdeExclusively].
 */
object SchemaSerdeAllowlist {
    /**
     * Protocols for which schema-based serde is the sole path (no fallback).
     *
     * rpcv2Cbor is deliberately not listed. Its services are enabled one namespace at a time in
     * [allowedServiceNamespaces] instead. Downstream codegen decorators that add Coral inheritance
     * support implement it, for rpcv2Cbor clients, only as customizations of the legacy CBOR
     * serializers and parsers: `__type` discriminators on inheritance unions, and polymorphic
     * operation inputs and outputs. Schema serde doesn't call those customizations, so enabling
     * the whole protocol produced clients that compiled but used the wrong wire format.
     *
     * Before adding `Rpcv2CborTrait.ID` here, those decorators must override
     * `ClientCodegenDecorator.requiresLegacySerde` so that rpcv2Cbor models with inheritance or
     * polymorphic operations stay on the legacy path, and that change must be released to them. Then the
     * rpcv2Cbor namespaces below can be removed.
     */
    private val allowedProtocols: Set<ShapeId> =
        setOf(
            AwsJson1_0Trait.ID,
            AwsJson1_1Trait.ID,
            RestJson1Trait.ID,
        )

    /**
     * Service namespaces allowed regardless of protocol.
     *
     * Keyed on namespace because AWS service shape names encode the API version and get bumped
     * in place (`AWSDnsV20130401` -> `AWSDnsV20130527`). One service per AWS model file.
     *
     * Test namespaces remain listed explicitly until their protocols are fully enabled.
     */
    private val allowedServiceNamespaces: Set<String> =
        setOf(
            // rpcv2Cbor phased rollout. See `allowedProtocols` for what has to happen before the
            // whole protocol can be enabled.
            "com.amazonaws.marketplaceentitlementservice",
            "com.amazonaws.cloudwatch",
            // Phase 3
            "com.amazonaws.appstream",
            "com.amazonaws.pi",
            "com.amazonaws.translate",
            // awsQuery phased rollout
            "com.amazonaws.cloudsearch",
            // Phase 2
            "com.amazonaws.redshift",
            "com.amazonaws.elasticbeanstalk",
            "com.amazonaws.autoscaling",
            "com.amazonaws.cloudformation",
            "com.amazonaws.ses",
            "com.amazonaws.rds",
            // restXml phased rollout
            "com.amazonaws.cloudfront",
            // Phase 2
            "com.amazonaws.s3control",
            "com.amazonaws.route53",
            // Dedicated namespace for tests that must exercise schema-exclusive generation
            // independently of production service and protocol rollout state.
            "smithy.rust.codegen.test.schemaheaders",
            // Dedicated fixture namespace for the example client with runtime protocol selection.
            "smithy.rust.codegen.test.multiprotocol",
            // Test model namespaces, listed explicitly until protocols are fully enabled.
            // rpcv2Cbor
            "smithy.protocoltests.rpcv2Cbor",
            "aws.protocoltests.rpcv2cbor",
            // awsQuery
            "aws.protocoltests.query",
            // restXml
            "aws.protocoltests.restxml",
            "aws.protocoltests.restxml.xmlns",
            "aws.protocoltests.restxmlunwrapped",
            // Holds awsJson1_1 and awsJson1_0 services, which their protocol entries cover, and
            // the restXml service `RequiredValueXml` in
            // `codegen-client-test/model/error-correction-nullability-test.smithy`.
            "aws.protocoltests.json",
            // Use schema serde for the ops/CPU-sec benchmark clients in `aws/ocs-benchmark`.
            "com.amazonaws.sdk.benchmark",
        )

    /**
     * Returns true if schema-based serde should be used exclusively (no fallback).
     *
     * The `disableSchemaSerde` codegen setting, set in a service's `smithy-build.json`, turns schema
     * serde off and is checked first (see `ClientCodegenConfig.disableSchemaSerde`).
     * A decorator whose [ClientCodegenDecorator.requiresSchemaSerde] returns true turns it on ahead
     * of the allowlist, which is how a protocol defined outside smithy-rs opts its services in.
     * Such a client has no legacy serializers of its own to fall back to, so setting
     * `disableSchemaSerde` for it fails codegen.
     * Otherwise the allowlist decides, and a decorator whose
     * `ClientCodegenDecorator.requiresLegacySerde` returns true can still turn an allowlisted
     * client off, because it customizes the legacy serializers or parsers and has no schema-serde
     * equivalent. `requiresLegacySerde` is asked when the allowlist would enable schema serde and,
     * to detect a conflict, whenever a decorator requires schema serde. `requiresSchemaSerde` is
     * evaluated once per service.
     */
    fun usesSchemaSerdeExclusively(codegenContext: ClientCodegenContext): Boolean {
        if (codegenContext.settings.codegenConfig.disableSchemaSerde) {
            if (codegenContext.requiresSchemaSerde) {
                throw CodegenException(
                    "`disableSchemaSerde` is set for service `${codegenContext.serviceShape.id}`, but a decorator " +
                        "requires schema serde for it. Its protocol has no legacy serializers to fall back to.",
                )
            }
            return false
        }
        if (codegenContext.requiresSchemaSerde) {
            return true
        }
        return allowsSchemaSerde(codegenContext.settings, codegenContext.serviceShape, codegenContext.protocol) &&
            !codegenContext.rootDecorator.requiresLegacySerde(codegenContext)
    }

    /**
     * Returns true if the `disableSchemaSerde` setting and the allowlist let a client use schema serde, for code
     * that runs before the codegen context exists, such as a symbol provider. [protocol] is the protocol the client
     * is generated for, or null when it isn't known.
     *
     * This doesn't ask decorators, because `ClientCodegenDecorator.requiresLegacySerde` and
     * [ClientCodegenDecorator.requiresSchemaSerde] need a codegen context. A decorator can still keep the client on
     * the legacy path or put a client the allowlist doesn't know on schema serde, so code that has a codegen context
     * should call [usesSchemaSerdeExclusively].
     */
    fun allowsSchemaSerde(
        settings: ClientRustSettings,
        serviceShape: ServiceShape,
        protocol: ShapeId?,
    ): Boolean =
        !settings.codegenConfig.disableSchemaSerde &&
            (protocol in allowedProtocols || serviceShape.id.namespace in allowedServiceNamespaces)

    /**
     * Returns true if schema-based serde is enabled for [protocol].
     *
     * Tests that exercise schema-serde-only generated APIs (e.g. the type/error
     * registries or the schema-serde streaming deserializer) gate themselves on
     * this so they run exactly when the corresponding protocol is enabled and are
     * skipped otherwise, rather than being hard-disabled.
     *
     * This reports the allowlist state only; it does not account for the per-service
     * `disableSchemaSerde` codegen setting or for decorators that override
     * `ClientCodegenDecorator.requiresLegacySerde` or [ClientCodegenDecorator.requiresSchemaSerde], which need a
     * full codegen context to evaluate.
     */
    fun isProtocolEnabled(protocol: ShapeId): Boolean = protocol in allowedProtocols
}

/**
 * Generates Schema implementations for all structure shapes and stores the
 * default protocol in the service config bag, enabling protocol-agnostic
 * serialization and deserialization.
 */
class SchemaDecorator : ClientCodegenDecorator {
    override val name: String = "SchemaDecorator"
    override val order: Byte = 0

    override fun structureCustomizations(
        codegenContext: ClientCodegenContext,
        baseCustomizations: List<StructureCustomization>,
    ): List<StructureCustomization> =
        if (SchemaSerdeAllowlist.usesSchemaSerdeExclusively(codegenContext)) {
            baseCustomizations +
                SchemaStructureCustomization(
                    codegenContext,
                    documentV2Companions = documentV2CompanionsEnabled(codegenContext),
                )
        } else {
            baseCustomizations
        }

    override fun serviceRuntimePluginCustomizations(
        codegenContext: ClientCodegenContext,
        baseCustomizations: List<ServiceRuntimePluginCustomization>,
    ): List<ServiceRuntimePluginCustomization> =
        if (SchemaSerdeAllowlist.usesSchemaSerdeExclusively(codegenContext)) {
            baseCustomizations + SchemaProtocolCustomization(codegenContext)
        } else {
            baseCustomizations
        }

    override fun configCustomizations(
        codegenContext: ClientCodegenContext,
        baseCustomizations: List<ConfigCustomization>,
    ): List<ConfigCustomization> =
        if (SchemaSerdeAllowlist.usesSchemaSerdeExclusively(codegenContext)) {
            baseCustomizations + SchemaProtocolConfigCustomization(codegenContext)
        } else {
            baseCustomizations
        }
}

/**
 * Stores the default [SharedClientProtocol] in the service config bag
 * based on the protocol trait on the service shape.
 */
private class SchemaProtocolCustomization(
    private val codegenContext: ClientCodegenContext,
) : ServiceRuntimePluginCustomization() {
    override fun section(section: ServiceRuntimePluginSection) =
        writable {
            when (section) {
                is ServiceRuntimePluginSection.AdditionalConfig -> {
                    val smithyJson = RuntimeType.smithyJson(codegenContext.runtimeConfig)
                    val smithyCbor = RuntimeType.smithyCbor(codegenContext.runtimeConfig)
                    val smithySchema = RuntimeType.smithySchema(codegenContext.runtimeConfig)
                    val protocol = codegenContext.protocol
                    val serviceShapeName = codegenContext.serviceShape.id.name
                    val serviceNamespace = codegenContext.serviceShape.id.namespace

                    // Stored unconditionally, not just for the protocol this client was generated
                    // for. Protocols whose wire format depends on model facts — rpcv2Cbor routes to
                    // `/service/{service}/operation/{operation}`, awsJson prefixes `X-Amz-Target`
                    // with the service shape name, awsQuery sends `Version=`, restXml applies the
                    // service `@xmlNamespace` as the root xmlns, and the JSON protocols resolve
                    // relative `__type` document discriminators against the service's shape-ID
                    // namespace — need those facts at runtime, and
                    // `Config::builder().protocol(..)` lets a customer plug in such a protocol
                    // regardless of what the model declared. A customer cannot supply them because
                    // only the model knows them.
                    //
                    // Kept as separate entries rather than one aggregate: `ConfigBag` is
                    // `TypeId`-keyed, so each protocol loads exactly what it needs and no shared
                    // struct accretes protocol-specific fields. They are service-scoped and stored
                    // once per client here, unlike `Metadata`, which is operation-scoped and
                    // re-emitted per operation.
                    // See https://github.com/smithy-lang/smithy-rs/issues/4801.
                    //
                    // `ServiceShapeNamespace` is the namespace half of the service's shape ID and
                    // is always present, so unlike `ServiceXmlNamespace` below it is unconditional.
                    // The two are unrelated values: a service's shape-ID namespace is not derivable
                    // from its `@xmlNamespace` URI or vice versa (CloudWatch Logs is
                    // `com.amazonaws.cloudwatchlogs` but declares
                    // `http://monitoring.amazonaws.com/doc/2014-03-28/`).
                    rustTemplate(
                        """
                        ${section.newLayerName}.store_put(#{ServiceShapeName}::new(${serviceShapeName.dq()}));
                        ${section.newLayerName}.store_put(#{ServiceShapeNamespace}::new(${serviceNamespace.dq()}));
                        ${section.newLayerName}.store_put(#{ServiceVersion}::new(${codegenContext.serviceShape.version.dq()}));
                        """,
                        "ServiceShapeName" to smithySchema.resolve("protocol::ServiceShapeName"),
                        "ServiceShapeNamespace" to smithySchema.resolve("protocol::ServiceShapeNamespace"),
                        "ServiceVersion" to smithySchema.resolve("protocol::ServiceVersion"),
                    )

                    // `@xmlNamespace` is a prelude trait, so it is resolvable from any model rather
                    // than only from a restXml one — but it is optional, so there is nothing to
                    // store when the service does not declare it.
                    codegenContext.serviceShape.getTrait(XmlNamespaceTrait::class.java).orElse(null)
                        ?.let { ns ->
                            val prefix =
                                ns.prefix.orElse(null)?.let { "Some(${it.dq()}.into())" } ?: "None"
                            rustTemplate(
                                """
                                ${section.newLayerName}.store_put(#{ServiceXmlNamespace}::new(${ns.uri.dq()}, $prefix));
                                """,
                                "ServiceXmlNamespace" to smithySchema.resolve("protocol::ServiceXmlNamespace"),
                            )
                        }

                    val (protocolType, constructor) =
                        when {
                            protocol == RestJson1Trait.ID ->
                                smithyJson.resolve("protocol::aws_rest_json_1::AwsRestJsonProtocol") to
                                    "new().with_default_namespace(${serviceNamespace.dq()})"
                            protocol == AwsJson1_0Trait.ID ->
                                smithyJson.resolve("protocol::aws_json_rpc::AwsJsonRpcProtocol") to
                                    "aws_json_1_0().with_default_namespace(${serviceNamespace.dq()})"
                            protocol == AwsJson1_1Trait.ID ->
                                smithyJson.resolve("protocol::aws_json_rpc::AwsJsonRpcProtocol") to
                                    "aws_json_1_1().with_default_namespace(${serviceNamespace.dq()})"
                            protocol == RestXmlTrait.ID -> {
                                val smithyXml = RuntimeType.smithyXml(codegenContext.runtimeConfig)
                                val noWrap = codegenContext.serviceShape.expectTrait<RestXmlTrait>().isNoErrorWrapping
                                val builderChain = StringBuilder("new()")
                                // `noErrorWrapping` has no config-bag default and cannot have one:
                                // it lives on the `@restXml` trait, which a non-restXml model does
                                // not carry. The service `@xmlNamespace` is resolved from the bag.
                                if (noWrap) builderChain.append(".with_no_error_wrapping(true)")
                                smithyXml.resolve("protocol::aws_rest_xml::AwsRestXmlProtocol") to builderChain.toString()
                            }
                            protocol == AwsQueryTrait.ID -> {
                                val smithyQuery = RuntimeType.smithyQuery(codegenContext.runtimeConfig)
                                smithyQuery.resolve("protocol::AwsQueryProtocol") to "new()"
                            }
                            protocol == Rpcv2CborTrait.ID ->
                                smithyCbor.resolve("protocol::RpcV2CborProtocol") to "new()"
                            else -> return@writable // Other protocols not yet implemented
                        }

                    rustTemplate(
                        """
                        if ${section.serviceConfigName}.protocol().is_none() {
                            ${section.newLayerName}.store_put(
                                #{SharedClientProtocol}::new(#{ProtocolType}::$constructor)
                            );
                        }
                        """,
                        "SharedClientProtocol" to smithySchema.resolve("protocol::SharedClientProtocol"),
                        "ProtocolType" to protocolType,
                    )
                }
                else -> {}
            }
        }
}

/**
 * Adds protocol getter/setter to the service config builder, allowing
 * customers to override the default protocol at runtime.
 */
private class SchemaProtocolConfigCustomization(
    codegenContext: ClientCodegenContext,
) : ConfigCustomization() {
    private val smithySchema = RuntimeType.smithySchema(codegenContext.runtimeConfig)
    private val codegenScope =
        arrayOf(
            *preludeScope,
            "ClientProtocol" to smithySchema.resolve("protocol::ClientProtocol"),
            "SharedClientProtocol" to smithySchema.resolve("protocol::SharedClientProtocol"),
        )

    override fun section(section: ServiceConfig): Writable =
        when (section) {
            is ServiceConfig.ConfigImpl ->
                writable {
                    rustTemplate(
                        """
                        /// Returns the client protocol used for serialization and deserialization.
                        pub fn protocol(&self) -> #{Option}<&#{SharedClientProtocol}> {
                            self.config.load::<#{SharedClientProtocol}>()
                        }
                        """,
                        *codegenScope,
                    )
                }

            ServiceConfig.BuilderImpl ->
                writable {
                    rustTemplate(
                        """
                        /// Sets the client protocol to use for serialization and deserialization.
                        ///
                        /// This overrides the default protocol determined by the service model,
                        /// enabling runtime protocol selection.
                        ///
                        /// ## Transport
                        ///
                        /// This setter is HTTP-specific. The config bag stores
                        /// `SharedClientProtocol` (which elides to its HTTP specialization) and
                        /// only `SharedClientProtocol<http::Request, http::Response>` has a
                        /// `Storable` impl. The `impl ClientProtocol + 'static` bound here elides
                        /// to `impl ClientProtocol<http::Request, http::Response>` to match —
                        /// a `ClientProtocol<Other, Other>` impl wouldn't round-trip through
                        /// config-bag storage even though the trait itself is transport-generic.
                        pub fn protocol(mut self, protocol: impl #{ClientProtocol} + 'static) -> Self {
                            self.set_protocol(#{Some}(#{SharedClientProtocol}::new(protocol)));
                            self
                        }

                        /// Sets the client protocol to use for serialization and deserialization.
                        pub fn set_protocol(&mut self, protocol: #{Option}<#{SharedClientProtocol}>) -> &mut Self {
                            self.config.store_or_unset(protocol);
                            self
                        }
                        """,
                        *codegenScope,
                    )
                }

            is ServiceConfig.BuilderFromConfigBag ->
                writable {
                    rustTemplate(
                        """
                        if let #{Some}(protocol) = ${section.configBag}.load::<#{SharedClientProtocol}>().cloned() {
                            ${section.builder}.set_protocol(#{Some}(protocol));
                        }
                        """,
                        *codegenScope,
                    )
                }

            else -> emptySection
        }
}
