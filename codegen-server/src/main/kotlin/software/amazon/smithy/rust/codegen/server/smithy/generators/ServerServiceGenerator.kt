/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.server.smithy.generators

import software.amazon.smithy.model.knowledge.TopDownIndex
import software.amazon.smithy.model.neighbor.Walker
import software.amazon.smithy.model.node.Node
import software.amazon.smithy.model.shapes.OperationShape
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.model.shapes.StringShape
import software.amazon.smithy.model.traits.PatternTrait
import software.amazon.smithy.rust.codegen.core.rustlang.RustReservedWords
import software.amazon.smithy.rust.codegen.core.rustlang.RustWriter
import software.amazon.smithy.rust.codegen.core.rustlang.Writable
import software.amazon.smithy.rust.codegen.core.rustlang.documentShape
import software.amazon.smithy.rust.codegen.core.rustlang.join
import software.amazon.smithy.rust.codegen.core.rustlang.rust
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.rustlang.writable
import software.amazon.smithy.rust.codegen.core.smithy.HttpVersion
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.util.dq
import software.amazon.smithy.rust.codegen.core.util.findStreamingMember
import software.amazon.smithy.rust.codegen.core.util.hasTrait
import software.amazon.smithy.rust.codegen.core.util.inputShape
import software.amazon.smithy.rust.codegen.core.util.letIf
import software.amazon.smithy.rust.codegen.core.util.outputShape
import software.amazon.smithy.rust.codegen.core.util.toPascalCase
import software.amazon.smithy.rust.codegen.core.util.toSnakeCase
import software.amazon.smithy.rust.codegen.server.smithy.ServerCargoDependency
import software.amazon.smithy.rust.codegen.server.smithy.ServerCodegenContext
import software.amazon.smithy.rust.codegen.server.smithy.ServerRuntimeType
import software.amazon.smithy.rust.codegen.server.smithy.ServerRustSettings
import software.amazon.smithy.rust.codegen.server.smithy.customizations.ServerServiceSchemaGenerator
import software.amazon.smithy.rust.codegen.server.smithy.generators.protocol.ServerProtocol
import software.amazon.smithy.rust.codegen.server.smithy.ServerRustModule.Error as ErrorModule
import software.amazon.smithy.rust.codegen.server.smithy.ServerRustModule.Input as InputModule
import software.amazon.smithy.rust.codegen.server.smithy.ServerRustModule.Output as OutputModule

class ServerServiceGenerator(
    private val codegenContext: ServerCodegenContext,
    private val protocol: ServerProtocol,
    private val isConfigBuilderFallible: Boolean,
    private val protocolRegistries: List<RuntimeType> = emptyList(),
    private val additionalStreamingOperations: Set<software.amazon.smithy.model.shapes.ShapeId> = emptySet(),
    private val protocolMarkerTypes: Map<ShapeId, RuntimeType> = emptyMap(),
) {
    private val runtimeConfig = codegenContext.runtimeConfig
    private val smithyHttpServer = ServerCargoDependency.smithyHttpServer(runtimeConfig).toType()
    private val codegenScope =
        arrayOf(
            "Bytes" to RuntimeType.Bytes,
            "Http" to RuntimeType.http(runtimeConfig),
            "SmithyHttp" to RuntimeType.smithyHttp(runtimeConfig),
            "HttpBody" to RuntimeType.httpBody(runtimeConfig),
            "SmithyHttpServer" to smithyHttpServer,
            "SchemaShapeId" to RuntimeType.smithySchema(runtimeConfig).resolve("ShapeId"),
            "Tower" to ServerCargoDependency.tower(codegenContext).toType(),
            *RuntimeType.preludeScope,
        )
    private val model = codegenContext.model
    private val symbolProvider = codegenContext.symbolProvider
    private val crateName = codegenContext.moduleUseName()

    private val service = codegenContext.serviceShape
    private val serviceId = service.id
    private val serviceName = serviceId.name.toPascalCase()
    private val builderName = "${serviceName}Builder"
    private val schemaSerde = codegenContext.usesSchemaHttpSerde
    private val supportsStandardMetrics = codegenContext.supportsStandardMetrics

    /** Renders `text` only if the service supports standard metrics. */
    private fun metricsOnly(text: String) = if (supportsStandardMetrics) text else ""

    /** Wraps the service type `ty` in `MetricsService` if the service supports standard metrics. */
    private fun withMetricsService(ty: String) =
        if (supportsStandardMetrics) "#{SmithyHttpServer}::metrics::MetricsService<$ty>" else ty

    /** Wraps the service expression `expr` in `MetricsService` if the service supports standard metrics. */
    private fun intoMetricsService(expr: String) =
        if (supportsStandardMetrics) {
            "#{SmithyHttpServer}::metrics::MetricsService::new::<$serviceName>($expr, self.standard_metrics_enabled)"
        } else {
            expr
        }

    /**
     * The associated function constructing a generated serde protocol router from the route entries emitted by
     * [emitRouteEntries]. `aws-smithy-http-server` routers record each route's operation for standard metrics.
     */
    private val routerConstructor = if (supportsStandardMetrics) "from_routes" else "from_iter"

    /**
     * The request body type the builder's routes receive. `MetricsService` converts request bodies to `RequestBody`,
     * so with standard metrics it is fixed; otherwise, the builder is generic over it.
     */
    private val routeBody = if (supportsStandardMetrics) "#{SmithyHttpServer}::body::RequestBody" else "Body"

    /** The builder constructors' type parameter for [routeBody], if it is generic. */
    private val routeBodyParam = if (supportsStandardMetrics) "" else "Body,"

    /** The route type in the documentation examples of the legacy (non-schema) service type. */
    private val defaultRoute =
        if (supportsStandardMetrics) "#{SmithyHttpServer}::routing::Route<$routeBody>" else "#{SmithyHttpServer}::routing::Route"

    /** The route type in the default type of the legacy (non-schema) service. */
    private val defaultServiceRoute =
        if (supportsStandardMetrics) {
            "#{SmithyHttpServer}::routing::Route<$routeBody>"
        } else {
            "#{SmithyHttpServer}::routing::Route<#{SmithyHttpServer}::body::BoxBody>"
        }

    /** The legacy (non-schema) routing service type, routing to `route`. */
    private fun legacyRoutingService(route: String) =
        "#{SmithyHttpServer}::routing::RoutingService<#{Router}<$route>, #{Protocol}>"

    private val shapeIdType =
        if (schemaSerde) {
            "#{SchemaShapeId}<'static>"
        } else {
            "#{SmithyHttpServer}::shape_id::ShapeId"
        }

    /**
     * The erased per-operation handler type. The schema router shares one handler set across
     * threads, so its routes (and everything wrapped into them) must be `Sync`; the generated serde protocol
     * routers keep the non-`Sync` [`Route`] so existing handlers, plugins and layers still compile.
     */
    private val routeType =
        if (schemaSerde) {
            "#{SmithyHttpServer}::routing::SyncRoute"
        } else {
            "#{SmithyHttpServer}::routing::Route"
        }
    private val syncBound =
        if (schemaSerde) {
            " + Sync"
        } else {
            ""
        }

    private fun streams(operation: OperationShape): Boolean =
        operation.id in additionalStreamingOperations ||
            operation.inputShape(model).findStreamingMember(model) != null ||
            operation.outputShape(model).findStreamingMember(model) != null

    /** On the schema path every operation runs on one of the two schema plugins; nothing uses the generated serde upgrade. */
    private fun upgradePlugin(operation: OperationShape): RuntimeType =
        smithyHttpServer.resolve(
            when {
                !schemaSerde -> "operation::UpgradePlugin"
                streams(operation) -> "operation::DynStreamingUpgradePlugin"
                else -> "operation::DynUpgradePlugin"
            },
        )

    /** Calculate all `operationShape`s contained within the `ServiceShape`. */
    private val index = TopDownIndex.of(codegenContext.model)
    private val operations = index.getContainedOperations(codegenContext.serviceShape).toSortedSet(compareBy { it.id })

    /** Associate each operation with the corresponding field names in the builder struct. */
    private val builderFieldNames =
        operations.associateWith { RustReservedWords.escapeIfNeeded(symbolProvider.toSymbol(it).name.toSnakeCase()) }
            .toSortedMap(
                compareBy { it.id },
            )

    /** Associate each operation with the name of the corresponding Zero-Sized Type (ZST) struct name. */
    private val operationStructNames = operations.associateWith { symbolProvider.toSymbol(it).name.toPascalCase() }

    /** A `Writable` block of "field: Type" for the builder. */
    private val builderFields =
        builderFieldNames.values.map { name -> "$name: Option<$routeType<Body>>" }

    /** The name of the local private module containing the functions that return the request for each operation */
    private val requestSpecsModuleName = "request_specs"

    private val usedRequestSpecFunctionNames = mutableSetOf<String>()

    /**
     * Associate each operation with the functions that return its request spec(s).
     *
     * All protocols contribute one primary spec via [ServerProtocol.serverRouterRequestSpec].
     * AWS JSON and RPC v2 CBOR may additionally register capitalized aliases through
     * [ServerProtocol.additionalRouterRequestSpecAliases], gated by their routing settings.
     */
    private val requestSpecMap: Map<OperationShape, List<Pair<String, Writable>>> =
        if (schemaSerde) {
            emptyMap()
        } else {
            operations.associateWith { operationShape ->
                val operationName = symbolProvider.toSymbol(operationShape).name
                val requestSpecModule = smithyHttpServer.resolve("routing::request_spec")
                val primarySpec =
                    protocol.serverRouterRequestSpec(operationShape, operationName, serviceId.name, requestSpecModule)
                val aliasSpecs = protocol.additionalRouterRequestSpecAliases(operationShape, serviceId.name)
                val specs = listOf(primarySpec) + aliasSpecs
                val baseFunctionName = RustReservedWords.escapeIfNeeded(operationName.toSnakeCase())
                specs.mapIndexed { index, spec ->
                    val functionName = allocateRequestSpecFunctionName(baseFunctionName, index)
                    val functionBody =
                        writable {
                            rustTemplate(
                                """
                                fn $functionName() -> #{SpecType} {
                                    #{Spec:W}
                                }
                                """,
                                "Spec" to spec,
                                "SpecType" to protocol.serverRouterRequestSpecType(requestSpecModule),
                            )
                        }
                    Pair(functionName, functionBody)
                }
            }
        }

    private fun allocateRequestSpecFunctionName(
        baseFunctionName: String,
        specIndex: Int,
    ): String {
        val preferredName =
            when (specIndex) {
                0 -> baseFunctionName
                1 -> "${baseFunctionName}_alias"
                else -> "${baseFunctionName}_alias_$specIndex"
            }
        return generateUniqueRequestSpecFunctionName(preferredName)
    }

    private fun generateUniqueRequestSpecFunctionName(preferredName: String): String {
        var collisionIndex = 0
        while (true) {
            val candidate = if (collisionIndex == 0) preferredName else "${preferredName}_$collisionIndex"
            if (usedRequestSpecFunctionNames.add(candidate)) {
                return candidate
            }
            collisionIndex += 1
        }
    }

    /**
     * Model plugins have already run; upgrade to HTTP and apply the HTTP plugins. On the schema path
     * the upgrade reads the operation's request-body limits from the routed request, so the route
     * can be built at registration.
     */
    private fun configureHandler(
        operation: OperationShape,
        fieldName: String,
    ): Writable =
        writable {
            rustTemplate(
                """
                let svc = #{UpgradePlugin}::<UpgradeExtractors>::new()#{WithRequestBodyReadTimeout}.apply(svc);
                let svc = self.http_plugin.apply(svc);
                self.${fieldName}_custom(svc)
                """,
                "UpgradePlugin" to upgradePlugin(operation),
                "WithRequestBodyReadTimeout" to
                    writable {
                        if (!schemaSerde && operation.id !in codegenContext.settings.requestBodyReadTimeouts.streamingOperationIds) {
                            val operationId = operation.id.toString().replace("#", "##")
                            rustTemplate(
                                """
                            .with_request_body_read_timeout(
                                #{RequestBodyConfig}.read_timeout.unwrap_or_default(),
                                "$operationId",
                            )
                            """,
                                "RequestBodyConfig" to ServerServiceConfigGenerator(codegenContext).requestBodyConfig(operation.id),
                            )
                        }
                    },
                *codegenScope,
            )
        }

    /** A `Writable` block containing all the `Handler` and `Operation` setters for the builder. */
    private fun builderSetters(): Writable =
        writable {
            for ((operationShape, structName) in operationStructNames) {
                val fieldName = builderFieldNames.getValue(operationShape)
                val docHandler = DocHandlerGenerator(codegenContext, operationShape, "handler", "///")
                val handler = docHandler.docSignature()
                val handlerFixed = docHandler.docFixedSignature()
                val unwrapConfigBuilder =
                    if (isConfigBuilderFallible) {
                        ".expect(\"config failed to build\")"
                    } else {
                        ""
                    }

                rustTemplate(
                    """
                    /// Sets the [`$structName`](crate::operation_shape::$structName) operation.
                    ///
                    /// This should be an async function satisfying the [`Handler`](#{SmithyHttpServer}::operation::Handler) trait.
                    /// See the [operation module documentation](#{SmithyHttpServer}::operation) for more information.
                    ///
                    /// ## Example
                    ///
                    /// ```no_run
                    /// use $crateName::{$serviceName, ${serviceName}Config};
                    ///
                    #{HandlerImports:W}
                    ///
                    #{Handler:W}
                    ///
                    /// let config = ${serviceName}Config::builder().build()$unwrapConfigBuilder;
                    /// let app = $serviceName::builder(config)
                    ///     .$fieldName(handler)
                    ///     /* Set other handlers */
                    ///     .build()
                    ///     .unwrap();
                    /// ## let app: ${if (schemaSerde) {
                        serviceName
                    } else {
                        "$serviceName<${withMetricsService(legacyRoutingService(defaultRoute))}>"
                    }} = app;
                    /// ```
                    ///
                    pub fn $fieldName<HandlerType, HandlerExtractors, UpgradeExtractors>(self, handler: HandlerType) -> Self
                    where
                        HandlerType: #{SmithyHttpServer}::operation::Handler<crate::operation_shape::$structName, HandlerExtractors>,

                        ModelPl: #{SmithyHttpServer}::plugin::Plugin<
                            $serviceName<L>,
                            crate::operation_shape::$structName,
                            #{SmithyHttpServer}::operation::IntoService<crate::operation_shape::$structName, HandlerType>
                        >,
                        #{UpgradePlugin}::<UpgradeExtractors>: #{SmithyHttpServer}::plugin::Plugin<
                            $serviceName<L>,
                            crate::operation_shape::$structName,
                            ModelPl::Output
                        >,
                        HttpPl: #{SmithyHttpServer}::plugin::Plugin<
                            $serviceName<L>,
                            crate::operation_shape::$structName,
                            <
                                #{UpgradePlugin}::<UpgradeExtractors>
                                as #{SmithyHttpServer}::plugin::Plugin<
                                    $serviceName<L>,
                                    crate::operation_shape::$structName,
                                    ModelPl::Output
                                >
                            >::Output
                        >,

                        HttpPl::Output: #{Tower}::Service<#{Http}::Request<Body>, Response = #{Http}::Response<#{SmithyHttpServer}::body::BoxBody>, Error = ::std::convert::Infallible> + Clone + Send$syncBound + 'static,
                        <HttpPl::Output as #{Tower}::Service<#{Http}::Request<Body>>>::Future: Send + 'static,

                    {
                        use #{SmithyHttpServer}::operation::OperationShapeExt;
                        use #{SmithyHttpServer}::plugin::Plugin;
                        let svc = crate::operation_shape::$structName::from_handler(handler);
                        let svc = self.model_plugin.apply(svc);
                        #{ConfigureHandler}
                    }

                    /// Sets the [`$structName`](crate::operation_shape::$structName) operation.
                    ///
                    /// This should be an async function satisfying the [`Handler`](#{SmithyHttpServer}::operation::Handler) trait.
                    /// See the [operation module documentation](#{SmithyHttpServer}::operation) for more information.
                    ///
                    /// ## Example
                    ///
                    /// ```no_run
                    /// use $crateName::{$serviceName, ${serviceName}Config};
                    ///
                    #{HandlerImports:W}
                    ///
                    #{HandlerFixed:W}
                    ///
                    /// let config = ${serviceName}Config::builder().build()$unwrapConfigBuilder;
                    /// let svc = #{Tower}::util::service_fn(handler);
                    /// let app = $serviceName::builder(config)
                    ///     .${fieldName}_service(svc)
                    ///     /* Set other handlers */
                    ///     .build()
                    ///     .unwrap();
                    /// ## let app: ${if (schemaSerde) {
                        serviceName
                    } else {
                        "$serviceName<${withMetricsService(legacyRoutingService(defaultRoute))}>"
                    }} = app;
                    /// ```
                    ///
                    pub fn ${fieldName}_service<S, ServiceExtractors, UpgradeExtractors>(self, service: S) -> Self
                    where
                        S: #{SmithyHttpServer}::operation::OperationService<crate::operation_shape::$structName, ServiceExtractors>,

                        ModelPl: #{SmithyHttpServer}::plugin::Plugin<
                            $serviceName<L>,
                            crate::operation_shape::$structName,
                            #{SmithyHttpServer}::operation::Normalize<crate::operation_shape::$structName, S>
                        >,
                        #{UpgradePlugin}::<UpgradeExtractors>: #{SmithyHttpServer}::plugin::Plugin<
                            $serviceName<L>,
                            crate::operation_shape::$structName,
                            ModelPl::Output
                        >,
                        HttpPl: #{SmithyHttpServer}::plugin::Plugin<
                            $serviceName<L>,
                            crate::operation_shape::$structName,
                            <
                                #{UpgradePlugin}::<UpgradeExtractors>
                                as #{SmithyHttpServer}::plugin::Plugin<
                                    $serviceName<L>,
                                    crate::operation_shape::$structName,
                                    ModelPl::Output
                                >
                            >::Output
                        >,

                        HttpPl::Output: #{Tower}::Service<#{Http}::Request<Body>, Response = #{Http}::Response<#{SmithyHttpServer}::body::BoxBody>, Error = ::std::convert::Infallible> + Clone + Send$syncBound + 'static,
                        <HttpPl::Output as #{Tower}::Service<#{Http}::Request<Body>>>::Future: Send + 'static,

                    {
                        use #{SmithyHttpServer}::operation::OperationShapeExt;
                        use #{SmithyHttpServer}::plugin::Plugin;
                        let svc = crate::operation_shape::$structName::from_service(service);
                        let svc = self.model_plugin.apply(svc);
                        #{ConfigureHandler}
                    }

                    /// Sets the [`$structName`](crate::operation_shape::$structName) to a custom [`Service`](tower::Service).
                    /// not constrained by the Smithy contract.
                    fn ${fieldName}_custom<S>(mut self, svc: S) -> Self
                    where
                        S: #{Tower}::Service<#{Http}::Request<Body>, Response = #{Http}::Response<#{SmithyHttpServer}::body::BoxBody>, Error = ::std::convert::Infallible> + Clone + Send$syncBound + 'static,
                        S::Future: Send + 'static,
                    {
                        self.$fieldName = Some($routeType::new(svc));
                        self
                    }
                    """,
                    "Router" to (
                        if (schemaSerde) {
                            smithyHttpServer.resolve("schema::routing::MultiProtocolRoutingService")
                        } else {
                            protocol.routerType()
                        }
                    ),
                    "Protocol" to protocol.markerStruct(),
                    "Handler" to handler,
                    "HandlerFixed" to handlerFixed,
                    "HandlerImports" to handlerImports(crateName, operations),
                    "UpgradePlugin" to upgradePlugin(operationShape),
                    "ConfigureHandler" to configureHandler(operationShape, fieldName),
                    *codegenScope,
                )

                // Adds newline between setters.
                rust("")
            }
        }

    /**
     * Emits route entries for an operation's request specs, handling clone vs move semantics.
     *
     * For operations with a single route spec (most protocols, or UpperCamelCase RpcV2Cbor ops),
     * the handler is moved. For operations with multiple specs (RpcV2Cbor dual-route), earlier
     * specs clone the handler and only the last spec moves it.
     *
     * This keeps single-route generated code byte-identical to before and deduplicates the
     * clone-vs-move logic between buildMethod() and buildUncheckedMethod().
     *
     * @param specFunctions List of (functionName, Writable) for this operation's route specs
     * @param emitHandlerExpr Lambda that emits the handler expression (different for build vs build_unchecked)
     */
    private fun RustWriter.emitRouteEntries(
        specFunctions: List<Pair<String, Writable>>,
        operationStructName: String,
        emitHandlerExpr: RustWriter.(isClone: Boolean) -> Unit,
    ) {
        // Register all route specs for this operation (may be multiple for RpcV2Cbor dual-route).
        // Use move semantics for the last (or only) spec; clone only when there are earlier specs.
        specFunctions.forEachIndexed { index, (specBuilderFunctionName, _) ->
            val isLast = index == specFunctions.size - 1
            rust("($requestSpecsModuleName::$specBuilderFunctionName(), ")
            if (supportsStandardMetrics) {
                rustTemplate(
                    "<crate::operation_shape::$operationStructName as #{SmithyHttpServer}::operation::OperationShape>::ID, ",
                    "SmithyHttpServer" to smithyHttpServer,
                )
            }
            emitHandlerExpr(!isLast)
            rust("),")
        }
    }

    private fun buildMethod(): Writable =
        if (schemaSerde) {
            schemaBuildMethod(false)
        } else {
            writable {
                val missingOperationsVariableName = "missing_operation_names"
                val expectMessageVariableName = "unexpected_error_msg"

                val nullabilityChecks =
                    writable {
                        for (operationShape in operations) {
                            val fieldName = builderFieldNames.getValue(operationShape)
                            val operationZstTypeName = operationStructNames[operationShape]!!
                            rust(
                                """
                                if self.$fieldName.is_none() {
                                    $missingOperationsVariableName.insert(crate::operation_shape::$operationZstTypeName::ID, ".$fieldName()");
                                }
                                """,
                            )
                        }
                    }
                val routesArrayElements =
                    writable {
                        for (operationShape in operations) {
                            val fieldName = builderFieldNames.getValue(operationShape)
                            val specFunctions = requestSpecMap.getValue(operationShape)
                            emitRouteEntries(specFunctions, operationStructNames.getValue(operationShape)) { isClone ->
                                val accessor =
                                    if (isClone) {
                                        "self.$fieldName.clone()"
                                    } else {
                                        "self.$fieldName"
                                    }

                                rust("$accessor.expect($expectMessageVariableName)")
                            }
                        }
                    }

                rustTemplate(
                    """
                    /// Constructs a [`$serviceName`] from the arguments provided to the builder.
                    ///
                    /// Forgetting to register a handler for one or more operations will result in an error.
                    ///
                    /// Check out [`$builderName::build_unchecked`] if you'd prefer the service to return status code 500 when an
                    /// unspecified route is requested.
                    pub fn build(self) -> #{Result}<
                        $serviceName<${withMetricsService(legacyRoutingService("L::Service"))}>,
                        MissingOperationsError,
                    >
                    where
                        L: #{Tower}::Layer<#{SmithyHttpServer}::routing::Route<Body>>,
                    {
                        let router = {
                            use #{SmithyHttpServer}::operation::OperationShape;
                            let mut $missingOperationsVariableName = std::collections::HashMap::new();
                            #{NullabilityChecks:W}
                            if !$missingOperationsVariableName.is_empty() {
                                return Err(MissingOperationsError {
                                    operation_names2setter_methods: $missingOperationsVariableName,
                                });
                            }
                            let $expectMessageVariableName = "this should never panic since we are supposed to check beforehand that a handler has been registered for this operation; please file a bug report under https://github.com/smithy-lang/smithy-rs/issues";

                            #{PatternInitializations:W}

                            #{Router}::$routerConstructor([#{RoutesArrayElements:W}])
                        };
                        let svc = #{SmithyHttpServer}::routing::RoutingService::new(router);
                        let svc = svc.map(|s| s.layer(self.layer));
                        let svc = ${intoMetricsService("svc")};
                        Ok($serviceName { svc })
                    }
                    """,
                    *codegenScope,
                    "Protocol" to protocol.markerStruct(),
                    "Router" to protocol.routerType(),
                    "NullabilityChecks" to nullabilityChecks,
                    "RoutesArrayElements" to routesArrayElements,
                    "PatternInitializations" to patternInitializations(),
                    *RuntimeType.preludeScope,
                )
            }
        }

    /**
     * Renders `PatternString::compile_regex()` function calls for every
     * `@pattern`-constrained string shape in the service closure.
     */
    @Suppress("DEPRECATION")
    private fun patternInitializations(): Writable {
        val patterns =
            Walker(model).walkShapes(service)
                .filter { shape -> shape is StringShape && shape.hasTrait<PatternTrait>() && !shape.hasTrait<software.amazon.smithy.model.traits.EnumTrait>() }
                .map { shape -> codegenContext.constrainedShapeSymbolProvider.toSymbol(shape) }
                .map { symbol ->
                    writable {
                        rustTemplate("#{Type}::compile_regex();", "Type" to symbol)
                    }
                }

        patterns.letIf(patterns.isNotEmpty()) {
            val docs = listOf(writable { rust("// Eagerly initialize regexes for `@pattern` strings.") })

            docs + patterns
        }

        return patterns.join("")
    }

    private fun buildUncheckedMethod(): Writable =
        if (schemaSerde) {
            schemaBuildMethod(true)
        } else {
            writable {
                val pairs =
                    writable {
                        for (operationShape in operations) {
                            val fieldName = builderFieldNames.getValue(operationShape)
                            val specFunctions = requestSpecMap.getValue(operationShape)
                            val operationStructName = operationStructNames.getValue(operationShape)
                            emitRouteEntries(specFunctions, operationStructName) { isClone ->
                                val accessor =
                                    if (isClone) {
                                        "self.$fieldName.clone()"
                                    } else {
                                        "self.$fieldName"
                                    }

                                rustTemplate(
                                    """
                                    $accessor.unwrap_or_else(|| {
                                        let svc = #{SmithyHttpServer}::operation::MissingFailure::<#{Protocol}>::default();
                                        #{SmithyHttpServer}::routing::Route::new(svc)
                                    })
                                    """,
                                    "SmithyHttpServer" to smithyHttpServer,
                                    "Protocol" to protocol.markerStruct(),
                                )
                            }
                        }
                    }
                rustTemplate(
                    """
                    /// Constructs a [`$serviceName`] from the arguments provided to the builder.
                    /// Operations without a handler default to returning 500 Internal Server Error to the caller.
                    ///
                    /// Check out [`$builderName::build`] if you'd prefer the builder to fail if one or more operations do
                    /// not have a registered handler.
                    pub fn build_unchecked(self) -> $serviceName<${withMetricsService("L::Service")}>
                    where
                        Body: Send + 'static,
                        L: #{Tower}::Layer<
                            #{SmithyHttpServer}::routing::RoutingService<#{Router}<#{SmithyHttpServer}::routing::Route<Body>>, #{Protocol}>
                        >
                    {

                        let router = #{Router}::$routerConstructor([#{Pairs:W}]);
                        let svc = self
                            .layer
                            .layer(#{SmithyHttpServer}::routing::RoutingService::new(router));
                        let svc = ${intoMetricsService("svc")};
                        $serviceName { svc }
                    }
                    """,
                    *codegenScope,
                    "Protocol" to protocol.markerStruct(),
                    "Router" to protocol.routerType(),
                    "Pairs" to pairs,
                )
            }
        }

    /** Returns a `Writable` containing the builder struct definition and its implementations. */
    private fun builder(): Writable =
        writable {
            val builderGenerics =
                (
                    if (schemaSerde) {
                        listOf("L", "HttpPl", "ModelPl")
                    } else {
                        listOf("Body", "L", "HttpPl", "ModelPl")
                    }
                ).joinToString(", ")
            rustTemplate(
                """
                /// The service builder for [`$serviceName`].
                ///
                /// Constructed via [`$serviceName::builder`].
                pub struct $builderName<$builderGenerics> {
                    ${builderFields.joinToString(", ")},
                    layer: L,
                    http_plugin: HttpPl,
                    model_plugin: ModelPl,
                    ${metricsOnly("standard_metrics_enabled: bool,")}
                    ${if (schemaSerde) {
                    "routing_options: #{SmithyHttpServer}::schema::routing::ProtocolOptions,"
                } else {
                    ""
                }}
                }

                impl<$builderGenerics> $builderName<$builderGenerics> {
                    #{Setters:W}
                }

                impl<$builderGenerics> $builderName<$builderGenerics> {
                    #{BuildMethod:W}

                    #{BuildUncheckedMethod:W}
                }
                """,
                "Setters" to builderSetters(),
                "BuildMethod" to buildMethod(),
                "BuildUncheckedMethod" to buildUncheckedMethod(),
                *codegenScope,
            )
        }

    private fun requestSpecsModule(): Writable =
        writable {
            val functions =
                writable {
                    for (specFunctions in requestSpecMap.values) {
                        for ((_, function) in specFunctions) {
                            rustTemplate(
                                """
                                pub(super) #{Function:W}
                                """,
                                "Function" to function,
                            )
                        }
                    }
                }
            rustTemplate(
                """
                mod $requestSpecsModuleName {
                    #{SpecFunctions:W}
                }
                """,
                "SpecFunctions" to functions,
            )
        }

    /** Returns a `Writable` comma delimited sequence of `builder_field: None`. */
    private fun notSetFields(): Writable =
        builderFieldNames.values.map {
            writable {
                rustTemplate(
                    "$it: None",
                    *codegenScope,
                )
            }
        }.join(", ")

    /** Returns a `Writable` containing the service struct definition and its implementations. */
    private fun serviceStruct(): Writable =
        if (schemaSerde) {
            schemaServiceStruct()
        } else {
            writable {
                documentShape(service, model)

                // Applies `layer` to each route, inside `MetricsService` if present.
                val layerRoutes =
                    if (supportsStandardMetrics) {
                        "self.svc.map(|routing| routing.map(|s| s.layer(layer)))"
                    } else {
                        "self.svc.map(|s| s.layer(layer))"
                    }

                rustTemplate(
                    """
                    ///
                    /// See the [root](crate) documentation for more information.
                    ##[derive(Clone)]
                    pub struct $serviceName<
                        S = ${withMetricsService(legacyRoutingService(defaultServiceRoute))}
                    > {
                        // This is the router wrapped by layers.
                        svc: S,
                    }

                    impl $serviceName<()> {
                        /// Constructs a builder for [`$serviceName`].
                        /// You must specify a configuration object holding any plugins and layers that should be applied
                        /// to the operations in this service.
                        pub fn builder<
                            $routeBodyParam
                            L,
                            HttpPl: #{SmithyHttpServer}::plugin::HttpMarker,
                            ModelPl: #{SmithyHttpServer}::plugin::ModelMarker,
                        >(
                            config: ${serviceName}Config<L, HttpPl, ModelPl>,
                        ) -> $builderName<$routeBody, L, HttpPl, ModelPl> {
                            $builderName {
                                #{NotSetFields1:W},
                                layer: config.layers,
                                http_plugin: config.http_plugins,
                                model_plugin: config.model_plugins,
                                ${metricsOnly("standard_metrics_enabled: config.standard_metrics_enabled,")}
                            }
                        }

                        /// Constructs a builder for [`$serviceName`].
                        /// You must specify what plugins should be applied to the operations in this service.
                        ///
                        /// Use [`$serviceName::builder_without_plugins`] if you don't need to apply plugins.
                        ///
                        /// Check out [`HttpPlugins`](#{SmithyHttpServer}::plugin::HttpPlugins) and
                        /// [`ModelPlugins`](#{SmithyHttpServer}::plugin::ModelPlugins) if you need to apply
                        /// multiple plugins.
                        ##[deprecated(
                            since = "0.57.0",
                            note = "please use the `builder` constructor and register plugins on the `${serviceName}Config` object instead; see https://github.com/smithy-lang/smithy-rs/discussions/3096"
                        )]
                        pub fn builder_with_plugins<
                            $routeBodyParam
                            HttpPl: #{SmithyHttpServer}::plugin::HttpMarker,
                            ModelPl: #{SmithyHttpServer}::plugin::ModelMarker
                        >(
                            http_plugin: HttpPl,
                            model_plugin: ModelPl
                        ) -> $builderName<$routeBody, #{Tower}::layer::util::Identity, HttpPl, ModelPl> {
                            $builderName {
                                #{NotSetFields2:W},
                                layer: #{Tower}::layer::util::Identity::new(),
                                http_plugin,
                                model_plugin,
                                ${metricsOnly("standard_metrics_enabled: false,")}
                            }
                        }

                        /// Constructs a builder for [`$serviceName`].
                        ///
                        /// Use [`$serviceName::builder_with_plugins`] if you need to specify plugins.
                        ##[deprecated(
                            since = "0.57.0",
                            note = "please use the `builder` constructor instead; see https://github.com/smithy-lang/smithy-rs/discussions/3096"
                        )]
                        pub fn builder_without_plugins${if (supportsStandardMetrics) "" else "<Body>"}() -> $builderName<
                            $routeBody,
                            #{Tower}::layer::util::Identity,
                            #{SmithyHttpServer}::plugin::IdentityPlugin,
                            #{SmithyHttpServer}::plugin::IdentityPlugin
                        > {
                            Self::builder_with_plugins(#{SmithyHttpServer}::plugin::IdentityPlugin, #{SmithyHttpServer}::plugin::IdentityPlugin)
                        }
                    }

                    impl<S> $serviceName<S> {
                        /// Converts [`$serviceName`] into a [`MakeService`](tower::make::MakeService).
                        pub fn into_make_service(self) -> #{SmithyHttpServer}::routing::IntoMakeService<Self> {
                            #{SmithyHttpServer}::routing::IntoMakeService::new(self)
                        }

                        /// Converts [`$serviceName`] into a [`MakeService`](tower::make::MakeService) with [`ConnectInfo`](#{SmithyHttpServer}::request::connect_info::ConnectInfo).
                        pub fn into_make_service_with_connect_info<C>(self) -> #{SmithyHttpServer}::routing::IntoMakeServiceWithConnectInfo<Self, C> {
                            #{SmithyHttpServer}::routing::IntoMakeServiceWithConnectInfo::new(self)
                        }
                    }

                    impl<S> $serviceName<${withMetricsService(legacyRoutingService("S"))}> {
                        /// Applies a [`Layer`](#{Tower}::Layer) uniformly to all routes.
                        ##[deprecated(
                            since = "0.57.0",
                            note = "please add layers to the `${serviceName}Config` object instead; see https://github.com/smithy-lang/smithy-rs/discussions/3096"
                        )]
                        pub fn layer<L>(
                            self,
                            layer: &L,
                        ) -> $serviceName<${withMetricsService(legacyRoutingService("L::Service"))}>
                        where
                            L: #{Tower}::Layer<S>,
                        {
                            $serviceName {
                                svc: $layerRoutes,
                            }
                        }

                        /// Applies [`Route::new`](#{SmithyHttpServer}::routing::Route::new) to all routes.
                        ///
                        /// This has the effect of erasing all types accumulated via layers.
                        pub fn boxed<B>(
                            self,
                        ) -> $serviceName<${withMetricsService(legacyRoutingService("#{SmithyHttpServer}::routing::Route<B>"))}>
                        where
                            S: #{Tower}::Service<
                                #{Http}::Request<B>,
                                Response = #{Http}::Response<#{SmithyHttpServer}::body::BoxBody>,
                                Error = std::convert::Infallible,
                            >,
                            S: Clone + Send + 'static,
                            S::Future: Send + 'static,
                        {
                            self.layer(&::tower::layer::layer_fn(
                                #{SmithyHttpServer}::routing::Route::new,
                            ))
                        }
                    }

                    impl<S, R> #{Tower}::Service<R> for $serviceName<S>
                    where
                        S: #{Tower}::Service<R>,
                    {
                        type Response = S::Response;
                        type Error = S::Error;
                        type Future = S::Future;

                        fn poll_ready(&mut self, cx: &mut std::task::Context) -> std::task::Poll<#{Result}<(), Self::Error>> {
                            self.svc.poll_ready(cx)
                        }

                        fn call(&mut self, request: R) -> Self::Future {
                            self.svc.call(request)
                        }
                    }
                    """,
                    "NotSetFields1" to notSetFields(),
                    "NotSetFields2" to notSetFields(),
                    "Router" to protocol.routerType(),
                    "Protocol" to protocol.markerStruct(),
                    *codegenScope,
                )
            }
        }

    /** Schema builders supply only operation bindings; routing rules belong to the runtime. */
    private fun schemaBuildMethod(unchecked: Boolean): Writable =
        writable {
            val buildInnerName = generateSequence("build_inner") { "${it}_" }.first { it !in builderFieldNames.values }
            val checks =
                writable {
                    if (!unchecked) {
                        rustTemplate("let mut missing_operation_names = ::std::collections::HashMap::new();")
                        for (operation in operations) {
                            val field = builderFieldNames.getValue(operation)
                            val name = operationStructNames.getValue(operation)
                            rustTemplate("if self.$field.is_none() { missing_operation_names.insert(<crate::operation_shape::$name as #{SmithyHttpServer}::operation::SchemaOperationShape>::SCHEMA.shape_id().clone(), ${("." + field + "()").dq()}); }", *codegenScope)
                        }
                        rustTemplate("if !missing_operation_names.is_empty() { return #{Err}(BuildError::MissingOperations(MissingOperationsError { operation_names2setter_methods: missing_operation_names })); }", *codegenScope)
                    }
                }
            val name =
                if (unchecked) {
                    "build_unchecked"
                } else {
                    "build"
                }
            val result =
                if (unchecked) {
                    serviceName
                } else {
                    "#{Result}<$serviceName, BuildError>"
                }
            rustTemplate(
                """
                /// Builds the service. ${if (unchecked) {
                    "Missing handlers return the selected protocol's internal failure response, or an empty 500 if a layer removes the routing context."
                } else {
                    "Every operation must have a handler."
                }}
                /// Configured layers run after routing, with the selected operation in request extensions.
                /// ${if (unchecked) {
                    "Panics on invalid routing configuration, such as contradictory protocol ordering."
                } else {
                    "Returns an error for missing handlers or invalid routing configuration."
                }}
                pub fn $name(self) -> $result
                where
                    L: #{Tower}::Layer<#{SmithyHttpServer}::routing::SyncRoute<Body>>,
                    L::Service: #{Tower}::Service<#{Http}::Request<Body>, Response = #{Http}::Response<#{SmithyHttpServer}::body::BoxBody>, Error = ::std::convert::Infallible> + Clone + Send + Sync + 'static,
                    <L::Service as #{Tower}::Service<#{Http}::Request<Body>>>::Future: Send + 'static,
                {
                    #{Checks}
                    self.$buildInnerName()${if (unchecked) {
                    ".expect(\"invalid schema routing configuration\")"
                } else {
                    ""
                }}
                }
                """,
                *codegenScope, "Checks" to checks,
            )
            if (unchecked) {
                schemaBuildInner(buildInnerName)(this)
            }
        }

    private fun schemaBuildInner(name: String): Writable =
        writable {
            // Each handler carries its operation schema, independently of service schema ordering.
            val handlers =
                operations.map { operation ->
                    writable {
                        val field = builderFieldNames.getValue(operation)
                        val operationName = operationStructNames.getValue(operation)
                        val handler =
                            "self.$field.unwrap_or_else(|| #{SmithyHttpServer}::routing::SyncRoute::new(#{SmithyHttpServer}::operation::SchemaMissingFailure))"
                        rustTemplate("(<crate::operation_shape::$operationName as #{SmithyHttpServer}::operation::SchemaOperationShape>::SCHEMA, $handler)", *codegenScope)
                    }
                }.join(",")
            // Service decorators supply static registry symbols. The routing service also
            // consults the built-in registry.
            val registries =
                if (protocolRegistries.isEmpty()) {
                    writable { rust("::std::iter::empty()") }
                } else {
                    writable {
                        rust("[")
                        protocolRegistries.forEach { registry ->
                            rustTemplate("&#{Registry}", "Registry" to registry)
                            rust(",")
                        }
                        rust("]")
                    }
                }
            rustTemplate(
                """
                fn $name(self) -> #{Result}<$serviceName, BuildError>
                where
                    L: #{Tower}::Layer<#{SmithyHttpServer}::routing::SyncRoute<Body>>,
                    L::Service: #{Tower}::Service<#{Http}::Request<Body>, Response = #{Http}::Response<#{SmithyHttpServer}::body::BoxBody>, Error = ::std::convert::Infallible> + Clone + Send + Sync + 'static,
                    <L::Service as #{Tower}::Service<#{Http}::Request<Body>>>::Future: Send + 'static,
                {
                    #{Patterns}
                    let schema = <$serviceName as #{SmithyHttpServer}::service::SchemaServiceShape>::SCHEMA;
                    let svc = #{SmithyHttpServer}::schema::routing::MultiProtocolRoutingServiceBuilder::from_operation_handler_bindings_with_options(
                        schema, #{Registries}, [#{Handlers}], self.routing_options,
                    ).layer(self.layer).build().map_err(BuildError::Routing)?;
                    let svc = #{SmithyHttpServer}::metrics::MetricsService::new::<$serviceName>(svc, self.standard_metrics_enabled);
                    #{Ok}($serviceName { svc })
                }
                """,
                *codegenScope, "Patterns" to patternInitializations(),
                "Handlers" to handlers, "Registries" to registries,
            )
        }

    private fun schemaServiceStruct(): Writable =
        writable {
            // Protocol sections use shape IDs and are parsed once into Documents. The common
            // body settings are emitted directly into the typed request body configuration.
            val protocolSettings =
                codegenContext.settings.protocolSettings()
                    .filterKeys { it != ServerRustSettings.COMMON_PROTOCOL_SETTINGS_KEY }
                    .entries.map { (protocolId, section) ->
                        val shapeId = ShapeId.from(protocolId)
                        require(!shapeId.hasMember()) { "Protocol settings must be keyed by a protocol shape ID: $protocolId" }
                        writable {
                            val id = protocolId.replace("#", "##").dq()
                            val json = Node.printJson(section).dq().replace("#", "##")
                            rustTemplate(
                                "(#{ShapeId}::from_parts($id, ${shapeId.namespace.dq()}, ${shapeId.name.dq()}), #{SmithyHttpServer}::schema::settings::parse_settings_json($json.as_bytes()))",
                                "ShapeId" to RuntimeType.smithySchema(runtimeConfig).resolve("ShapeId"),
                                *codegenScope,
                            )
                        }
                    }.join(",")
            // TODO(schema service build errors): Move BuildError and MissingOperationsError into aws-smithy-http-server,
            // passing service/builder names and missing-operation details as constructor data.
            rustTemplate(
                """
                /// Failure to bind handlers or construct schema routing.
                ##[derive(Debug)]
                ##[non_exhaustive]
                pub enum BuildError {
                    MissingOperations(MissingOperationsError),
                    Routing(#{SmithyHttpServer}::schema::routing::RouterBuildError),
                }
                impl ::std::fmt::Display for BuildError {
                    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                        match self { Self::MissingOperations(e) => ::std::fmt::Display::fmt(e, f), Self::Routing(e) => ::std::fmt::Display::fmt(e, f) }
                    }
                }
                impl ::std::error::Error for BuildError {
                    fn source(&self) -> #{Option}<&(dyn ::std::error::Error + 'static)> {
                        match self { Self::MissingOperations(e) => #{Some}(e), Self::Routing(e) => #{Some}(e) }
                    }
                }

                /// A service using runtime schema routing.
                ##[derive(Clone)]
                pub struct $serviceName<S = #{SmithyHttpServer}::metrics::MetricsService<#{SmithyHttpServer}::schema::routing::MultiProtocolRoutingService>> { svc: S }

                impl $serviceName<()> {
                    pub fn builder<L, HttpPl: #{SmithyHttpServer}::plugin::HttpMarker, ModelPl: #{SmithyHttpServer}::plugin::ModelMarker>(
                        config: ${serviceName}Config<L, HttpPl, ModelPl>,
                    ) -> $builderName<L, HttpPl, ModelPl> {
                        $builderName {
                            #{Fields1}${if (operations.isNotEmpty()) {
                    ","
                } else {
                    ""
                }}
                            layer: config.layers, http_plugin: config.http_plugins, model_plugin: config.model_plugins,
                            standard_metrics_enabled: config.standard_metrics_enabled,
                            routing_options: Self::routing_options(),
                        }
                    }
                    fn routing_options() -> #{SmithyHttpServer}::schema::routing::ProtocolOptions {
                        #{SmithyHttpServer}::schema::routing::ProtocolOptions::default()
                            .with_service_config(#{ServiceConfig}().clone())
                            .with_protocol_settings(::std::collections::HashMap::from([#{ProtocolSettings}]))
                    }
                    ##[deprecated(since = "0.57.0", note = "use builder with a service configuration")]
                    pub fn builder_with_plugins<HttpPl: #{SmithyHttpServer}::plugin::HttpMarker, ModelPl: #{SmithyHttpServer}::plugin::ModelMarker>(
                        http_plugin: HttpPl, model_plugin: ModelPl,
                    ) -> $builderName<#{Tower}::layer::util::Identity, HttpPl, ModelPl> {
                        $builderName {
                            #{Fields2}${if (operations.isNotEmpty()) {
                    ","
                } else {
                    ""
                }}
                            layer: #{Tower}::layer::util::Identity::new(), http_plugin, model_plugin,
                            standard_metrics_enabled: false,
                            routing_options: Self::routing_options(),
                        }
                    }
                    ##[deprecated(since = "0.57.0", note = "use builder with a service configuration")]
                    pub fn builder_without_plugins() -> $builderName<#{Tower}::layer::util::Identity, #{SmithyHttpServer}::plugin::IdentityPlugin, #{SmithyHttpServer}::plugin::IdentityPlugin> {
                        ##[allow(deprecated)]
                        Self::builder_with_plugins(#{SmithyHttpServer}::plugin::IdentityPlugin, #{SmithyHttpServer}::plugin::IdentityPlugin)
                    }
                }
                impl<L, HttpPl, ModelPl> $builderName<L, HttpPl, ModelPl> {
                    /// Replaces the global and per-operation request body configuration.
                    ///
                    /// Replaces the defaults from `customizationConfig.protocols.common`, including
                    /// `customizationConfig.protocols.common.request.body.maxBytes` and `readPollBudget`.
                    /// A configuration that sets no global byte limit allows any body size.
                    pub fn request_body_config(mut self, config: #{SmithyHttpServer}::config::ServiceRequestBodyConfig) -> Self {
                        self.routing_options.service_config.request_body = config;
                        self
                    }
                }
                impl<S> $serviceName<#{SmithyHttpServer}::metrics::MetricsService<S>> {
                    /// Applies a [`Layer`](#{Tower}::Layer) uniformly to all routes.
                    ///
                    /// On the schema path the routed handlers form a single service, so the layer
                    /// wraps it once and runs before protocol routing.
                    ##[deprecated(
                        since = "0.57.0",
                        note = "please add layers to the `${serviceName}Config` object instead; see https://github.com/smithy-lang/smithy-rs/discussions/3096"
                    )]
                    pub fn layer<L>(self, layer: &L) -> $serviceName<#{SmithyHttpServer}::metrics::MetricsService<L::Service>>
                    where
                        L: #{Tower}::Layer<S>,
                    {
                        $serviceName { svc: self.svc.map(|s| layer.layer(s)) }
                    }

                    /// Applies [`SyncRoute::new`](#{SmithyHttpServer}::routing::SyncRoute::new) to the routed service.
                    ///
                    /// This has the effect of erasing all types accumulated via layers.
                    pub fn boxed<B>(self) -> $serviceName<#{SmithyHttpServer}::metrics::MetricsService<#{SmithyHttpServer}::routing::SyncRoute<B>>>
                    where
                        S: #{Tower}::Service<
                            #{Http}::Request<B>,
                            Response = #{Http}::Response<#{SmithyHttpServer}::body::BoxBody>,
                            Error = ::std::convert::Infallible,
                        >,
                        S: #{Clone} + #{Send} + Sync + 'static,
                        S::Future: #{Send} + 'static,
                        B: 'static,
                    {
                        ##[allow(deprecated)]
                        self.layer(&#{Tower}::layer::layer_fn(#{SmithyHttpServer}::routing::SyncRoute::new))
                    }
                }
                impl<S> $serviceName<S> {
                    pub fn into_make_service(self) -> #{SmithyHttpServer}::routing::IntoMakeService<Self> {
                        #{SmithyHttpServer}::routing::IntoMakeService::new(self)
                    }
                    pub fn into_make_service_with_connect_info<C>(self) -> #{SmithyHttpServer}::routing::IntoMakeServiceWithConnectInfo<Self, C> {
                        #{SmithyHttpServer}::routing::IntoMakeServiceWithConnectInfo::new(self)
                    }
                }
                impl<S, R> #{Tower}::Service<R> for $serviceName<S> where S: #{Tower}::Service<R> {
                    type Response = S::Response;
                    type Error = S::Error;
                    type Future = S::Future;
                    fn poll_ready(&mut self, cx: &mut ::std::task::Context<'_>) -> ::std::task::Poll<#{Result}<(), Self::Error>> { self.svc.poll_ready(cx) }
                    fn call(&mut self, request: R) -> Self::Future { self.svc.call(request) }
                }
                """,
                *codegenScope, "Fields1" to notSetFields(), "Fields2" to notSetFields(),
                "ProtocolSettings" to protocolSettings,
                "ServiceConfig" to ServerServiceConfigGenerator(codegenContext).serviceConfig(),
            )
        }

    private fun missingOperationsError(): Writable =
        writable {
            rustTemplate(
                """
                /// The error encountered when calling the [`$builderName::build`] method if one or more operation handlers are not
                /// specified.
                ##[derive(Debug)]
                pub struct MissingOperationsError {
                    operation_names2setter_methods: std::collections::HashMap<$shapeIdType, &'static str>,
                }

                impl std::fmt::Display for MissingOperationsError {
                    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        write!(
                            f,
                            "You must specify a handler for all operations attached to `$serviceName`.\n\
                            We are missing handlers for the following operations:\n",
                        )?;
                        for operation_name in self.operation_names2setter_methods.keys() {
                            writeln!(f, "- {}", operation_name.${if (schemaSerde) {
                    "as_str"
                } else {
                    "absolute"
                }}())?;
                        }

                        writeln!(f, "\nUse the dedicated methods on `$builderName` to register the missing handlers:")?;
                        for setter_name in self.operation_names2setter_methods.values() {
                            writeln!(f, "- {}", setter_name)?;
                        }
                        Ok(())
                    }
                }

                impl std::error::Error for MissingOperationsError {}
                """,
                *codegenScope,
            )
        }

    private fun serviceShapeImpl(): Writable =
        writable {
            val namespace = serviceId.namespace
            val name = serviceId.name
            val absolute = serviceId.toString().replace("#", "##")
            val version = codegenContext.serviceShape.version?.let { "Some(\"$it\")" } ?: "None"
            if (schemaSerde) {
                val schema = "crate::schema::service::${ServerServiceSchemaGenerator.serviceSchemaConstName(service)}"
                rustTemplate(
                    """
                    impl<S> #{SmithyHttpServer}::service::SchemaServiceShape for $serviceName<S> {
                        const SCHEMA: &'static #{SmithyHttpServer}::schema::ServiceSchema<'static> = &$schema;
                    }
                    """,
                    *codegenScope,
                )
            }
            val id =
                if (schemaSerde) {
                    writable {
                        rustTemplate(
                            """
                            #{SmithyHttpServer}::shape_id::ShapeId::from_schema(
                                <Self as #{SmithyHttpServer}::service::SchemaServiceShape>::SCHEMA.shape_id()
                            )
                            """,
                            *codegenScope,
                        )
                    }
                } else {
                    writable {
                        rustTemplate(
                            """#{SmithyHttpServer}::shape_id::ShapeId::new("$absolute", "$namespace", "$name")""",
                            *codegenScope,
                        )
                    }
                }
            val versionValue =
                if (schemaSerde) {
                    writable {
                        rustTemplate(
                            "<Self as #{SmithyHttpServer}::service::SchemaServiceShape>::SCHEMA.version()",
                            *codegenScope,
                        )
                    }
                } else {
                    writable { rust(version) }
                }
            rustTemplate(
                """
                impl<S> #{SmithyHttpServer}::service::ServiceShape for $serviceName<S> {
                    const ID: #{SmithyHttpServer}::shape_id::ShapeId = #{ServiceId};

                    const VERSION: Option<&'static str> = #{ServiceVersion};

                    type Protocol = #{ServiceProtocol};

                    type Operations = Operation;
                }
                """,
                "ServiceId" to id,
                "ServiceVersion" to versionValue,
                "ServiceProtocol" to serviceProtocolType(),
                *codegenScope,
            )
            // `ServiceSerde` exists only in the HTTP 1.x runtime; the legacy HTTP 0.x
            // middleware converts errors through `IntoResponse` directly.
            if (codegenContext.runtimeConfig.httpVersion == HttpVersion.Http1x) {
                val serdeMode =
                    if (schemaSerde) {
                        writable {
                            rustTemplate("#{SmithyHttpServer}::response::SchemaSerde<#{P}>", "P" to serviceProtocolType(), *codegenScope)
                        }
                    } else {
                        writable {
                            rustTemplate(
                                "#{SmithyHttpServer}::response::GeneratedSerde<#{P}>",
                                "P" to protocol.markerStruct(),
                                *codegenScope,
                            )
                        }
                    }
                rustTemplate(
                    """
                    impl<S> #{SmithyHttpServer}::service::ServiceSerde for $serviceName<S> {
                        type SerdeKind = #{SerdeMode};
                    }
                    """,
                    "SerdeMode" to serdeMode,
                    *codegenScope,
                )
            }
        }

    /**
     * The service's protocol type: the protocol itself when the service serves one, or a tuple of
     * every served protocol (in `servedProtocols` order) when it serves several, so that extractors
     * and plugins written for a single protocol do not silently apply to a multi-protocol service.
     */
    private fun serviceProtocolType(): Writable =
        writable {
            val served = codegenContext.servedProtocols
            if (!schemaSerde) {
                // The generated serde path serves exactly the generator's protocol, which may come from a decorator.
                rustTemplate("#{P}", "P" to protocol.markerStruct())
            } else if (served.size == 1) {
                rustTemplate("#{P}", "P" to protocolMarkerType(served.single()))
            } else {
                rust("(")
                served.forEach { rustTemplate("#{P}, ", "P" to protocolMarkerType(it)) }
                rust(")")
            }
        }

    /**
     * The marker type for a served protocol: a decorator-supplied protocol's own marker when one
     * was provided (via the protocol factory map), the built-in type otherwise.
     */
    private fun protocolMarkerType(protocol: ShapeId): RuntimeType =
        protocolMarkerTypes[protocol] ?: ServerRuntimeType.protocolType(protocol, runtimeConfig)

    private fun operationEnum(): Writable =
        writable {
            val operations = operationStructNames.values.joinToString(",")
            val matchArms: Writable =
                operationStructNames.map {
                        (shape, name) ->
                    writable {
                        if (schemaSerde) {
                            val schemaConst = ServerServiceSchemaGenerator.operationSchemaConstName(symbolProvider.toSymbol(shape))
                            rustTemplate(
                                "Operation::$name => crate::schema::operations::$schemaConst.shape_id().clone()",
                                *codegenScope,
                            )
                        } else {
                            val absolute = shape.id.toString().replace("#", "##")
                            rustTemplate(
                                """
                                Operation::$name => #{SmithyHttpServer}::shape_id::ShapeId::new("$absolute", "${shape.id.namespace}", "${shape.id.name}")
                                """,
                                *codegenScope,
                            )
                        }
                    }
                }.join(",")
            rustTemplate(
                """
                /// An enumeration of all [operations](https://smithy.io/2.0/spec/service-types.html##operation) in $serviceName.
                ##[allow(clippy::enum_variant_names)]
                ##[derive(Debug, PartialEq, Eq, Clone, Copy)]
                pub enum Operation {
                    $operations
                }

                impl Operation {
                    /// Returns the [operations](https://smithy.io/2.0/spec/service-types.html##operation) [`ShapeId`](${if (schemaSerde) {
                    "#{SchemaShapeId}"
                } else {
                    "#{SmithyHttpServer}::shape_id::ShapeId"
                }}).
                    pub fn shape_id(&self) -> $shapeIdType {
                        match self {
                            #{Arms}
                        }
                    }
                }
                """,
                *codegenScope,
                "Arms" to matchArms,
            )

            for ((_, value) in operationStructNames) {
                rustTemplate(
                    """
                    impl<L> #{SmithyHttpServer}::service::ContainsOperation<crate::operation_shape::$value>
                        for $serviceName<L>
                    {
                        const VALUE: Operation = Operation::$value;
                    }
                    """,
                    *codegenScope,
                )
            }
        }

    fun render(writer: RustWriter) {
        if (schemaSerde) {
            writer.rustTemplate("use #{SmithyHttpServer}::body::Body;", *codegenScope)
        }
        writer.rustTemplate(
            """
            #{Builder:W}

            #{MissingOperationsError:W}

            #{RequestSpecs:W}

            #{Struct:W}

            #{Operations}

            #{ServiceImpl}
            """,
            "Builder" to builder(),
            "MissingOperationsError" to missingOperationsError(),
            "RequestSpecs" to (
                if (schemaSerde) {
                    writable { }
                } else {
                    requestSpecsModule()
                }
            ),
            "Struct" to serviceStruct(),
            "Operations" to operationEnum(),
            "ServiceImpl" to serviceShapeImpl(),
            *codegenScope,
        )
    }
}

/**
 * Returns a writable to import the necessary modules used by a handler implementation stub.
 *
 * ```rust
 * use my_service::{input, output, error};
 * ```
 */
fun handlerImports(
    crateName: String,
    operations: Collection<OperationShape>,
    commentToken: String = "///",
) = writable {
    val hasErrors = operations.any { it.errors.isNotEmpty() }
    val errorImport = if (hasErrors) ", ${ErrorModule.name}" else ""
    if (operations.isNotEmpty()) {
        rust("$commentToken use $crateName::{${InputModule.name}, ${OutputModule.name}$errorImport};")
    }
}
