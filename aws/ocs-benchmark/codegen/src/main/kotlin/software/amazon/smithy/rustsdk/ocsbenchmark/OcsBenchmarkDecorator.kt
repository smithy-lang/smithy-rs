/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk.ocsbenchmark

import software.amazon.smithy.aws.traits.protocols.AwsJson1_0Trait
import software.amazon.smithy.aws.traits.protocols.AwsJson1_1Trait
import software.amazon.smithy.aws.traits.protocols.AwsQueryTrait
import software.amazon.smithy.aws.traits.protocols.RestJson1Trait
import software.amazon.smithy.aws.traits.protocols.RestXmlTrait
import software.amazon.smithy.model.knowledge.HttpBinding
import software.amazon.smithy.model.knowledge.HttpBindingIndex
import software.amazon.smithy.model.knowledge.TopDownIndex
import software.amazon.smithy.model.node.Node
import software.amazon.smithy.model.node.ObjectNode
import software.amazon.smithy.model.shapes.BlobShape
import software.amazon.smithy.model.shapes.MemberShape
import software.amazon.smithy.model.shapes.OperationShape
import software.amazon.smithy.model.shapes.Shape
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.model.shapes.StructureShape
import software.amazon.smithy.model.traits.HttpPayloadTrait
import software.amazon.smithy.model.traits.HttpTrait
import software.amazon.smithy.model.traits.XmlNameTrait
import software.amazon.smithy.protocol.traits.Rpcv2CborTrait
import software.amazon.smithy.protocoltests.traits.HttpRequestTestsTrait
import software.amazon.smithy.protocoltests.traits.HttpResponseTestsTrait
import software.amazon.smithy.rust.codegen.client.smithy.ClientCodegenContext
import software.amazon.smithy.rust.codegen.client.smithy.customize.ClientCodegenDecorator
import software.amazon.smithy.rust.codegen.client.smithy.generators.ClientBuilderKindBehavior
import software.amazon.smithy.rust.codegen.client.smithy.generators.client.FluentClientGenerator
import software.amazon.smithy.rust.codegen.core.rustlang.Attribute
import software.amazon.smithy.rust.codegen.core.rustlang.RustModule
import software.amazon.smithy.rust.codegen.core.rustlang.RustWriter
import software.amazon.smithy.rust.codegen.core.rustlang.Writable
import software.amazon.smithy.rust.codegen.core.rustlang.rust
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.rustlang.writable
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType.Companion.preludeScope
import software.amazon.smithy.rust.codegen.core.smithy.RustCrate
import software.amazon.smithy.rust.codegen.core.smithy.generators.Instantiator
import software.amazon.smithy.rust.codegen.core.smithy.isOptional
import software.amazon.smithy.rust.codegen.core.smithy.traits.SyntheticOutputTrait
import software.amazon.smithy.rust.codegen.core.util.dq
import software.amazon.smithy.rust.codegen.core.util.inputShape
import software.amazon.smithy.rust.codegen.core.util.isStreaming
import software.amazon.smithy.rust.codegen.core.util.outputShape
import java.nio.charset.StandardCharsets
import java.security.MessageDigest
import java.util.Base64

/**
 * Emit an `ocs_benchmark` module for protocol tests tagged `serde-benchmark`.
 *
 * Each generated case prepares a fluent-client call and defines its HTTP response. The harness measures
 * serialization, endpoint resolution, signing, retries, interceptors, and deserialization.
 *
 * Keep this decorator with the benchmark so the directory can replace the same directory in an older commit.
 */
class OcsBenchmarkDecorator : ClientCodegenDecorator {
    override val name: String = "OcsBenchmark"
    override val order: Byte = 0

    override fun extras(
        codegenContext: ClientCodegenContext,
        rustCrate: RustCrate,
    ) {
        val protocol = WireProtocol.of(codegenContext.protocol) ?: return
        val cases = BenchmarkCases(codegenContext, protocol).collect()
        if (cases.isEmpty()) {
            return
        }
        val module =
            RustModule.public(
                MODULE_NAME,
                documentationOverride =
                    "Cases for the ops/CPU-sec benchmark, generated from the `serde-benchmark` protocol tests.",
                additionalAttributes = listOf(Attribute.DocHidden),
            )
        rustCrate.withModule(module) {
            OcsBenchmarkModuleGenerator(codegenContext, cases).render(this)
        }
    }

    companion object {
        const val MODULE_NAME = "ocs_benchmark"
        const val TAG = "serde-benchmark"
    }
}

/** Define the content type and smallest accepted response for a protocol. */
internal enum class WireProtocol(
    val shapeId: ShapeId,
    val contentType: String,
    private val emptyBody: ByteArray,
) {
    AWS_JSON_1_0(AwsJson1_0Trait.ID, "application/x-amz-json-1.0", "{}".toByteArray()),
    AWS_JSON_1_1(AwsJson1_1Trait.ID, "application/x-amz-json-1.1", "{}".toByteArray()),
    RPC_V2_CBOR(Rpcv2CborTrait.ID, "application/cbor", byteArrayOf(0xa0.toByte())),
    AWS_QUERY(AwsQueryTrait.ID, "text/xml", ByteArray(0)),
    REST_JSON_1(RestJson1Trait.ID, "application/json", "{}".toByteArray()),
    REST_XML(RestXmlTrait.ID, "application/xml", ByteArray(0)),
    ;

    /** Return the smallest response body that the operation accepts. */
    fun minimalResponseBody(operationName: String): ByteArray =
        if (this == AWS_QUERY) {
            "<${operationName}Response><${operationName}Result/></${operationName}Response>".toByteArray()
        } else {
            emptyBody.clone()
        }

    /** Return the response body for a test with no body. */
    fun emptyResponseBody(): ByteArray = emptyBody.clone()

    companion object {
        fun of(shapeId: ShapeId): WireProtocol? = values().firstOrNull { it.shapeId == shapeId }
    }
}

/** Output checks that prevent an incomplete call from passing. */
internal sealed class OutputCheck {
    data class IsSet(val member: MemberShape) : OutputCheck()

    data class PayloadLength(val member: MemberShape, val length: Int) : OutputCheck()
}

internal data class BenchmarkCase(
    val id: String,
    val operation: OperationShape,
    /** `request` for `@httpRequestTests` and `response` for `@httpResponseTests`. */
    val source: String,
    val input: ObjectNode,
    /** Decoded input bytes when the test sets a blob `@httpPayload` member. */
    val inputPayload: Pair<MemberShape, ByteArray>?,
    val responseStatus: Int,
    val responseHeaders: List<Pair<String, String>>,
    val responseBody: ByteArray,
    val checks: List<OutputCheck>,
    val fingerprint: String,
)

/** Build service benchmark cases from tagged protocol tests. */
internal class BenchmarkCases(
    private val codegenContext: ClientCodegenContext,
    private val protocol: WireProtocol,
) {
    private val model = codegenContext.model
    private val symbolProvider = codegenContext.symbolProvider

    private companion object {
        // CopyObject returns its body data in the `ETag` member of `CopyObjectResult`.
        val DATA_MEMBERS = setOf("Item", "MetricDataResults", "Body")
        val DATA_MEMBERS_BY_OPERATION = mapOf("CopyObject" to setOf("ETag"))
    }

    fun collect(): List<BenchmarkCase> {
        val cases = mutableListOf<BenchmarkCase>()
        val operations =
            TopDownIndex.of(model).getContainedOperations(codegenContext.serviceShape).sortedBy { it.id }
        for (operation in operations) {
            operation.getTrait(HttpRequestTestsTrait::class.java).ifPresent { trait ->
                trait.testCases
                    .filter { it.protocol == protocol.shapeId && it.tags.contains(OcsBenchmarkDecorator.TAG) }
                    .forEach { cases.add(requestCase(operation, it.id, it.params)) }
            }
            operation.getTrait(HttpResponseTestsTrait::class.java).ifPresent { trait ->
                trait.testCases
                    .filter { it.protocol == protocol.shapeId && it.tags.contains(OcsBenchmarkDecorator.TAG) }
                    // Controls assert one outcome and are not benchmark workloads.
                    .filter { !it.vendorParams.getMember("serdeBenchmarkControl").isPresent }
                    .forEach { testCase ->
                        cases.add(
                            responseCase(
                                operation,
                                testCase.id,
                                testCase.params,
                                testCase.code,
                                testCase.headers,
                                testCase.body.orElse(null),
                                testCase.bodyMediaType.orElse(null),
                            ),
                        )
                    }
            }
        }
        val duplicates = cases.groupBy { it.id }.filter { it.value.size > 1 }.keys
        check(duplicates.isEmpty()) { "duplicate benchmark case ids: $duplicates" }
        return cases
    }

    private fun requestCase(
        operation: OperationShape,
        id: String,
        params: ObjectNode,
    ): BenchmarkCase {
        val status = operation.getTrait(HttpTrait::class.java).map { it.code }.orElse(200)
        val body = restXmlDocumentBody(operation) ?: protocol.minimalResponseBody(operation.id.name)
        return BenchmarkCase(
            id = id,
            operation = operation,
            source = "request",
            input = params,
            inputPayload = inputPayload(operation, params),
            responseStatus = status,
            responseHeaders = responseHeaders(emptyMap(), body),
            responseBody = body,
            checks = emptyList(),
            fingerprint = fingerprint(operation, "request", status, params, body),
        )
    }

    /**
     * Return the smallest restXml document response, or null when the output has no document body.
     *
     * The client always parses these operation bodies and rejects an empty body. Use an empty root element.
     * The workload fingerprint includes these bytes.
     */
    private fun restXmlDocumentBody(operation: OperationShape): ByteArray? {
        if (protocol != WireProtocol.REST_XML) {
            return null
        }
        val output = model.expectShape(operation.outputShape, StructureShape::class.java)
        val bindings = HttpBindingIndex.of(model).getResponseBindings(operation).values
        val root =
            when {
                bindings.any { it.location == HttpBinding.Location.DOCUMENT } ->
                    output.getTrait(XmlNameTrait::class.java).map { it.value }.orElseGet {
                        output.getTrait(SyntheticOutputTrait::class.java)
                            .map { it.originalId?.name }.orElse(null) ?: output.id.name
                    }
                else -> {
                    val payload =
                        bindings.firstOrNull { it.location == HttpBinding.Location.PAYLOAD }?.member ?: return null
                    val target = model.expectShape(payload.target)
                    if (!target.isStructureShape && !target.isUnionShape) {
                        return null
                    }
                    payload.getTrait(XmlNameTrait::class.java).map { it.value }.orElseGet {
                        target.getTrait(XmlNameTrait::class.java).map { it.value }.orElse(target.id.name)
                    }
                }
            }
        return "<$root/>".toByteArray()
    }

    private fun responseCase(
        operation: OperationShape,
        id: String,
        params: ObjectNode,
        status: Int,
        headers: Map<String, String>,
        body: String?,
        bodyMediaType: String?,
    ): BenchmarkCase {
        val output = operation.outputShape(model)
        val testBody = WireBody.of(body, bodyMediaType, headers, payloadMember(output), model, protocol)
        // restXml document outputs require a root element when the test body is empty.
        val wireBody = if (testBody.isEmpty()) restXmlDocumentBody(operation) ?: testBody else testBody
        val input = MinimalInput.forOperation(model, operation)
        return BenchmarkCase(
            id = id,
            operation = operation,
            source = "response",
            input = input,
            inputPayload = inputPayload(operation, input),
            responseStatus = status,
            responseHeaders = responseHeaders(headers, wireBody),
            responseBody = wireBody,
            checks = outputChecks(id, operation, output, params, wireBody),
            fingerprint = fingerprint(operation, "response", status, params, wireBody),
        )
    }

    /**
     * Put `content-type` and `content-length` before the test headers.
     * Calculate the length after body normalization.
     */
    private fun responseHeaders(
        caseHeaders: Map<String, String>,
        body: ByteArray,
    ): List<Pair<String, String>> {
        val headers = linkedMapOf("content-type" to protocol.contentType, "content-length" to body.size.toString())
        for ((name, value) in caseHeaders) {
            val lower = name.lowercase()
            if (lower != "content-length") {
                headers[lower] = value
            }
        }
        return headers.toList()
    }

    private fun payloadMember(structure: StructureShape): MemberShape? =
        structure.members().firstOrNull { it.hasTrait(HttpPayloadTrait::class.java) }

    /** Decode the base64 value of a blob `@httpPayload` test member. */
    private fun inputPayload(
        operation: OperationShape,
        input: ObjectNode,
    ): Pair<MemberShape, ByteArray>? {
        val member = payloadMember(operation.inputShape(model)) ?: return null
        if (model.expectShape(member.target) !is BlobShape) {
            return null
        }
        val value = input.getStringMember(member.memberName).orElse(null) ?: return null
        return member to Base64.getMimeDecoder().decode(value.value)
    }

    /**
     * Select response members to check and the expected blob payload length.
     *
     * Also check known data members because most benchmark tests have no `params`.
     * `_Baseline` and `_Example` responses are minimal and do not set these members.
     */
    private fun outputChecks(
        id: String,
        operation: OperationShape,
        output: StructureShape,
        params: ObjectNode,
        body: ByteArray,
    ): List<OutputCheck> {
        val minimal = id.endsWith("_Baseline") || id.endsWith("_Example")
        val data = DATA_MEMBERS + DATA_MEMBERS_BY_OPERATION.getOrDefault(operation.id.name, emptySet())
        val names = params.stringMap.keys + if (minimal) emptySet() else data
        val payload = payloadMember(output)
        return names.mapNotNull { name ->
            val member = output.getMember(name).orElse(null)
            when {
                member == null -> null
                member == payload && model.expectShape(member.target) is BlobShape ->
                    OutputCheck.PayloadLength(member, body.size)
                symbolProvider.toSymbol(member).isOptional() -> OutputCheck.IsSet(member)
                else -> null
            }
        }
    }

    /** Calculate SHA-256 over the operation, source, status, parameters, and response body. */
    private fun fingerprint(
        operation: OperationShape,
        source: String,
        status: Int,
        params: ObjectNode,
        responseBody: ByteArray,
    ): String {
        val digest = MessageDigest.getInstance("SHA-256")
        for (part in listOf(operation.id.toString(), source, status.toString(), Node.printJson(params))) {
            digest.update(part.toByteArray(StandardCharsets.UTF_8))
            digest.update(0.toByte())
        }
        digest.update(responseBody)
        return digest.digest().joinToString("") { "%02x".format(it) }
    }
}

/** Render the `ocs_benchmark` module. */
internal class OcsBenchmarkModuleGenerator(
    private val codegenContext: ClientCodegenContext,
    private val cases: List<BenchmarkCase>,
) {
    private val model = codegenContext.model
    private val symbolProvider = codegenContext.symbolProvider
    private val runtimeConfig = codegenContext.runtimeConfig

    fun render(writer: RustWriter) {
        writer.rustTemplate(
            PRELUDE,
            *preludeScope,
            "Future" to RuntimeType.std.resolve("future::Future"),
            "StdError" to RuntimeType.StdError,
        )
        writer.rust("/// Smithy shape ID of this client's protocol.")
        // Shape ids contain `#`, the template character.
        writer.writeWithNoFormatting("pub const PROTOCOL: &str = ${codegenContext.protocol.toString().dq()};")
        writer.rust("/// Smithy shape ID of this client's service.")
        writer.writeWithNoFormatting("pub const SERVICE: &str = ${codegenContext.serviceShape.id.toString().dq()};")

        val typeNames = cases.associateWith { typeName(it.id) }
        check(typeNames.values.toSet().size == cases.size) { "benchmark case ids do not map to unique type names" }

        writer.rust("/// All client cases in model order.")
        writer.rust("pub const CASES: &[CaseInfo] = &[")
        cases.forEach { writer.rust("    <${typeNames.getValue(it)} as Case>::INFO,") }
        writer.rust("];")

        writer.rustTemplate(
            """
            /// Run `visitor` on the specified case. Return `None` if the client has no matching case.
            pub async fn visit_case<V: Visitor + #{Send}>(id: &str, visitor: &mut V) -> #{Option}<V::Output> {
                match id {
            """,
            *preludeScope,
        )
        cases.forEach {
            writer.rustTemplate(
                "        ${it.id.dq()} => #{Some}(visitor.visit::<${typeNames.getValue(it)}>().await),",
                *preludeScope,
            )
        }
        writer.rustTemplate(
            """
            _ => #{None},
            }
            }
            """,
            *preludeScope,
        )

        cases.forEach { renderCase(writer, it, typeNames.getValue(it)) }
    }

    private fun renderCase(
        writer: RustWriter,
        case: BenchmarkCase,
        typeName: String,
    ) {
        val operationName = case.operation.id.name
        writer.rust("/// `${case.id}`: `$operationName` from the ${case.source} test.")
        writer.rust("##[derive(Debug)]")
        writer.rust("pub struct $typeName;")
        writer.rust("impl Case for $typeName {")
        writer.rust("const INFO: CaseInfo = CaseInfo {")
        writer.rust("id: ${case.id.dq()},")
        writer.rust("operation: ${operationName.dq()},")
        writer.rust("source: Source::${if (case.source == "request") "Request" else "Response"},")
        writer.rust("fingerprint: ${case.fingerprint.dq()},")
        writer.rust("response_status: ${case.responseStatus},")
        writer.rust("response_headers: &[")
        case.responseHeaders.forEach { (name, value) ->
            writer.writeWithNoFormatting("(${name.dq()}, ${value.dq()}),")
        }
        writer.rust("],")
        writer.writeWithNoFormatting("response_body: b\"${case.responseBody.toRustByteStringContent()}\",")
        writer.rust("};")

        writer.rustTemplate(
            """
            fn prepare(client: &crate::Client) -> impl #{Future}<Output = #{Result}<(), Error>> + #{Send} + 'static {
            """,
            *preludeScope,
            "Future" to RuntimeType.std.resolve("future::Future"),
        )
        writer.rust("let call = ")
        CaseInstantiator(codegenContext, case.inputPayload).renderFluentCall(writer, case.operation, case.input)
        writer.rust(";")
        writer.rustTemplate(
            """
            async move {
                let output = call
                    .send()
                    .await
                    .map_err(|err| Error::from(format!("{}", #{DisplayErrorContext}(&err))))?;
                #{checks}
                let _ = output;
                #{Ok}(())
            }
            """,
            *preludeScope,
            "DisplayErrorContext" to
                RuntimeType.smithyTypes(runtimeConfig).resolve("error::display::DisplayErrorContext"),
            "checks" to renderChecks(case),
        )
        writer.rust("}")
        writer.rust("}")
    }

    private fun renderChecks(case: BenchmarkCase): Writable =
        writable {
            for (check in case.checks) {
                when (check) {
                    is OutputCheck.IsSet -> {
                        val field = symbolProvider.toMemberName(check.member)
                        rustTemplate(
                            """
                            if output.$field.is_none() {
                                return #{Err}(Error::from(
                                    ${"${case.id}: the response deserialized, but output member `${check.member.memberName}` is not set".dq()},
                                ));
                            }
                            """,
                            *preludeScope,
                        )
                    }

                    is OutputCheck.PayloadLength -> {
                        val field = symbolProvider.toMemberName(check.member)
                        val optional = symbolProvider.toSymbol(check.member).isOptional()
                        // Read a streaming payload to completion as part of the measured call.
                        val length =
                            when {
                                check.member.isStreaming(model) ->
                                    "output.$field.collect().await.map_err(|err| Error::from(format!(\"{err}\")))?.into_bytes().len()"

                                optional -> "output.$field.as_ref().map(|blob| blob.as_ref().len()).unwrap_or(0)"
                                else -> "output.$field.as_ref().len()"
                            }
                        val streaming = check.member.isStreaming(model)
                        rustTemplate(
                            """
                            let ${if (streaming) "mut output" else "output"} = output;
                            let payload_length = $length;
                            if payload_length != ${check.length} {
                                return #{Err}(Error::from(format!(
                                    ${"${case.id}: expected a payload of ${check.length} bytes in `${check.member.memberName}`, got {}".dq()},
                                    payload_length,
                                )));
                            }
                            """,
                            *preludeScope,
                        )
                    }
                }
            }
        }

    /** Convert a benchmark ID such as `awsJson1_0_PutItemRequest_ShallowMap_M` to a Rust type name. */
    private fun typeName(id: String): String =
        id.split(Regex("[^A-Za-z0-9]+")).filter { it.isNotEmpty() }
            .joinToString("") { it.replaceFirstChar { c -> c.uppercaseChar() } }
            .let { if (it.first().isDigit()) "Case$it" else it }

    companion object {
        private val PRELUDE =
            """
            /// Error from a benchmark call.
            pub type Error = #{Box}<dyn #{StdError} + #{Send} + #{Sync}>;

            /// Protocol-test source of a case.
            ##[derive(Clone, Copy, Debug, Eq, PartialEq)]
            pub enum Source {
                /// An `@httpRequestTests` case with the test input and the smallest valid response.
                Request,
                /// An `@httpResponseTests` case with the test response and the smallest valid input.
                Response,
            }

            /// Case metadata and the response that the transport must return.
            ##[derive(Clone, Copy, Debug)]
            pub struct CaseInfo {
                /// Protocol-test ID.
                pub id: &'static str,
                /// Operation name.
                pub operation: &'static str,
                /// Protocol-test source.
                pub source: Source,
                /// SHA-256 over the operation, source, status, test parameters, and response body.
                pub fingerprint: &'static str,
                /// Response status.
                pub response_status: u16,
                /// Response headers with lowercase names. `content-length` matches `response_body`.
                pub response_headers: &'static [(&'static str, &'static str)],
                /// Response body as wire bytes.
                pub response_body: &'static [u8],
            }

            /// A benchmark case.
            pub trait Case: 'static {
                /// Case metadata.
                const INFO: CaseInfo;

                /// Build the operation input and return a call that has not started.
                ///
                /// The harness prepares calls outside the measured window and measures only their execution.
                /// The call fails when the client fails or the output does not contain the expected data.
                fn prepare(client: &crate::Client) -> impl #{Future}<Output = #{Result}<(), Error>> + #{Send} + 'static;
            }

            /// Process a case without boxing its call.
            pub trait Visitor {
                /// Visitor output.
                type Output;

                /// Process one case.
                fn visit<C: Case>(&mut self) -> impl #{Future}<Output = Self::Output> + #{Send};
            }
            """
    }
}

/** Render a case's fluent-client call with decoded blob payload bytes. */
private class CaseInstantiator(
    private val codegenContext: ClientCodegenContext,
    payload: Pair<MemberShape, ByteArray>?,
) : Instantiator(
        codegenContext.symbolProvider,
        codegenContext.model,
        codegenContext.runtimeConfig,
        ClientBuilderKindBehavior(codegenContext),
        customWritable = PayloadWritable(codegenContext, payload),
    ) {
    fun renderFluentCall(
        writer: RustWriter,
        operation: OperationShape,
        input: ObjectNode,
    ) {
        val fnName = FluentClientGenerator.clientOperationFnName(operation, codegenContext.symbolProvider)
        writer.rust("client.$fnName()")
        renderStructureMembers(writer, operation.inputShape(codegenContext.model), input, mapOf(), Ctx())
    }
}

private class PayloadWritable(
    private val codegenContext: ClientCodegenContext,
    private val payload: Pair<MemberShape, ByteArray>?,
) : Instantiator.CustomWritable {
    override fun generate(shape: Shape): Writable? {
        if (payload == null || shape != payload.first) {
            return null
        }
        val literal = "b\"${payload.second.toRustByteStringContent()}\""
        val runtimeConfig = codegenContext.runtimeConfig
        return writable {
            if (payload.first.isStreaming(codegenContext.model)) {
                rustTemplate("#{Some}(#{ByteStream}::from_static(", *preludeScope, "ByteStream" to RuntimeType.byteStream(runtimeConfig))
                writeWithNoFormatting(literal)
                rust("))")
            } else {
                rustTemplate("#{Some}(#{Blob}::new(&", *preludeScope, "Blob" to RuntimeType.blob(runtimeConfig))
                writeWithNoFormatting(literal)
                rust("[..]))")
            }
        }
    }
}

/** Encode bytes as Rust byte-string content. Preserve printable ASCII and hex-escape other bytes. */
internal fun ByteArray.toRustByteStringContent(): String {
    val out = StringBuilder(size + 16)
    for (byte in this) {
        when (val c = byte.toInt() and 0xff) {
            '"'.code, '\\'.code -> out.append('\\').append(c.toChar())
            in 0x20..0x7e -> out.append(c.toChar())
            else -> out.append("\\x%02x".format(c))
        }
    }
    return out.toString()
}
