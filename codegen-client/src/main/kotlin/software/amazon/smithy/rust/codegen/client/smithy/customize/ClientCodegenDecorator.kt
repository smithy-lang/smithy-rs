/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy.customize

import software.amazon.smithy.build.PluginContext
import software.amazon.smithy.codegen.core.CodegenException
import software.amazon.smithy.model.shapes.OperationShape
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.rust.codegen.client.smithy.ClientCodegenContext
import software.amazon.smithy.rust.codegen.client.smithy.ClientRustSettings
import software.amazon.smithy.rust.codegen.client.smithy.auth.AuthCustomization
import software.amazon.smithy.rust.codegen.client.smithy.auth.AuthSchemeOption
import software.amazon.smithy.rust.codegen.client.smithy.endpoint.EndpointCustomization
import software.amazon.smithy.rust.codegen.client.smithy.generators.OperationCustomization
import software.amazon.smithy.rust.codegen.client.smithy.generators.OperationGenerator
import software.amazon.smithy.rust.codegen.client.smithy.generators.ServiceRuntimePluginCustomization
import software.amazon.smithy.rust.codegen.client.smithy.generators.config.ConfigCustomization
import software.amazon.smithy.rust.codegen.client.smithy.generators.error.ErrorCustomization
import software.amazon.smithy.rust.codegen.core.rustlang.Writable
import software.amazon.smithy.rust.codegen.core.smithy.customize.CombinedCoreCodegenDecorator
import software.amazon.smithy.rust.codegen.core.smithy.customize.CoreCodegenDecorator
import software.amazon.smithy.rust.codegen.core.smithy.generators.SchemaTraitFilter
import software.amazon.smithy.rust.codegen.core.smithy.generators.UnionCustomization
import software.amazon.smithy.rust.codegen.core.smithy.protocols.ProtocolMap
import java.util.ServiceLoader
import java.util.logging.Logger

typealias ClientProtocolMap = ProtocolMap<OperationGenerator, ClientCodegenContext>

/**
 * [ClientCodegenDecorator] allows downstream users to customize code generation.
 *
 * For example, AWS-specific code generation generates customizations required to support
 * AWS services. A different downstream customer may wish to add a different set of derive
 * attributes to the generated classes.
 */
interface ClientCodegenDecorator : CoreCodegenDecorator<ClientCodegenContext, ClientRustSettings> {
    fun authSchemeOptions(
        codegenContext: ClientCodegenContext,
        baseAuthSchemeOptions: List<AuthSchemeOption>,
    ): List<AuthSchemeOption> = baseAuthSchemeOptions

    fun configCustomizations(
        codegenContext: ClientCodegenContext,
        baseCustomizations: List<ConfigCustomization>,
    ): List<ConfigCustomization> = baseCustomizations

    fun operationCustomizations(
        codegenContext: ClientCodegenContext,
        operation: OperationShape,
        baseCustomizations: List<OperationCustomization>,
    ): List<OperationCustomization> = baseCustomizations

    /**
     * Hook to customize generated errors.
     */
    fun errorCustomizations(
        codegenContext: ClientCodegenContext,
        baseCustomizations: List<ErrorCustomization>,
    ): List<ErrorCustomization> = baseCustomizations

    /** Hook to add client-only variants and methods to generated unions. */
    fun unionCustomizations(
        codegenContext: ClientCodegenContext,
        baseCustomizations: List<UnionCustomization>,
    ): List<UnionCustomization> = baseCustomizations

    fun protocols(
        serviceId: ShapeId,
        currentProtocols: ClientProtocolMap,
    ): ClientProtocolMap = currentProtocols

    fun authCustomizations(
        codegenContext: ClientCodegenContext,
        baseCustomizations: List<AuthCustomization>,
    ): List<AuthCustomization> = baseCustomizations

    fun endpointCustomizations(codegenContext: ClientCodegenContext): List<EndpointCustomization> = listOf()

    /**
     * Hook to customize client construction documentation.
     */
    fun clientConstructionDocs(
        codegenContext: ClientCodegenContext,
        baseDocs: Writable,
    ): Writable = baseDocs

    /**
     * Hooks to register additional service-level runtime plugins at codegen time
     */
    fun serviceRuntimePluginCustomizations(
        codegenContext: ClientCodegenContext,
        baseCustomizations: List<ServiceRuntimePluginCustomization>,
    ): List<ServiceRuntimePluginCustomization> = baseCustomizations

    /**
     * Returns true if this decorator needs the client to use the legacy `protocol_serde`
     * serializers and parsers instead of schema serde.
     *
     * Override this when the decorator customizes the legacy generators (for example through
     * `StructuredDataSerializerGenerator`, `JsonSerializerCustomization`, or
     * `CborParserCustomization`) and has no schema-serde equivalent. The schema path ignores
     * those customizations, so without this the generated client would silently drop them.
     *
     * One-way: returning false leaves the decision to `SchemaSerdeAllowlist` and the
     * `disableSchemaSerde` setting. Answer true only for the protocols whose legacy serializers
     * this decorator customizes: a true answer for a client that another decorator requires on
     * schema serde ([requiresSchemaSerde]) fails codegen.
     *
     * `SchemaSerdeAllowlist.usesSchemaSerdeExclusively` calls this many times per build, so the
     * result must be cheap to compute (cache any model scan) and must not depend on anything that
     * changes during code generation. Implementations must not call
     * `usesSchemaSerdeExclusively`, which would recurse.
     */
    fun requiresLegacySerde(codegenContext: ClientCodegenContext): Boolean = false

    /**
     * Returns true if this decorator needs the client to use schema serde, whatever
     * [software.amazon.smithy.rust.codegen.client.smithy.customizations.SchemaSerdeAllowlist] says. A decorator that
     * brings a schema-only protocol through [protocols] answers true for services on that protocol.
     *
     * One-way: it can only turn schema serde on. A client that one decorator requires on schema serde and another
     * requires on legacy serde ([requiresLegacySerde]) fails codegen, as
     * [CombinedClientCodegenDecorator.requiresSchemaSerde] describes. So does setting `disableSchemaSerde` for such
     * a client, because the legacy path would generate another protocol's serializers. A decorator whose protocol
     * does have working legacy serializers can honor the setting by answering false when it is set. Evaluated once
     * per service through [ClientCodegenContext.requiresSchemaSerde].
     */
    fun requiresSchemaSerde(codegenContext: ClientCodegenContext): Boolean = false

    /**
     * Trait IDs to retain in the generated schemas, in addition to [SchemaTraitFilter.DEFAULT_INCLUDED_TRAITS].
     *
     * Traits that are not modeled as a dedicated `Schema` field end up in the schema's `TraitMap`, where a runtime
     * protocol can look them up by ID. The answers of all decorators are unioned, and the resulting filter is built once
     * per codegen run (see [ClientCodegenContext.schemaTraitFilter]).
     */
    fun schemaTraits(codegenContext: ClientCodegenContext): Set<ShapeId> = emptySet()
}

/**
 * [CombinedClientCodegenDecorator] merges the results of multiple decorators into a single decorator.
 *
 * This makes the actual concrete codegen simpler by not needing to deal with multiple separate decorators.
 */
open class CombinedClientCodegenDecorator(decorators: List<ClientCodegenDecorator>) :
    CombinedCoreCodegenDecorator<ClientCodegenContext, ClientRustSettings, ClientCodegenDecorator>(decorators), ClientCodegenDecorator {
    override val name: String
        get() = "CombinedClientCodegenDecorator"
    override val order: Byte
        get() = 0

    override fun authSchemeOptions(
        codegenContext: ClientCodegenContext,
        baseAuthSchemeOptions: List<AuthSchemeOption>,
    ): List<AuthSchemeOption> =
        combineCustomizations(baseAuthSchemeOptions) { decorator, authOptions ->
            decorator.authSchemeOptions(codegenContext, authOptions)
        }

    override fun configCustomizations(
        codegenContext: ClientCodegenContext,
        baseCustomizations: List<ConfigCustomization>,
    ): List<ConfigCustomization> =
        combineCustomizations(baseCustomizations) { decorator, customizations ->
            decorator.configCustomizations(codegenContext, customizations)
        }

    override fun operationCustomizations(
        codegenContext: ClientCodegenContext,
        operation: OperationShape,
        baseCustomizations: List<OperationCustomization>,
    ): List<OperationCustomization> =
        combineCustomizations(baseCustomizations) { decorator, customizations ->
            decorator.operationCustomizations(codegenContext, operation, customizations)
        }

    override fun errorCustomizations(
        codegenContext: ClientCodegenContext,
        baseCustomizations: List<ErrorCustomization>,
    ): List<ErrorCustomization> =
        combineCustomizations(baseCustomizations) { decorator, customizations ->
            decorator.errorCustomizations(codegenContext, customizations)
        }

    override fun unionCustomizations(
        codegenContext: ClientCodegenContext,
        baseCustomizations: List<UnionCustomization>,
    ): List<UnionCustomization> =
        combineCustomizations(baseCustomizations) { decorator, customizations ->
            decorator.unionCustomizations(codegenContext, customizations)
        }

    override fun protocols(
        serviceId: ShapeId,
        currentProtocols: ClientProtocolMap,
    ): ClientProtocolMap =
        combineCustomizations(currentProtocols) { decorator, protocolMap ->
            decorator.protocols(serviceId, protocolMap)
        }

    override fun authCustomizations(
        codegenContext: ClientCodegenContext,
        baseCustomizations: List<AuthCustomization>,
    ): List<AuthCustomization> =
        combineCustomizations(baseCustomizations) { decorator, customizations ->
            decorator.authCustomizations(codegenContext, customizations)
        }

    override fun endpointCustomizations(codegenContext: ClientCodegenContext): List<EndpointCustomization> =
        addCustomizations { decorator -> decorator.endpointCustomizations(codegenContext) }

    override fun clientConstructionDocs(
        codegenContext: ClientCodegenContext,
        baseDocs: Writable,
    ): Writable =
        combineCustomizations(baseDocs) { decorator, customizations ->
            decorator.clientConstructionDocs(codegenContext, customizations)
        }

    override fun serviceRuntimePluginCustomizations(
        codegenContext: ClientCodegenContext,
        baseCustomizations: List<ServiceRuntimePluginCustomization>,
    ): List<ServiceRuntimePluginCustomization> =
        combineCustomizations(baseCustomizations) { decorator, customizations ->
            decorator.serviceRuntimePluginCustomizations(codegenContext, customizations)
        }

    override fun requiresLegacySerde(codegenContext: ClientCodegenContext): Boolean =
        combineCustomizations(false) { decorator, required ->
            required || decorator.requiresLegacySerde(codegenContext)
        }

    /**
     * True if any decorator requires schema serde. A decorator requiring schema serde while another requires legacy
     * serde ([ClientCodegenDecorator.requiresLegacySerde]) is a contradiction that fails codegen, naming both.
     */
    override fun requiresSchemaSerde(codegenContext: ClientCodegenContext): Boolean {
        val requiringSchema =
            addCustomizations { decorator ->
                listOfNotNull(decorator.name.takeIf { decorator.requiresSchemaSerde(codegenContext) })
            }
        if (requiringSchema.isEmpty()) {
            return false
        }
        val requiringLegacy =
            addCustomizations { decorator ->
                listOfNotNull(decorator.name.takeIf { decorator.requiresLegacySerde(codegenContext) })
            }
        if (requiringLegacy.isNotEmpty()) {
            throw CodegenException(
                "Conflicting serde requirements for service `${codegenContext.serviceShape.id}`: " +
                    "decorator(s) ${requiringSchema.joinToString { "`$it`" }} require schema serde, " +
                    "while decorator(s) ${requiringLegacy.joinToString { "`$it`" }} require legacy serde.",
            )
        }
        return true
    }

    /** The union of every decorator's [ClientCodegenDecorator.schemaTraits]. */
    override fun schemaTraits(codegenContext: ClientCodegenContext): Set<ShapeId> =
        addCustomizations { decorator -> decorator.schemaTraits(codegenContext).toList() }.toSet()

    companion object {
        fun fromClasspath(
            context: PluginContext,
            vararg extras: ClientCodegenDecorator,
            logger: Logger = Logger.getLogger("RustClientCodegenSPILoader"),
        ): CombinedClientCodegenDecorator {
            val decorators =
                ServiceLoader.load(
                    ClientCodegenDecorator::class.java,
                    context.pluginClassLoader.orElse(ClientCodegenDecorator::class.java.classLoader),
                )

            val filteredDecorators =
                decorators.asSequence()
                    .onEach { logger.info("Discovered Codegen Decorator: ${it.javaClass.name}") }
                    .filter { it.classpathDiscoverable() }
                    .onEach { logger.info("Adding Codegen Decorator: ${it.javaClass.name}") }
                    .toList()
            return CombinedClientCodegenDecorator(filteredDecorators + extras)
        }
    }
}
