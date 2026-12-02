/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk

import software.amazon.smithy.model.knowledge.OperationIndex
import software.amazon.smithy.model.shapes.OperationShape
import software.amazon.smithy.model.shapes.StructureShape
import software.amazon.smithy.rust.codegen.client.smithy.ClientCodegenContext
import software.amazon.smithy.rust.codegen.client.smithy.customize.ClientCodegenDecorator
import software.amazon.smithy.rust.codegen.client.smithy.generators.OperationCustomization
import software.amazon.smithy.rust.codegen.client.smithy.generators.OperationSection
import software.amazon.smithy.rust.codegen.core.rustlang.Writable
import software.amazon.smithy.rust.codegen.core.rustlang.rust
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.rustlang.writable
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType

class RetryClassifierDecorator : ClientCodegenDecorator {
    override val name: String = "RetryPolicy"
    override val order: Byte = 0

    override fun operationCustomizations(
        codegenContext: ClientCodegenContext,
        operation: OperationShape,
        baseCustomizations: List<OperationCustomization>,
    ): List<OperationCustomization> =
        baseCustomizations +
            OperationRetryClassifiersFeature(codegenContext, operation)
}

class OperationRetryClassifiersFeature(
    private val codegenContext: ClientCodegenContext,
    val operation: OperationShape,
) : OperationCustomization() {
    override fun section(section: OperationSection) =
        when (section) {
            is OperationSection.AdditionalRuntimePlugins ->
                writable {
                    section.addOperationRuntimePlugin(this, awsErrorCodeClassifierPlugin(codegenContext, operation))
                }

            else -> emptySection
        }
}

/**
 * Returns an operation runtime plugin that registers `AwsErrorCodeClassifier` for [operation].
 * [builderCalls] adds calls on the classifier builder, such as `.transient_errors(..)`.
 *
 * The plugin is rendered in `operation_runtime_plugins`, where `client_config` is in scope. The
 * classifier retries invalid credential errors only at `BehaviorVersion::v2026_12_08` and later.
 * Clients on older behavior versions do not retry them.
 */
fun awsErrorCodeClassifierPlugin(
    codegenContext: ClientCodegenContext,
    operation: OperationShape,
    builderCalls: Writable = writable {},
): Writable {
    val runtimeConfig = codegenContext.runtimeConfig
    val codes = invalidCredentialErrors(codegenContext, operation).joinToString(", ") { "\"$it\"" }
    return writable {
        rustTemplate(
            """
            #{StaticRuntimePlugin}::new().with_runtime_components(
                #{RuntimeComponentsBuilder}::new("AwsErrorCodeClassifier").with_retry_classifier(
                    #{AwsErrorCodeClassifier}::<#{OperationError}>::builder()#{builder_calls}
                        .invalid_credential_errors(
                            if client_config
                                .behavior_version
                                .is_some_and(|bv| bv.is_at_least(#{BehaviorVersion}::v2026_12_08()))
                            {
                                &[$codes] as &[&'static str]
                            } else {
                                &[]
                            },
                        )
                        .build(),
                ),
            )
            """,
            "StaticRuntimePlugin" to
                RuntimeType.smithyRuntimeApiClient(runtimeConfig)
                    .resolve("client::runtime_plugin::StaticRuntimePlugin"),
            "RuntimeComponentsBuilder" to RuntimeType.runtimeComponentsBuilder(runtimeConfig),
            "AwsErrorCodeClassifier" to
                AwsRuntimeType.awsRuntime(runtimeConfig).resolve("retries::classifiers::AwsErrorCodeClassifier"),
            "OperationError" to codegenContext.symbolProvider.symbolForOperationError(operation),
            "BehaviorVersion" to
                RuntimeType.smithyRuntimeApiClient(runtimeConfig)
                    .resolve("client::behavior_version::BehaviorVersion"),
            "builder_calls" to builderCalls,
        )
    }
}

// Mirrors `INVALID_CREDENTIAL_ERRORS` in `aws-runtime/src/retries/classifiers.rs`. Keep the two
// lists in sync.
private val INVALID_CREDENTIAL_ERRORS = listOf("ExpiredToken", "ExpiredTokenException")

/**
 * Returns the invalid credential error codes for [operation].
 *
 * A code that the operation models describes a failure unrelated to the signing credentials, such
 * as an expired token in the request input. New credentials cannot fix that failure, so the code
 * is dropped from the list. The operation's errors include errors declared on the service. Each
 * error's code is the wire code that the protocol's deserializer matches.
 */
private fun invalidCredentialErrors(
    codegenContext: ClientCodegenContext,
    operation: OperationShape,
): List<String> {
    val errorCode = { error: StructureShape ->
        codegenContext.protocolImpl?.httpBindingResolver?.errorCode(error) ?: error.id.name
    }
    val modeledCodes =
        OperationIndex.of(codegenContext.model)
            .getErrors(operation, codegenContext.serviceShape)
            .map(errorCode)
            .toSet()
    return INVALID_CREDENTIAL_ERRORS.filterNot { it in modeledCodes }
}

/**
 * Returns a `.invalid_credential_errors(..)` builder call for [operation], or null when the
 * operation models none of the invalid credential error codes.
 */
fun invalidCredentialErrorsOverride(
    codegenContext: ClientCodegenContext,
    operation: OperationShape,
): Writable? {
    val remaining = invalidCredentialErrors(codegenContext, operation)
    if (remaining.size == INVALID_CREDENTIAL_ERRORS.size) {
        return null
    }
    val codes = remaining.joinToString(", ") { "\"$it\"" }
    return writable { rust(".invalid_credential_errors(&[$codes] as &[&'static str])") }
}
