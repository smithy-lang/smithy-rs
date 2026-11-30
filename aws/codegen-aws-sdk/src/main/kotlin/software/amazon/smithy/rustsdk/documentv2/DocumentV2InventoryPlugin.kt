/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk.documentv2

import software.amazon.smithy.build.PluginContext
import software.amazon.smithy.rust.codegen.client.smithy.RustClientCodegenPlugin
import software.amazon.smithy.rust.codegen.client.smithy.customize.ClientCodegenDecorator
import software.amazon.smithy.rust.codegen.client.testutil.ClientDecoratableBuildPlugin

/**
 * A smithy-build plugin that writes a client's [DocumentV2ProjectionInventory] to `document-v2-inventory.json`,
 * instead of generating the client.
 *
 * It takes the same settings as `rust-client-codegen` and builds the same codegen context, with the same classpath
 * decorators, so `aws/sdk` can run it over the projections it generates the SDK from. See the `documentV2Inventory`
 * task in `aws/sdk/build.gradle.kts`.
 */
class DocumentV2InventoryPlugin : ClientDecoratableBuildPlugin() {
    override fun getName(): String = NAME

    override fun executeWithDecorator(
        context: PluginContext,
        vararg decorator: ClientCodegenDecorator,
    ) {
        val codegenContext = RustClientCodegenPlugin().codegenContext(context, *decorator)
        val inventory = DocumentV2InventoryCollector.collect(codegenContext)
        context.fileManifest.writeFile(FILE_NAME, DocumentV2InventoryJson.print(inventory.toNode()))
    }

    companion object {
        const val NAME = "rust-document-v2-inventory"
        const val FILE_NAME = "document-v2-inventory.json"
    }
}
