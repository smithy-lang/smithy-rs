/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy

import software.amazon.smithy.model.Model
import software.amazon.smithy.model.shapes.ServiceShape
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.rust.codegen.client.smithy.customize.ClientCodegenDecorator
import software.amazon.smithy.rust.codegen.client.smithy.generators.ClientBuilderInstantiator
import software.amazon.smithy.rust.codegen.core.smithy.CodegenContext
import software.amazon.smithy.rust.codegen.core.smithy.CodegenTarget
import software.amazon.smithy.rust.codegen.core.smithy.ModuleDocProvider
import software.amazon.smithy.rust.codegen.core.smithy.RustSymbolProvider
import software.amazon.smithy.rust.codegen.core.smithy.generators.BuilderInstantiator
import software.amazon.smithy.rust.codegen.core.smithy.generators.SchemaTraitFilter
import software.amazon.smithy.rust.codegen.core.smithy.protocols.Protocol

/**
 * [ClientCodegenContext] contains code-generation context that is _specific_ to the [RustClientCodegenPlugin] plugin
 * from the `codegen-client` subproject.
 *
 * It inherits from [CodegenContext], which contains code-generation context that is common to _all_ smithy-rs plugins.
 */
data class ClientCodegenContext(
    override val model: Model,
    override val symbolProvider: RustSymbolProvider,
    override val moduleDocProvider: ModuleDocProvider?,
    override val serviceShape: ServiceShape,
    override val protocol: ShapeId,
    override val settings: ClientRustSettings,
    // Expose the `rootDecorator`, enabling customizations to compose by referencing information from the root codegen
    // decorator
    val rootDecorator: ClientCodegenDecorator,
    val protocolImpl: Protocol? = null,
) : CodegenContext(
        model, symbolProvider, moduleDocProvider, serviceShape, protocol, settings, CodegenTarget.CLIENT,
    ) {
    val enableUserConfigurableRuntimePlugins: Boolean get() = settings.codegenConfig.enableUserConfigurableRuntimePlugins

    // Both lazies are evaluated once per context, after the last `copy()` of the visitor's setup (a `copy()` resets a
    // `by lazy` delegate), so every schema of the run agrees on them.

    /** The root decorator's [ClientCodegenDecorator.requiresSchemaSerde] answer, which is a per-service constant. */
    val requiresSchemaSerde: Boolean by lazy { rootDecorator.requiresSchemaSerde(this) }

    /**
     * The trait filter every schema generated for this service is rendered with: the
     * [SchemaTraitFilter.DEFAULT_INCLUDED_TRAITS] plus whatever [ClientCodegenDecorator.schemaTraits] contributes.
     */
    override val schemaTraitFilter: SchemaTraitFilter by lazy {
        SchemaTraitFilter(model, rootDecorator.schemaTraits(this))
    }

    override fun builderInstantiator(): BuilderInstantiator {
        return ClientBuilderInstantiator(this)
    }
}
