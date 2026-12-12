/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.core.smithy.protocols.parse

import software.amazon.smithy.codegen.core.Symbol
import software.amazon.smithy.model.shapes.BlobShape
import software.amazon.smithy.model.shapes.BooleanShape
import software.amazon.smithy.model.shapes.ByteShape
import software.amazon.smithy.model.shapes.EnumShape
import software.amazon.smithy.model.shapes.IntegerShape
import software.amazon.smithy.model.shapes.LongShape
import software.amazon.smithy.model.shapes.MemberShape
import software.amazon.smithy.model.shapes.OperationShape
import software.amazon.smithy.model.shapes.Shape
import software.amazon.smithy.model.shapes.ShortShape
import software.amazon.smithy.model.shapes.StringShape
import software.amazon.smithy.model.shapes.StructureShape
import software.amazon.smithy.model.shapes.TimestampShape
import software.amazon.smithy.model.shapes.UnionShape
import software.amazon.smithy.model.traits.EnumTrait
import software.amazon.smithy.model.traits.EventHeaderTrait
import software.amazon.smithy.model.traits.EventPayloadTrait
import software.amazon.smithy.rust.codegen.core.rustlang.RustModule
import software.amazon.smithy.rust.codegen.core.rustlang.RustWriter
import software.amazon.smithy.rust.codegen.core.rustlang.conditionalBlock
import software.amazon.smithy.rust.codegen.core.rustlang.rust
import software.amazon.smithy.rust.codegen.core.rustlang.rustBlock
import software.amazon.smithy.rust.codegen.core.rustlang.rustBlockTemplate
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.rustlang.withBlock
import software.amazon.smithy.rust.codegen.core.smithy.CodegenContext
import software.amazon.smithy.rust.codegen.core.smithy.CodegenTarget
import software.amazon.smithy.rust.codegen.core.smithy.DirectedWalker
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.smithy.generators.DocumentV2Index
import software.amazon.smithy.rust.codegen.core.smithy.generators.UnionGenerator
import software.amazon.smithy.rust.codegen.core.smithy.generators.renderUnknownVariant
import software.amazon.smithy.rust.codegen.core.smithy.generators.setterName
import software.amazon.smithy.rust.codegen.core.smithy.protocols.Protocol
import software.amazon.smithy.rust.codegen.core.smithy.traits.SyntheticEventStreamUnionTrait
import software.amazon.smithy.rust.codegen.core.smithy.transformers.eventStreamErrors
import software.amazon.smithy.rust.codegen.core.util.dq
import software.amazon.smithy.rust.codegen.core.util.expectTrait
import software.amazon.smithy.rust.codegen.core.util.hasTrait
import software.amazon.smithy.rust.codegen.core.util.isTargetUnit
import software.amazon.smithy.rust.codegen.core.util.toPascalCase

fun RustModule.Companion.eventStreamSerdeModule(): RustModule.LeafModule = private("event_stream_serde")

fun RustModule.Companion.eventStreamSerdeModule(codegenContext: CodegenContext): RustModule.LeafModule =
    codegenContext.protocolCodegenModules.eventStreamSerde

class EventStreamUnmarshallerGenerator(
    private val protocol: Protocol,
    codegenContext: CodegenContext,
    private val operationShape: OperationShape,
    private val unionShape: UnionShape,
    private val useSchemaSerde: Boolean = false,
    /**
     * Whether the unmarshaller reads events and stream errors through a `DocumentUnionDecodeMode`, set with
     * `with_document_union_decode_mode`. Only a schema-serde client whose events or stream errors can reach a union
     * with `DocumentV2` variants sets this, and only when no [membersReadByProtocolSerde] member of an event reaches
     * one.
     */
    private val documentUnionDecodeMode: Boolean = false,
) {
    private val model = codegenContext.model
    private val builderInstantiator = codegenContext.builderInstantiator()
    private val symbolProvider = codegenContext.symbolProvider
    private val codegenTarget = codegenContext.target
    private val runtimeConfig = codegenContext.runtimeConfig
    private val unionSymbol = symbolProvider.toSymbol(unionShape)
    private val errorSymbol =
        if (codegenTarget == CodegenTarget.SERVER && unionShape.eventStreamErrors().isEmpty()) {
            RuntimeType.smithyHttp(runtimeConfig).resolve("event_stream::MessageStreamError").toSymbol()
        } else {
            symbolProvider.symbolForEventStreamError(unionShape)
        }
    private val smithyEventStream = RuntimeType.smithyEventStream(runtimeConfig)
    private val smithyTypes = RuntimeType.smithyTypes(runtimeConfig)
    private val eventStreamSerdeModule = RustModule.eventStreamSerdeModule(codegenContext)
    private val codegenScope =
        arrayOf(
            "Blob" to RuntimeType.blob(runtimeConfig),
            "expect_fns" to smithyEventStream.resolve("smithy"),
            "MarshallMessage" to smithyEventStream.resolve("frame::MarshallMessage"),
            "Message" to smithyTypes.resolve("event_stream::Message"),
            "Header" to smithyTypes.resolve("event_stream::Header"),
            "HeaderValue" to smithyTypes.resolve("event_stream::HeaderValue"),
            "Error" to smithyEventStream.resolve("error::Error"),
            "OpError" to errorSymbol,
            "SmithyError" to RuntimeType.smithyTypes(runtimeConfig).resolve("Error"),
            "tracing" to RuntimeType.Tracing,
            "UnmarshalledMessage" to smithyEventStream.resolve("frame::UnmarshalledMessage"),
            "UnmarshallMessage" to smithyEventStream.resolve("frame::UnmarshallMessage"),
            "SharedClientProtocol" to RuntimeType.smithySchema(runtimeConfig).resolve("protocol::SharedClientProtocol"),
            "SerdeError" to RuntimeType.smithySchema(runtimeConfig).resolve("serde::SerdeError"),
            "DocumentUnionDecodeMode" to RuntimeType.smithySchema(runtimeConfig).resolve("serde::DocumentUnionDecodeMode"),
        )

    init {
        check(!documentUnionDecodeMode || (useSchemaSerde && codegenTarget == CodegenTarget.CLIENT)) {
            "only a schema-serde client unmarshaller reads through a `DocumentUnionDecodeMode`"
        }
    }

    /** Returns `Target::deserialize` applied to [deser], a `&mut dyn ShapeDeserializer`, through the mode if any. */
    private fun schemaDeserialize(deser: String) =
        if (documentUnionDecodeMode) {
            "self.document_union_decode_mode.read_with($deser, |deser| #{Target}::deserialize(deser))"
        } else {
            "#{Target}::deserialize($deser)"
        }

    fun render(): RuntimeType {
        val unmarshallerType = unionShape.eventStreamUnmarshallerType()
        return RuntimeType.forInlineFun("${unmarshallerType.name}::new", eventStreamSerdeModule) {
            renderUnmarshaller(unmarshallerType, unionSymbol)
        }
    }

    private fun RustWriter.renderUnmarshaller(
        unmarshallerType: RuntimeType,
        unionSymbol: Symbol,
    ) {
        val unmarshallerTypeName = unmarshallerType.name
        if (useSchemaSerde) {
            val decodeModeField =
                if (documentUnionDecodeMode) {
                    """
                    // Used by event variants and stream errors whose payloads go through the codec.
                    ##[allow(dead_code)]
                    document_union_decode_mode: #{DocumentUnionDecodeMode},
                    """
                } else {
                    ""
                }
            val decodeModeInit = if (documentUnionDecodeMode) ", document_union_decode_mode: #{DocumentUnionDecodeMode}::V1" else ""
            val decodeModeSetter =
                if (documentUnionDecodeMode) {
                    """
                    /// Sets how events and stream errors read union members that hold documents.
                    // Unused when no operation that streams this union offers the mode, for example because its
                    // initial response is read with the `protocol_serde` parser.
                    ##[allow(dead_code)]
                    pub fn with_document_union_decode_mode(mut self, mode: #{DocumentUnionDecodeMode}) -> Self {
                        self.document_union_decode_mode = mode;
                        self
                    }
                    """
                } else {
                    ""
                }
            rustTemplate(
                """
                ##[derive(Debug)]
                pub struct $unmarshallerTypeName {
                    // `protocol` is used by event variants whose payloads go through the codec.
                    // When no such variant exists (e.g., all events are header-only or use primitive
                    // `@eventPayload`), the field is unused but still kept for API uniformity across
                    // operations.
                    ##[allow(dead_code)]
                    protocol: #{SharedClientProtocol},
                    $decodeModeField
                }

                impl $unmarshallerTypeName {
                    pub fn new(protocol: #{SharedClientProtocol}) -> Self {
                        $unmarshallerTypeName { protocol$decodeModeInit }
                    }
                    $decodeModeSetter
                }
                """,
                *codegenScope,
            )
        } else {
            rust(
                """
                ##[non_exhaustive]
                ##[derive(Debug)]
                pub struct $unmarshallerTypeName;

                impl $unmarshallerTypeName {
                    pub fn new() -> Self {
                        $unmarshallerTypeName
                    }
                }
                """,
            )
        }

        rustBlockTemplate(
            "impl #{UnmarshallMessage} for ${unmarshallerType.name}",
            *codegenScope,
        ) {
            rust("type Output = #T;", unionSymbol)
            rust("type Error = #T;", errorSymbol)

            rustBlockTemplate(
                """
                fn unmarshall(
                    &self,
                    message: &#{Message}
                ) -> std::result::Result<#{UnmarshalledMessage}<Self::Output, Self::Error>, #{Error}>
                """,
                *codegenScope,
            ) {
                rustTemplate("let response_headers = #{expect_fns}::parse_response_headers(message)?;", *codegenScope)
                rustBlock("match response_headers.message_type.as_str()") {
                    rustBlock("\"event\" => ") {
                        renderUnmarshallEvent()
                    }
                    rustBlock("\"exception\" => ") {
                        renderUnmarshallError()
                    }
                    rustBlock("value => ") {
                        rustTemplate(
                            "return Err(#{Error}::unmarshalling(format!(\"unrecognized :message-type: {value}\")));",
                            *codegenScope,
                        )
                    }
                }
            }
        }
    }

    private fun expectedContentType(payloadTarget: Shape): String? =
        when (payloadTarget) {
            is BlobShape -> "application/octet-stream"
            is StringShape -> "text/plain"
            else -> null
        }

    private fun RustWriter.renderUnmarshallEvent() {
        rustBlock("match response_headers.smithy_type.as_str()") {
            for (member in unionShape.members()) {
                val target = model.expectShape(member.target, StructureShape::class.java)
                rustBlock("${member.memberName.dq()} => ") {
                    renderUnmarshallUnionMember(member, target)
                }
            }
            rustBlock("_unknown_variant => ") {
                when (codegenTarget.renderUnknownVariant()) {
                    true ->
                        rustTemplate(
                            "Ok(#{UnmarshalledMessage}::Event(#{Output}::${UnionGenerator.UNKNOWN_VARIANT_NAME}))",
                            "Output" to unionSymbol,
                            *codegenScope,
                        )

                    false ->
                        rustTemplate(
                            "return Err(#{Error}::unmarshalling(format!(\"unrecognized :event-type: {_unknown_variant}\")));",
                            *codegenScope,
                        )
                }
            }
        }
    }

    private fun RustWriter.renderUnmarshallUnionMember(
        unionMember: MemberShape,
        unionStruct: StructureShape,
    ) {
        val unionMemberName = symbolProvider.toMemberName(unionMember)
        val empty = unionStruct.members().isEmpty()
        val payloadOnly =
            unionStruct.members().none { it.hasTrait<EventPayloadTrait>() || it.hasTrait<EventHeaderTrait>() }
        when {
            // Don't attempt to parse the payload for an empty struct. The payload can be empty, or if the model was
            // updated since the code was generated, it can have content that would not be understood.
            empty -> {
                if (unionMember.isTargetUnit()) {
                    rustTemplate(
                        "Ok(#{UnmarshalledMessage}::Event(#{Output}::$unionMemberName))",
                        "Output" to unionSymbol,
                        *codegenScope,
                    )
                } else {
                    rustTemplate(
                        "Ok(#{UnmarshalledMessage}::Event(#{Output}::$unionMemberName(#{UnionStruct}::builder().build())))",
                        "Output" to unionSymbol,
                        "UnionStruct" to symbolProvider.toSymbol(unionStruct),
                        *codegenScope,
                    )
                }
            }

            payloadOnly -> {
                withBlock("let parsed = ", ";") {
                    renderParseProtocolPayload(unionMember)
                }
                // When the payload structure transitively reaches an enum shape, the server payload parser
                // returns a builder. For payloads with no enum-reachable members the parser already
                // returns the constrained struct, and calling `.build()` would be a type error.
                if (codegenTarget == CodegenTarget.SERVER && payloadReachesEnumTrait(unionStruct)) {
                    rustTemplate(
                        """
                        let parsed = parsed.build()
                            .map_err(|err| {
                                #{Error}::unmarshalling(format!("failed to unmarshall ${unionMember.memberName} due to constraint violation: {}", err))
                            })?;
                        """,
                        *codegenScope,
                    )
                }
                rustTemplate(
                    "Ok(#{UnmarshalledMessage}::Event(#{Output}::$unionMemberName(parsed)))",
                    "Output" to unionSymbol,
                    *codegenScope,
                )
            }

            else -> {
                rust("let mut builder = #T::default();", symbolProvider.symbolForBuilder(unionStruct))
                val payloadMember = unionStruct.members().firstOrNull { it.hasTrait<EventPayloadTrait>() }
                if (payloadMember != null) {
                    renderUnmarshallEventPayload(payloadMember)
                }
                val headerMembers = unionStruct.members().filter { it.hasTrait<EventHeaderTrait>() }
                if (headerMembers.isNotEmpty()) {
                    rustBlock("for header in message.headers()") {
                        rustBlock("match header.name().as_str()") {
                            for (member in headerMembers) {
                                rustBlock("${member.memberName.dq()} => ") {
                                    renderUnmarshallEventHeader(member)
                                }
                            }
                            rust("// Event stream protocol headers start with ':'")
                            rustBlock("name => if !name.starts_with(':')") {
                                rustTemplate(
                                    "#{tracing}::trace!(\"Unrecognized event stream message header: {}\", name);",
                                    *codegenScope,
                                )
                            }
                        }
                    }
                }
                // Handle implicit payload members: members with neither @eventPayload nor @eventHeader.
                // Per the Smithy spec, these are collectively serialized as a protocol-specific document
                // in the message body.
                val implicitMembers =
                    unionStruct.members().filter {
                        !it.hasTrait<EventPayloadTrait>() && !it.hasTrait<EventHeaderTrait>()
                    }
                if (implicitMembers.isNotEmpty() && payloadMember == null) {
                    if (documentUnionDecodeMode) {
                        // This path reads the body with the `protocol_serde` parser, which only builds the original
                        // union variants and would ignore a caller's `DocumentUnionDecodeMode::V2`. Callers only set
                        // `documentUnionDecodeMode` for an event stream without such members.
                        val index = DocumentV2Index.of(model)
                        check(
                            implicitMembers.none {
                                index.reachesUnionVariants(model.expectShape(it.target), symbolProvider)
                            },
                        ) {
                            "event `${unionStruct.id}` is read with the `protocol_serde` parser, so its unmarshaller " +
                                "must not read through a `DocumentUnionDecodeMode`"
                        }
                    }
                    val parser = protocol.structuredDataParser().errorParser(unionStruct)
                    if (parser != null) {
                        rustTemplate(
                            """
                            builder = #{parser}(&message.payload()[..], builder)
                                .map_err(|err| #{Error}::unmarshalling(format!("failed to unmarshall: {err}")))?;
                            """,
                            "parser" to parser,
                            *codegenScope,
                        )
                    }
                }
                rustTemplate(
                    "Ok(#{UnmarshalledMessage}::Event(#{Output}::$unionMemberName(builder.build())))",
                    "Output" to unionSymbol,
                    *codegenScope,
                )
            }
        }
    }

    private fun payloadReachesEnumTrait(payload: StructureShape): Boolean =
        DirectedWalker(model).walkShapes(payload).any { it.hasTrait<EnumTrait>() }

    private fun RustWriter.renderUnmarshallEventHeader(member: MemberShape) {
        withBlock("builder = builder.${member.setterName()}(", ");") {
            conditionalBlock("Some(", ")", member.isOptional) {
                when (val target = model.expectShape(member.target)) {
                    is BooleanShape -> rustTemplate("#{expect_fns}::expect_bool(header)?", *codegenScope)
                    is ByteShape -> rustTemplate("#{expect_fns}::expect_byte(header)?", *codegenScope)
                    is ShortShape -> rustTemplate("#{expect_fns}::expect_int16(header)?", *codegenScope)
                    is IntegerShape -> rustTemplate("#{expect_fns}::expect_int32(header)?", *codegenScope)
                    is LongShape -> rustTemplate("#{expect_fns}::expect_int64(header)?", *codegenScope)
                    is BlobShape -> rustTemplate("#{expect_fns}::expect_byte_array(header)?", *codegenScope)
                    is EnumShape -> rustTemplate("#{expect_fns}::expect_string(header)?.as_str().into()", *codegenScope)
                    is StringShape -> rustTemplate("#{expect_fns}::expect_string(header)?", *codegenScope)
                    is TimestampShape -> rustTemplate("#{expect_fns}::expect_timestamp(header)?", *codegenScope)
                    else -> throw IllegalStateException("unsupported event stream header shape type: $target")
                }
            }
        }
    }

    private fun RustWriter.renderUnmarshallEventPayload(member: MemberShape) {
        val target = model.expectShape(member.target)
        expectedContentType(target)?.also { contentType ->
            rustTemplate(
                """
                let content_type = response_headers.content_type().unwrap_or_default();
                if content_type != ${contentType.dq()} {
                    return Err(#{Error}::unmarshalling(format!(
                        "expected :content-type to be '$contentType', but was '{content_type}'"
                    )))
                }
                """,
                *codegenScope,
            )
        }
        withBlock("builder = builder.${member.setterName()}(", ");") {
            conditionalBlock("Some(", ")", member.isOptional) {
                when (target) {
                    is BlobShape -> {
                        rustTemplate("#{Blob}::from_maybe_shared(message.payload().clone())", *codegenScope)
                    }

                    is StringShape -> {
                        rustTemplate(
                            """
                            ::std::str::from_utf8(message.payload())
                                .map_err(|_| #{Error}::unmarshalling("message payload is not valid UTF-8"))?
                                .to_owned()
                            """,
                            *codegenScope,
                        )
                    }

                    is UnionShape, is StructureShape -> {
                        renderParseProtocolPayload(member)
                    }
                }
            }
        }
    }

    private fun RustWriter.renderParseProtocolPayload(member: MemberShape) {
        val memberName = symbolProvider.toMemberName(member)
        if (useSchemaSerde) {
            val target = model.expectShape(member.target)
            rustTemplate(
                """
                {
                    let codec = self.protocol.payload_codec()
                        .ok_or_else(|| #{Error}::unmarshalling("protocol has no payload codec"))?;
                    let mut deser = codec.create_deserializer(&message.payload()[..]);
                    ${schemaDeserialize("&mut *deser")}.map_err(|err| {
                        #{Error}::unmarshalling(format!("failed to unmarshall $memberName: {err}"))
                    })?
                }
                """,
                "Target" to symbolProvider.toSymbol(target),
                *codegenScope,
            )
        } else {
            val parser = protocol.structuredDataParser().payloadParser(member)
            rustTemplate(
                """
                #{parser}(&message.payload()[..])
                    .map_err(|err| {
                        #{Error}::unmarshalling(format!("failed to unmarshall $memberName: {err}"))
                    })?
                """,
                "parser" to parser,
                *codegenScope,
            )
        }
    }

    private fun RustWriter.renderUnmarshallError() {
        when (codegenTarget) {
            CodegenTarget.CLIENT -> {
                if (useSchemaSerde) {
                    // The frame's payload is encoded by whichever protocol is selected at
                    // runtime, so its error envelope must be parsed by that same protocol.
                    // A codegen-emitted parser would be keyed on the protocol the client was
                    // generated for and would fail to locate the discriminator after a swap,
                    // costing the error code and with it the modeled error variant.
                    rustTemplate(
                        """
                        let generic = match self.protocol.parse_event_stream_error_metadata(&message.payload()[..]) {
                            Ok(builder) => builder.build(),
                            Err(err) => return Ok(#{UnmarshalledMessage}::Error(#{OpError}::unhandled(err))),
                        };
                        """,
                        *codegenScope,
                    )
                } else {
                    rustTemplate(
                        """
                        let generic = match #{parse_error_metadata}(message.payload()) {
                            Ok(builder) => builder.build(),
                            Err(err) => return Ok(#{UnmarshalledMessage}::Error(#{OpError}::unhandled(err))),
                        };
                        """,
                        "parse_error_metadata" to protocol.parseEventStreamErrorMetadata(operationShape),
                        *codegenScope,
                    )
                }
            }

            CodegenTarget.SERVER -> {}
        }

        val syntheticUnion = unionShape.expectTrait<SyntheticEventStreamUnionTrait>()
        if (syntheticUnion.errorMembers.isNotEmpty()) {
            // clippy::single-match implied, using if when there's only one error
            val (header, matchOperator) =
                if (syntheticUnion.errorMembers.size > 1) {
                    listOf("match response_headers.smithy_type.as_str() {", "=>")
                } else {
                    listOf("if response_headers.smithy_type.as_str() == ", "")
                }
            rust(header)
            for (member in syntheticUnion.errorMembers) {
                rustBlock("${member.memberName.dq()} $matchOperator ") {
                    // TODO(EventStream): Errors on the operation can be disjoint with errors in the union,
                    //  so we need to generate a new top-level Error type for each event stream union.
                    when (codegenTarget) {
                        // TODO(https://github.com/smithy-lang/smithy-rs/issues/1970) It should be possible to unify these branches now
                        CodegenTarget.CLIENT -> {
                            val target = model.expectShape(member.target, StructureShape::class.java)
                            if (useSchemaSerde) {
                                // For protocols that wrap error responses
                                // in a transport envelope (e.g., REST XML's
                                // `<ErrorResponse><Error>...</Error></ErrorResponse>`),
                                // strip the envelope before handing the body
                                // to the schema-serde codec. JSON protocols
                                // return null and the codec consumes the
                                // payload directly. Mirrors the regular HTTP
                                // error path in `ResponseDeserializerGenerator`.
                                val errorBodyContentsFn = protocol.errorBodyContents(operationShape)
                                if (errorBodyContentsFn != null) {
                                    rustTemplate(
                                        """
                                        let mut err = {
                                            let error_body = #{error_body_contents}(&message.payload()[..]);
                                            let codec = self.protocol.payload_codec()
                                                .ok_or_else(|| #{Error}::unmarshalling("protocol has no payload codec"))?;
                                            let mut deser = codec.create_deserializer(error_body);
                                            ${schemaDeserialize("&mut *deser")}.map_err(|err| {
                                                #{Error}::unmarshalling(format!("failed to unmarshall ${member.memberName}: {err}"))
                                            })?
                                        };
                                        err.meta = generic;
                                        return Ok(#{UnmarshalledMessage}::Error(
                                            #{OpError}::${member.target.name.toPascalCase()}(err)
                                        ))
                                        """,
                                        "error_body_contents" to errorBodyContentsFn,
                                        "Target" to symbolProvider.toSymbol(target),
                                        *codegenScope,
                                    )
                                } else {
                                    rustTemplate(
                                        """
                                        let mut err = {
                                            let codec = self.protocol.payload_codec()
                                                .ok_or_else(|| #{Error}::unmarshalling("protocol has no payload codec"))?;
                                            let mut deser = codec.create_deserializer(&message.payload()[..]);
                                            ${schemaDeserialize("&mut *deser")}.map_err(|err| {
                                                #{Error}::unmarshalling(format!("failed to unmarshall ${member.memberName}: {err}"))
                                            })?
                                        };
                                        err.meta = generic;
                                        return Ok(#{UnmarshalledMessage}::Error(
                                            #{OpError}::${member.target.name.toPascalCase()}(err)
                                        ))
                                        """,
                                        "Target" to symbolProvider.toSymbol(target),
                                        *codegenScope,
                                    )
                                }
                            } else {
                                val parser = protocol.structuredDataParser().errorParser(target)
                                if (parser != null) {
                                    rust("let mut builder = #T::default();", symbolProvider.symbolForBuilder(target))
                                    rustTemplate(
                                        """
                                        builder = #{parser}(&message.payload()[..], builder)
                                            .map_err(|err| {
                                                #{Error}::unmarshalling(format!("failed to unmarshall ${member.memberName}: {err}"))
                                            })?;
                                        builder.set_meta(Some(generic));
                                        return Ok(#{UnmarshalledMessage}::Error(
                                            #{OpError}::${member.target.name.toPascalCase()}(
                                                #{build}
                                            )
                                        ))
                                        """,
                                        "build" to
                                            builderInstantiator.finalizeBuilder(
                                                "builder", target,
                                                mapErr = {
                                                    rustTemplate(
                                                        """|err|#{Error}::unmarshalling(format!("{err}"))""",
                                                        *codegenScope,
                                                    )
                                                },
                                            ),
                                        "parser" to parser,
                                        *codegenScope,
                                    )
                                }
                            }
                        }

                        CodegenTarget.SERVER -> {
                            val target = model.expectShape(member.target, StructureShape::class.java)
                            val parser = protocol.structuredDataParser().errorParser(target)
                            val mut =
                                if (parser != null) {
                                    " mut"
                                } else {
                                    ""
                                }
                            rust("let$mut builder = #T::default();", symbolProvider.symbolForBuilder(target))
                            if (parser != null) {
                                rustTemplate(
                                    """
                                    builder = #{parser}(&message.payload()[..], builder)
                                        .map_err(|err| {
                                            #{Error}::unmarshalling(format!("failed to unmarshall ${member.memberName}: {err}"))
                                        })?;
                                    """,
                                    "parser" to parser,
                                    *codegenScope,
                                )
                            }
                            rustTemplate(
                                """
                                return Ok(#{UnmarshalledMessage}::Error(
                                    #{OpError}::${member.target.name}(
                                        builder.build()
                                    )
                                ))
                                """,
                                *codegenScope,
                            )
                        }
                    }
                }
            }
            if (syntheticUnion.errorMembers.size > 1) {
                // it's: match ... {
                rust("_ => {}")
                rust("}")
            }
        }
        when (codegenTarget) {
            CodegenTarget.CLIENT -> {
                rustTemplate("Ok(#{UnmarshalledMessage}::Error(#{OpError}::generic(generic)))", *codegenScope)
            }

            CodegenTarget.SERVER -> {
                rustTemplate(
                    """
                    return Err(aws_smithy_eventstream::error::Error::unmarshalling(
                    format!("unrecognized exception: {}", response_headers.smithy_type.as_str()),
                    ));
                    """,
                    *codegenScope,
                )
            }
        }
    }

    private fun UnionShape.eventStreamUnmarshallerType(): RuntimeType {
        val symbol = symbolProvider.toSymbol(this)
        return RuntimeType("${eventStreamSerdeModule.fullyQualifiedPath()}::${symbol.name.toPascalCase()}Unmarshaller")
    }

    companion object {
        /**
         * The members of [event] that the unmarshaller reads with the `protocol_serde` parser even with schema serde:
         * the implicit body members of an event that has `@eventHeader` members and no `@eventPayload` member.
         */
        fun membersReadByProtocolSerde(event: StructureShape): List<MemberShape> {
            val members = event.members()
            if (members.none { it.hasTrait<EventHeaderTrait>() } || members.any { it.hasTrait<EventPayloadTrait>() }) {
                return emptyList()
            }
            return members.filter { !it.hasTrait<EventHeaderTrait>() }
        }
    }
}
