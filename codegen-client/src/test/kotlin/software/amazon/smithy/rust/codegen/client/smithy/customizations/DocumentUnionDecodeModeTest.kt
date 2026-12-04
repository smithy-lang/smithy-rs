/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy.customizations

import io.kotest.matchers.nulls.shouldBeNull
import io.kotest.matchers.nulls.shouldNotBeNull
import io.kotest.matchers.string.shouldContain
import io.kotest.matchers.string.shouldNotContain
import org.junit.jupiter.api.Test
import software.amazon.smithy.model.shapes.OperationShape
import software.amazon.smithy.rust.codegen.client.testutil.clientIntegrationTest
import software.amazon.smithy.rust.codegen.core.rustlang.Attribute
import software.amazon.smithy.rust.codegen.core.rustlang.CargoDependency
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.rustlang.writable
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeConfig
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import software.amazon.smithy.rust.codegen.core.testutil.testModule
import software.amazon.smithy.rust.codegen.core.util.lookup
import java.nio.file.Files
import java.nio.file.Path
import kotlin.io.path.extension
import kotlin.io.path.readText

/**
 * The operation-scoped `DocumentUnionDecodeMode`: a response reads the original union variant by default, and the
 * `DocumentV2` variant for every affected member, at any depth, when the caller selects `V2`.
 */
class DocumentUnionDecodeModeTest {
    private val model =
        """
        ${'$'}version: "2"
        namespace $SCHEMA_SERDE_NAMESPACE

        use aws.protocols#restJson1

        @restJson1
        service ChoiceService {
            version: "1"
            operations: [GetChoice, ListChoices, StreamChoices, PutText, SendChoices]
        }

        @http(uri: "/choice", method: "POST")
        operation GetChoice {
            input := {
                choice: Choice
            }
            output := {
                choice: Choice
                choices: ChoiceList
                holder: Holder
                outer: Outer
            }
            errors: [ChoiceError]
        }

        @readonly
        @paginated(inputToken: "nextToken", outputToken: "nextToken", items: "choices")
        @http(uri: "/choices", method: "GET")
        operation ListChoices {
            input := {
                @httpQuery("nextToken")
                nextToken: String
            }
            output := {
                nextToken: String
                choices: ChoiceList
            }
        }

        @http(uri: "/stream", method: "POST")
        operation StreamChoices {
            output := {
                @httpPayload
                events: Events
            }
        }

        @http(uri: "/text", method: "POST")
        operation PutText {
            input := {
                text: TextOnly
            }
            output := {
                text: TextOnly
            }
        }

        // A request-only event stream, so its operation gets no mode.
        @http(uri: "/send", method: "POST")
        operation SendChoices {
            input := {
                @httpPayload
                events: InputEvents
            }
        }

        @streaming
        union Events {
            tick: Tick
            wrapped: Wrapped
            direct: Direct
            failure: StreamFailure
        }

        @streaming
        union InputEvents {
            tick: Tick
            direct: Direct
        }

        structure Tick {
            choice: Choice
        }

        // An event whose payload is a structure that holds an affected union.
        structure Wrapped {
            @eventPayload
            holder: Holder
        }

        // An event whose payload is an affected union.
        structure Direct {
            @eventPayload
            choice: Choice
        }

        @error("server")
        structure StreamFailure {
            message: String
            choice: Choice
        }

        union Choice {
            doc: Document
            docs: DocumentList
            text: String
        }

        union TextOnly {
            text: String
        }

        union Outer {
            holder: Holder
            text: String
        }

        structure Holder {
            choice: Choice
        }

        list ChoiceList {
            member: Choice
        }

        list DocumentList {
            member: Document
        }

        @error("client")
        @httpError(400)
        structure ChoiceError {
            message: String
            choice: Choice
        }
        """.asSmithyModel()

    @Test
    fun `responses read DocumentV2 union variants only when the operation selects V2`() {
        val crateDir =
            clientIntegrationTest(model) { codegenContext, rustCrate ->
                val runtimeConfig = codegenContext.runtimeConfig
                rustCrate.testModule {
                    rustTemplate(
                        """
                        use crate::config::DocumentUnionDecodeMode;
                        use crate::types::{Choice, Outer};
                        use #{BigInteger};
                        use #{Document};
                        use #{DocumentV2};
                        use #{Number};
                        use std::str::FromStr;

                        const BIG: &str = "123456789012345678901234567890";

                        fn response(status: u16, headers: &[(&str, &str)], body: impl Into<#{SdkBody}>) -> #{http_1x}::Response<#{SdkBody}> {
                            let mut builder = #{http_1x}::Response::builder().status(status);
                            for (name, value) in headers {
                                builder = builder.header(*name, *value);
                            }
                            builder.body(body.into()).unwrap()
                        }

                        fn client(responses: Vec<#{http_1x}::Response<#{SdkBody}>>) -> crate::Client {
                            let events = responses
                                .into_iter()
                                .map(|response| {
                                    #{ReplayEvent}::new(
                                        #{http_1x}::Request::builder()
                                            .uri("http://localhost:1234/")
                                            .body(#{SdkBody}::empty())
                                            .unwrap(),
                                        response,
                                    )
                                })
                                .collect();
                            let config = crate::Config::builder()
                                .endpoint_url("http://localhost:1234")
                                .http_client(#{StaticReplayClient}::new(events))
                                .behavior_version_latest()
                                .build();
                            crate::Client::from_conf(config)
                        }

                        // Every affected member, directly, in a list, in a structure, and in another union.
                        fn get_choice_body() -> String {
                            format!(
                                r##"{{"choice":{{"doc":{BIG}}},"choices":[{{"doc":2}},{{"text":"t"}}],"holder":{{"choice":{{"docs":[3]}}}},"outer":{{"holder":{{"choice":{{"doc":4}}}}}}}}"##
                            )
                        }

                        fn v1(value: u64) -> Document {
                            Document::Number(Number::PosInt(value))
                        }

                        fn v2(value: u64) -> DocumentV2 {
                            DocumentV2::from(value)
                        }

                        fn big() -> DocumentV2 {
                            DocumentV2::BigInteger(BigInteger::from_str(BIG).unwrap())
                        }

                        fn outer_choice(outer: &Option<Outer>) -> &Choice {
                            outer.as_ref().unwrap().as_holder().unwrap().choice.as_ref().unwrap()
                        }

                        #{TokioTest}
                        async fn responses_read_the_original_variant_by_default() {
                            let client = client(vec![response(200, &[], get_choice_body())]);
                            let output = client.get_choice().send().await.unwrap();
                            assert!(output.choice.as_ref().unwrap().is_doc());
                            assert_eq!(output.choices.as_ref().unwrap()[0], Choice::Doc(v1(2)));
                            assert_eq!(output.choices.as_ref().unwrap()[1], Choice::Text("t".into()));
                            assert_eq!(output.holder.unwrap().choice, Some(Choice::Docs(vec![v1(3)])));
                            assert_eq!(outer_choice(&output.outer), &Choice::Doc(v1(4)));
                        }

                        #{TokioTest}
                        async fn v2_reads_the_document_v2_variant_for_every_affected_member() {
                            let client = client(vec![response(200, &[], get_choice_body())]);
                            let output = client
                                .get_choice()
                                .document_union_decode_mode(DocumentUnionDecodeMode::V2)
                                .send()
                                .await
                                .unwrap();
                            // The exact number survives, and values a `Document` could hold still use the
                            // `DocumentV2` variant.
                            assert_eq!(output.choice, Some(Choice::DocV2(big())));
                            assert_eq!(output.choices.as_ref().unwrap()[0], Choice::DocV2(v2(2)));
                            // A member without documents is unchanged.
                            assert_eq!(output.choices.as_ref().unwrap()[1], Choice::Text("t".into()));
                            assert_eq!(output.holder.unwrap().choice, Some(Choice::DocsV2(vec![v2(3)])));
                            assert_eq!(outer_choice(&output.outer), &Choice::DocV2(v2(4)));
                        }

                        #{TokioTest}
                        async fn an_explicit_v1_reads_the_original_variant() {
                            let client = client(vec![response(200, &[], get_choice_body())]);
                            let output = client
                                .get_choice()
                                .document_union_decode_mode(DocumentUnionDecodeMode::V1)
                                .send()
                                .await
                                .unwrap();
                            assert_eq!(output.choices.as_ref().unwrap()[0], Choice::Doc(v1(2)));
                        }

                        #{TokioTest}
                        async fn the_mode_applies_to_one_invocation() {
                            let client = client(vec![
                                response(200, &[], get_choice_body()),
                                response(200, &[], get_choice_body()),
                            ]);
                            let output = client
                                .get_choice()
                                .document_union_decode_mode(DocumentUnionDecodeMode::V2)
                                .send()
                                .await
                                .unwrap();
                            assert_eq!(output.choices.as_ref().unwrap()[0], Choice::DocV2(v2(2)));
                            let output = client.get_choice().send().await.unwrap();
                            assert_eq!(output.choices.as_ref().unwrap()[0], Choice::Doc(v1(2)));
                        }

                        #{TokioTest}
                        async fn customize_keeps_the_mode() {
                            let client = client(vec![response(200, &[], get_choice_body())]);
                            let output = client
                                .get_choice()
                                .document_union_decode_mode(DocumentUnionDecodeMode::V2)
                                .customize()
                                .config_override(crate::Config::builder())
                                .send()
                                .await
                                .unwrap();
                            assert_eq!(output.choices.as_ref().unwrap()[0], Choice::DocV2(v2(2)));
                        }

                        ##[test]
                        fn the_fluent_builder_stores_the_mode() {
                            let client = client(vec![]);
                            let builder = client.get_choice();
                            assert_eq!(builder.get_document_union_decode_mode(), &None);
                            let builder = builder.document_union_decode_mode(DocumentUnionDecodeMode::V2);
                            assert_eq!(builder.get_document_union_decode_mode(), &Some(DocumentUnionDecodeMode::V2));
                            let builder = builder.set_document_union_decode_mode(None);
                            assert_eq!(builder.get_document_union_decode_mode(), &None);
                        }

                        #{TokioTest}
                        async fn modeled_errors_read_through_the_mode() {
                            let error = || response(
                                400,
                                &[("x-amzn-errortype", "ChoiceError")],
                                r##"{"message":"oops","choice":{"doc":1}}"##,
                            );
                            let client = client(vec![error(), error()]);

                            let err = client.get_choice().send().await.unwrap_err().into_service_error();
                            let crate::operation::get_choice::GetChoiceError::ChoiceError(err) = err else {
                                panic!("expected ChoiceError, got {err:?}");
                            };
                            assert_eq!(err.choice, Some(Choice::Doc(v1(1))));

                            let err = client
                                .get_choice()
                                .document_union_decode_mode(DocumentUnionDecodeMode::V2)
                                .send()
                                .await
                                .unwrap_err()
                                .into_service_error();
                            let crate::operation::get_choice::GetChoiceError::ChoiceError(err) = err else {
                                panic!("expected ChoiceError, got {err:?}");
                            };
                            assert_eq!(err.choice, Some(Choice::DocV2(v2(1))));
                        }

                        #{TokioTest}
                        async fn paginators_read_every_page_through_the_mode() {
                            let client = client(vec![
                                response(200, &[], r##"{"nextToken":"next","choices":[{"doc":1}]}"##),
                                response(200, &[], r##"{"choices":[{"doc":2}]}"##),
                            ]);
                            let pages = client
                                .list_choices()
                                .document_union_decode_mode(DocumentUnionDecodeMode::V2)
                                .into_paginator()
                                .send()
                                .try_collect()
                                .await
                                .unwrap();
                            let choices: Vec<_> = pages.into_iter().flat_map(|page| page.choices.unwrap()).collect();
                            assert_eq!(choices, vec![Choice::DocV2(v2(1)), Choice::DocV2(v2(2))]);
                        }

                        fn frame(message_type: &str, type_header: &str, type_value: &str, body: &str) -> Vec<u8> {
                            let message = #{Message}::new_from_parts(
                                vec![
                                    #{Header}::new(":message-type", #{HeaderValue}::String(message_type.to_owned().into())),
                                    #{Header}::new(type_header.to_owned(), #{HeaderValue}::String(type_value.to_owned().into())),
                                    #{Header}::new(":content-type", #{HeaderValue}::String("application/json".into())),
                                ],
                                body.to_owned(),
                            );
                            let mut buffer = Vec::new();
                            #{write_message_to}(&message, &mut buffer).unwrap();
                            buffer
                        }

                        fn event_frame(event_type: &str, body: &str) -> Vec<u8> {
                            frame("event", ":event-type", event_type, body)
                        }

                        fn stream_response(frames: Vec<Vec<u8>>) -> #{http_1x}::Response<#{SdkBody}> {
                            response(200, &[("content-type", "application/vnd.amazon.eventstream")], frames.concat())
                        }

                        fn tick_stream(body: &str) -> Vec<u8> {
                            event_frame("tick", body)
                        }

                        #{TokioTest}
                        async fn event_stream_events_read_through_the_mode() {
                            let stream = || response(
                                200,
                                &[("content-type", "application/vnd.amazon.eventstream")],
                                tick_stream(r##"{"choice":{"doc":1}}"##),
                            );
                            let client = client(vec![stream(), stream()]);

                            let mut output = client.stream_choices().send().await.unwrap();
                            let event = output.events.recv().await.unwrap().unwrap();
                            assert_eq!(event.as_tick().unwrap().choice, Some(Choice::Doc(v1(1))));

                            let mut output = client
                                .stream_choices()
                                .document_union_decode_mode(DocumentUnionDecodeMode::V2)
                                .send()
                                .await
                                .unwrap();
                            let event = output.events.recv().await.unwrap().unwrap();
                            assert_eq!(event.as_tick().unwrap().choice, Some(Choice::DocV2(v2(1))));
                        }

                        #{TokioTest}
                        async fn event_payload_members_read_through_the_mode() {
                            // `wrapped`'s `@eventPayload` is a structure that holds an affected union, and
                            // `direct`'s is an affected union.
                            let stream = || stream_response(vec![
                                event_frame("wrapped", r##"{"choice":{"doc":1}}"##),
                                event_frame("direct", r##"{"docs":[2]}"##),
                            ]);
                            let client = client(vec![stream(), stream()]);

                            let mut output = client.stream_choices().send().await.unwrap();
                            let wrapped = output.events.recv().await.unwrap().unwrap();
                            let holder = wrapped.as_wrapped().unwrap().holder.as_ref().unwrap();
                            assert_eq!(holder.choice, Some(Choice::Doc(v1(1))));
                            let direct = output.events.recv().await.unwrap().unwrap();
                            assert_eq!(direct.as_direct().unwrap().choice, Some(Choice::Docs(vec![v1(2)])));

                            let mut output = client
                                .stream_choices()
                                .document_union_decode_mode(DocumentUnionDecodeMode::V2)
                                .send()
                                .await
                                .unwrap();
                            let wrapped = output.events.recv().await.unwrap().unwrap();
                            let holder = wrapped.as_wrapped().unwrap().holder.as_ref().unwrap();
                            assert_eq!(holder.choice, Some(Choice::DocV2(v2(1))));
                            let direct = output.events.recv().await.unwrap().unwrap();
                            assert_eq!(direct.as_direct().unwrap().choice, Some(Choice::DocsV2(vec![v2(2)])));
                        }

                        #{TokioTest}
                        async fn event_stream_errors_read_through_the_mode() {
                            let stream = || stream_response(vec![
                                event_frame("tick", r##"{"choice":{"doc":1}}"##),
                                frame("exception", ":exception-type", "failure", r##"{"message":"oops","choice":{"doc":2}}"##),
                            ]);
                            let client = client(vec![stream(), stream()]);

                            for (mode, tick, failure) in [
                                (None, Choice::Doc(v1(1)), Choice::Doc(v1(2))),
                                (Some(DocumentUnionDecodeMode::V2), Choice::DocV2(v2(1)), Choice::DocV2(v2(2))),
                            ] {
                                let mut output = client
                                    .stream_choices()
                                    .set_document_union_decode_mode(mode)
                                    .send()
                                    .await
                                    .unwrap();
                                // Events before the error use the same mode.
                                let event = output.events.recv().await.unwrap().unwrap();
                                assert_eq!(event.as_tick().unwrap().choice, Some(tick));
                                let err = output.events.recv().await.unwrap_err().into_service_error();
                                let crate::types::error::EventsError::StreamFailure(err) = err else {
                                    panic!("expected StreamFailure, got {err:?}");
                                };
                                assert_eq!(err.message.as_deref(), Some("oops"));
                                assert_eq!(err.choice, Some(failure));
                            }
                        }

                        ##[test]
                        fn input_events_write_document_v2_variants_under_the_modeled_member() {
                            use crate::types::{Direct, InputEvents, Tick};

                            let marshaller = crate::event_stream_serde::InputEventsMarshaller::new(
                                #{SharedClientProtocol}::new(#{AwsRestJsonProtocol}::new()),
                            );
                            let payload = |event: InputEvents| {
                                let message = #{MarshallMessage}::marshall(&marshaller, event).unwrap();
                                String::from_utf8(message.payload().to_vec()).unwrap()
                            };

                            // A structure event that holds an affected union, with each variant.
                            let tick = |choice| InputEvents::Tick(Tick::builder().choice(choice).build());
                            assert_eq!(payload(tick(Choice::DocV2(big()))), format!(r##"{{"choice":{{"doc":{BIG}}}}}"##));
                            assert_eq!(payload(tick(Choice::Doc(v1(1)))), r##"{"choice":{"doc":1}}"##);

                            // An affected union as the `@eventPayload`.
                            let direct = InputEvents::Direct(Direct::builder().choice(Choice::DocsV2(vec![big()])).build());
                            assert_eq!(payload(direct), format!(r##"{{"docs":[{BIG}]}}"##));
                        }
                        """,
                        "BigInteger" to RuntimeType.bigInteger(runtimeConfig),
                        "Document" to RuntimeType.document(runtimeConfig),
                        "DocumentV2" to RuntimeType.documentV2(runtimeConfig),
                        "Number" to RuntimeType.smithyTypes(runtimeConfig).resolve("Number"),
                        "SdkBody" to RuntimeType.sdkBody(runtimeConfig),
                        "http_1x" to CargoDependency.Http1x.toType(),
                        "ReplayEvent" to
                            CargoDependency.smithyHttpClientTestUtil(runtimeConfig).toType()
                                .resolve("test_util::ReplayEvent"),
                        "StaticReplayClient" to
                            CargoDependency.smithyHttpClientTestUtil(runtimeConfig).toType()
                                .resolve("test_util::StaticReplayClient"),
                        "Message" to RuntimeType.smithyTypes(runtimeConfig).resolve("event_stream::Message"),
                        "Header" to RuntimeType.smithyTypes(runtimeConfig).resolve("event_stream::Header"),
                        "HeaderValue" to RuntimeType.smithyTypes(runtimeConfig).resolve("event_stream::HeaderValue"),
                        "write_message_to" to
                            RuntimeType.smithyEventStream(runtimeConfig).resolve("frame::write_message_to"),
                        "MarshallMessage" to RuntimeType.smithyEventStream(runtimeConfig).resolve("frame::MarshallMessage"),
                        "SharedClientProtocol" to
                            RuntimeType.smithySchema(runtimeConfig).resolve("protocol::SharedClientProtocol"),
                        "AwsRestJsonProtocol" to
                            RuntimeType.smithyJson(runtimeConfig).resolve("protocol::aws_rest_json_1::AwsRestJsonProtocol"),
                        // Renders `#[tokio::test]` and adds the `tokio` dev-dependency it needs.
                        "TokioTest" to writable { Attribute.TokioTest.render(this) },
                    )
                }
            }

        val operationSources = { operation: String ->
            Files.walk(crateDir.resolve("src/operation/$operation")).use { paths ->
                paths.filter { it.extension == "rs" }.map { it.readText() }.toList()
            }.joinToString("\n")
        }
        // An operation whose response can't reach an affected union gets no mode.
        operationSources("put_text") shouldNotContain "document_union_decode_mode"
        // Neither does one whose only affected union is in its request event stream.
        operationSources("send_choices") shouldNotContain "document_union_decode_mode"
        operationSources("get_choice") shouldContain "pub fn document_union_decode_mode("
        crateDir.resolve("src/config.rs").readText() shouldContain "pub use ::aws_smithy_schema::serde::DocumentUnionDecodeMode;"
    }

    @Test
    fun `a shared event stream unmarshaller does not depend on operation error reachability`() {
        val model =
            """
            ${'$'}version: "2"
            namespace $SCHEMA_SERDE_NAMESPACE

            use aws.protocols#restJson1

            @restJson1
            service ChoiceService {
                version: "1"
                operations: [A, B]
            }

            @http(uri: "/a", method: "GET")
            operation A {
                output := {
                    @httpPayload
                    stream: Events
                }
            }

            @http(uri: "/b", method: "GET")
            operation B {
                output := {
                    @httpPayload
                    stream: Events
                }
                errors: [BError]
            }

            @streaming
            union Events {
                chunk: Chunk
            }

            structure Chunk {
                value: String
            }

            @error("client")
            structure BError {
                detail: Detail
            }

            union Detail {
                json: Document
            }
            """.asSmithyModel()

        // The unmarshaller is generated once for `Events`. Whether it needs a decode-mode field and setter must
        // therefore depend on `Events`, not on whichever operation renders it first. Only B's ordinary modeled error
        // reaches `Detail`, so neither operation needs to configure the shared event-stream unmarshaller.
        val crateDir = clientIntegrationTest(model) { _, _ -> }
        crateDir.resolve("src/event_stream_serde.rs").readText() shouldNotContain
            "with_document_union_decode_mode"
        Files.walk(crateDir.resolve("src/operation/b")).use { paths ->
            paths.filter { it.extension == "rs" }.map { it.readText() }.toList()
        }.joinToString("\n") shouldContain "pub fn document_union_decode_mode("
    }

    @Test
    fun `operations that can't offer the mode read the original variants`() {
        val model =
            """
            ${'$'}version: "2"
            namespace $SCHEMA_SERDE_NAMESPACE

            use aws.protocols#restJson1

            @restJson1
            service ChoiceService {
                version: "1"
                operations: [GetChoice, StreamChoices, PutChoice]
            }

            /// The input already uses the fluent method names.
            @http(uri: "/choice", method: "POST")
            operation GetChoice {
                input := {
                    documentUnionDecodeMode: String
                }
                output := {
                    choice: Choice
                }
            }

            /// `Tick` has a header member, so the `protocol_serde` parser reads its body.
            @http(uri: "/stream", method: "POST")
            operation StreamChoices {
                output := {
                    @httpPayload
                    events: Events
                }
            }

            /// Gets the mode, and its output holds shapes whose `DocumentV2` names are taken.
            @http(uri: "/put", method: "POST")
            operation PutChoice {
                output := {
                    choice: Choice
                    holder: Holder
                    taken: Taken
                }
            }

            @streaming
            union Events {
                tick: Tick
            }

            structure Tick {
                @eventHeader
                id: String
                choice: Choice
            }

            union Choice {
                doc: Document
            }

            structure Holder {
                payload: Document
                payloadV2: String
            }

            union Taken {
                doc: Document
                docV2: String
            }
            """.asSmithyModel()

        val crateDir =
            clientIntegrationTest(model) { codegenContext, rustCrate ->
                val operation = { name: String ->
                    codegenContext.model.lookup<OperationShape>("$SCHEMA_SERDE_NAMESPACE#$name")
                }
                DocumentUnionDecodeMode.withheldReason(codegenContext, operation("GetChoice")).shouldNotBeNull()
                DocumentUnionDecodeMode.withheldReason(codegenContext, operation("StreamChoices")).shouldNotBeNull()
                DocumentUnionDecodeMode.withheldReason(codegenContext, operation("PutChoice")).shouldBeNull()
                rustCrate.testModule {
                    rustTemplate(
                        """
                        use crate::config::DocumentUnionDecodeMode;
                        use crate::types::{Choice, Taken};
                        use #{DocumentV2};

                        #{helpers}

                        #{TokioTest}
                        async fn an_input_member_keeps_the_fluent_method_names() {
                            let client = client(vec![response(200, &[], r##"{"choice":{"doc":1}}"##)]);
                            let output = client.get_choice().document_union_decode_mode("set").send().await.unwrap();
                            assert_eq!(output.choice, Some(Choice::Doc(v1(1))));
                        }

                        #{TokioTest}
                        async fn an_event_body_read_by_protocol_serde_reads_the_original_variant() {
                            let body = frame(&[(":message-type", "event"), (":event-type", "tick"), ("id", "1")], r##"{"choice":{"doc":1}}"##);
                            let client = client(vec![response(200, &[("content-type", "application/vnd.amazon.eventstream")], body)]);
                            let mut output = client.stream_choices().send().await.unwrap();
                            let event = output.events.recv().await.unwrap().unwrap();
                            let tick = event.as_tick().unwrap();
                            assert_eq!(tick.id.as_deref(), Some("1"));
                            assert_eq!(tick.choice, Some(Choice::Doc(v1(1))));
                        }

                        #{TokioTest}
                        async fn members_whose_document_v2_names_are_taken_keep_their_document_form() {
                            let body = r##"{"choice":{"doc":1},"holder":{"payload":2,"payloadV2":"text"},"taken":{"doc":3}}"##;
                            let client = client(vec![response(200, &[], body)]);
                            let output = client
                                .put_choice()
                                .document_union_decode_mode(DocumentUnionDecodeMode::V2)
                                .send()
                                .await
                                .unwrap();
                            assert_eq!(output.choice, Some(Choice::DocV2(DocumentV2::from(1u64))));
                            let holder = output.holder.unwrap();
                            assert_eq!(holder.payload, Some(v1(2)));
                            assert_eq!(holder.payload_v2.as_deref(), Some("text"));
                            assert!(format!("{holder:?}").contains("text"));
                            // `Taken` has no `DocumentV2` variant, so V2 reads its original variant.
                            assert_eq!(output.taken, Some(Taken::Doc(v1(3))));
                        }
                        """,
                        *replayTestScope(codegenContext.runtimeConfig),
                    )
                }
            }

        operationSources(crateDir, "get_choice") shouldNotContain "DocumentUnionDecodeMode"
        operationSources(crateDir, "stream_choices") shouldNotContain "DocumentUnionDecodeMode"
        crateDir.resolve("src/event_stream_serde.rs").readText() shouldNotContain "DocumentUnionDecodeMode"
        operationSources(crateDir, "put_choice") shouldContain "pub fn document_union_decode_mode("
        crateDir.resolve("src/types/_holder.rs").readText() shouldNotContain "DocumentV2"
        crateDir.resolve("src/types/_taken.rs").readText() shouldNotContain "DocumentV2"
    }

    /**
     * An RPC initial response is read with the `protocol_serde` parser, so an operation whose initial response holds
     * an affected union gets no mode. Its event stream can still honor the mode, so the shared unmarshaller has the
     * setter, and the response deserializer must not call it without a mode to pass.
     */
    @Test
    fun `an operation whose initial response holds an affected union reads the original variants`() {
        val model =
            """
            ${'$'}version: "2"
            namespace $SCHEMA_SERDE_NAMESPACE

            use aws.protocols#awsJson1_0

            @awsJson1_0
            service ChoiceService {
                version: "1"
                operations: [StreamChoices]
            }

            operation StreamChoices {
                output := {
                    events: Events
                    choice: Choice
                }
            }

            @streaming
            union Events {
                tick: Tick
            }

            structure Tick {
                choice: Choice
            }

            union Choice {
                doc: Document
            }
            """.asSmithyModel()

        val crateDir =
            clientIntegrationTest(model) { codegenContext, rustCrate ->
                val operation = codegenContext.model.lookup<OperationShape>("$SCHEMA_SERDE_NAMESPACE#StreamChoices")
                DocumentUnionDecodeMode.withheldReason(codegenContext, operation).shouldNotBeNull()
                rustCrate.testModule {
                    rustTemplate(
                        """
                        use crate::types::Choice;

                        #{helpers}

                        #{TokioTest}
                        async fn the_initial_response_and_events_read_the_original_variant() {
                            let body = [
                                frame(&[(":message-type", "event"), (":event-type", "initial-response")], r##"{"choice":{"doc":1}}"##),
                                frame(&[(":message-type", "event"), (":event-type", "tick")], r##"{"choice":{"doc":2}}"##),
                            ]
                            .concat();
                            let client = client(vec![response(200, &[("content-type", "application/vnd.amazon.eventstream")], body)]);
                            let mut output = client.stream_choices().send().await.unwrap();
                            assert_eq!(output.choice, Some(Choice::Doc(v1(1))));
                            let event = output.events.recv().await.unwrap().unwrap();
                            assert_eq!(event.as_tick().unwrap().choice, Some(Choice::Doc(v1(2))));
                        }
                        """,
                        *replayTestScope(codegenContext.runtimeConfig),
                    )
                }
            }

        crateDir.resolve("src/event_stream_serde.rs").readText() shouldContain "pub fn with_document_union_decode_mode("
        operationSources(crateDir, "stream_choices") shouldNotContain "DocumentUnionDecodeMode"
    }

    private fun operationSources(
        crateDir: Path,
        operation: String,
    ): String =
        Files.walk(crateDir.resolve("src/operation/$operation")).use { paths ->
            paths.filter { it.extension == "rs" }.map { it.readText() }.toList()
        }.joinToString("\n")

    /**
     * `#{helpers}`: a client that replays canned responses, an event-stream frame builder, and `v1(n)` for a
     * `Document` number. Also provides `#{DocumentV2}` and `#{TokioTest}`.
     */
    private fun replayTestScope(runtimeConfig: RuntimeConfig): Array<Pair<String, Any>> {
        val testUtil = CargoDependency.smithyHttpClientTestUtil(runtimeConfig).toType()
        val types = RuntimeType.smithyTypes(runtimeConfig)
        val scope =
            arrayOf(
                "Document" to RuntimeType.document(runtimeConfig),
                "Number" to types.resolve("Number"),
                "SdkBody" to RuntimeType.sdkBody(runtimeConfig),
                "http_1x" to CargoDependency.Http1x.toType(),
                "ReplayEvent" to testUtil.resolve("test_util::ReplayEvent"),
                "StaticReplayClient" to testUtil.resolve("test_util::StaticReplayClient"),
                "Message" to types.resolve("event_stream::Message"),
                "Header" to types.resolve("event_stream::Header"),
                "HeaderValue" to types.resolve("event_stream::HeaderValue"),
                "write_message_to" to RuntimeType.smithyEventStream(runtimeConfig).resolve("frame::write_message_to"),
            )
        return arrayOf(
            "helpers" to
                writable {
                    rustTemplate(
                        """
                        fn response(status: u16, headers: &[(&str, &str)], body: impl Into<#{SdkBody}>) -> #{http_1x}::Response<#{SdkBody}> {
                            let mut builder = #{http_1x}::Response::builder().status(status);
                            for (name, value) in headers {
                                builder = builder.header(*name, *value);
                            }
                            builder.body(body.into()).unwrap()
                        }

                        fn client(responses: Vec<#{http_1x}::Response<#{SdkBody}>>) -> crate::Client {
                            let events = responses
                                .into_iter()
                                .map(|response| {
                                    #{ReplayEvent}::new(
                                        #{http_1x}::Request::builder().uri("http://localhost:1234/").body(#{SdkBody}::empty()).unwrap(),
                                        response,
                                    )
                                })
                                .collect();
                            let config = crate::Config::builder()
                                .endpoint_url("http://localhost:1234")
                                .http_client(#{StaticReplayClient}::new(events))
                                .behavior_version_latest()
                                .build();
                            crate::Client::from_conf(config)
                        }

                        /// An event-stream frame with string `headers`, a JSON content type, and `body`.
                        fn frame(headers: &[(&str, &str)], body: &str) -> Vec<u8> {
                            let mut all: Vec<#{Header}> = headers
                                .iter()
                                .map(|(name, value)| #{Header}::new(name.to_string(), #{HeaderValue}::String(value.to_string().into())))
                                .collect();
                            all.push(#{Header}::new(":content-type", #{HeaderValue}::String("application/json".into())));
                            let mut buffer = Vec::new();
                            #{write_message_to}(&#{Message}::new_from_parts(all, body.to_owned()), &mut buffer).unwrap();
                            buffer
                        }

                        fn v1(value: u64) -> #{Document} {
                            #{Document}::Number(#{Number}::PosInt(value))
                        }
                        """,
                        *scope,
                    )
                },
            "DocumentV2" to RuntimeType.documentV2(runtimeConfig),
            // Renders `#[tokio::test]` and adds the `tokio` dev-dependency it needs.
            "TokioTest" to writable { Attribute.TokioTest.render(this) },
        )
    }

    companion object {
        private const val SCHEMA_SERDE_NAMESPACE = "smithy.rust.codegen.test.schemaheaders"
    }
}
