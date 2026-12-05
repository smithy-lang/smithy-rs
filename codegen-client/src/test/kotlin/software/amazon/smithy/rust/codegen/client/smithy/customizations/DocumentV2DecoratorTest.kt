/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy.customizations

import io.kotest.matchers.collections.shouldNotBeEmpty
import io.kotest.matchers.shouldBe
import io.kotest.matchers.string.shouldContain
import io.kotest.matchers.string.shouldNotContain
import org.junit.jupiter.api.Test
import software.amazon.smithy.rust.codegen.client.smithy.ClientCodegenContext
import software.amazon.smithy.rust.codegen.client.smithy.customize.ClientCodegenDecorator
import software.amazon.smithy.rust.codegen.client.testutil.clientIntegrationTest
import software.amazon.smithy.rust.codegen.core.rustlang.CargoDependency
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.testutil.ClientAdditionalSettings
import software.amazon.smithy.rust.codegen.core.testutil.IntegrationTestParams
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import software.amazon.smithy.rust.codegen.core.testutil.integrationTest
import software.amazon.smithy.rust.codegen.core.testutil.testModule
import software.amazon.smithy.rust.codegen.core.testutil.tokioTest
import java.nio.file.Files
import java.nio.file.Path
import kotlin.io.path.extension
import kotlin.io.path.readText

class DocumentV2DecoratorTest {
    /**
     * The `Foo` model. [SCHEMA_SERDE_NAMESPACE] is listed in `SchemaSerdeAllowlist`, so the client uses schema serde
     * only, whichever protocols the allowlist enables, unless the `disableSchemaSerde` setting turns it off.
     */
    private fun model(namespace: String) =
        """
        ${'$'}version: "2"
        namespace $namespace

        use aws.protocols#awsJson1_0

        @awsJson1_0
        service FooService {
            version: "1"
            operations: [Foo, FooStream]
        }

        operation Foo {
            input := {
                payload: Document
                payloadList: DocumentList
                payloadMap: DocumentMap
                sparsePayloadList: SparseDocumentList
                nestedPayloadList: DocumentListList
                data: FooData
                choice: FooChoice
                name: String
            }
            output := {
                payload: Document
                data: FooData
            }
            errors: [FooError]
        }

        operation FooStream {
            output := {
                events: Events
                payload: Document
            }
        }

        @streaming
        union Events {
            tick: Tick
        }

        structure Tick {
            value: String
        }

        structure FooData {
            @required
            body: Document

            @deprecated
            legacy: Document

            type: Document
        }

        union FooChoice {
            doc: Document
            docs: DocumentList
            documentMap: DocumentMap
            @deprecated
            legacyDoc: Document
            secret: SecretDocument
            text: String
        }

        @sensitive
        document SecretDocument

        @error("client")
        structure FooError {
            message: String
            details: Document
        }

        list DocumentList {
            member: Document
        }

        map DocumentMap {
            key: String
            value: Document
        }

        @sparse
        list SparseDocumentList {
            member: Document
        }

        list DocumentListList {
            member: DocumentList
        }
        """.asSmithyModel()

    @Test
    fun `document members get DocumentV2 companions`() {
        val crateDir =
            clientIntegrationTest(model(SCHEMA_SERDE_NAMESPACE)) { codegenContext, rustCrate ->
                requireSchemaSerde(codegenContext)
                val moduleName = codegenContext.moduleUseName()
                rustCrate.integrationTest("document_v2") {
                    rustTemplate(
                        """
                        use $moduleName::operation::foo::{FooInput, FooOutput};
                        use $moduleName::types::error::FooError;
                        use $moduleName::types::{FooChoice, FooData};
                        use #{Document};
                        use #{DocumentV2};

                        // Converts to the V1 string "AQID".
                        fn blob() -> DocumentV2 {
                            DocumentV2::Blob(vec![1, 2, 3])
                        }

                        fn v1(value: &str) -> Document {
                            Document::from(value)
                        }

                        ##[test]
                        fn a_document_value_has_no_companion() {
                            let input = FooInput::builder().payload(v1("v1")).build().unwrap();
                            assert_eq!(input.payload, Some(v1("v1")));
                            assert_eq!(input.payload_v2(), None);
                        }

                        ##[test]
                        fn a_companion_sets_the_public_field() {
                            let input = FooInput::builder().payload_v2(blob()).build().unwrap();
                            assert_eq!(input.payload_v2(), Some(&blob()));
                            assert_eq!(input.payload, Some(v1("AQID")));
                            assert_eq!(input.payload(), Some(&v1("AQID")));
                        }

                        ##[test]
                        fn the_companion_wins_in_either_order() {
                            for builder in [
                                FooInput::builder().payload(v1("v1")).payload_v2(blob()),
                                FooInput::builder().payload_v2(blob()).payload(v1("v1")),
                            ] {
                                assert_eq!(builder.get_payload(), &Some(v1("v1")));
                                assert_eq!(builder.get_payload_v2(), &Some(blob()));
                                let input = builder.build().unwrap();
                                assert_eq!(input.payload, Some(v1("AQID")));
                                assert_eq!(input.payload_v2(), Some(&blob()));
                            }
                        }

                        ##[test]
                        fn clearing_the_companion_restores_the_document_value() {
                            let builder = FooInput::builder()
                                .payload(v1("v1"))
                                .payload_v2(blob())
                                .set_payload_v2(None);
                            assert_eq!(builder.get_payload_v2(), &None);
                            let input = builder.build().unwrap();
                            assert_eq!(input.payload, Some(v1("v1")));
                            assert_eq!(input.payload_v2(), None);
                        }

                        ##[test]
                        fn collections_convert_each_document() {
                            let input = FooInput::builder()
                                .payload_list_v2(blob())
                                .payload_list_v2(DocumentV2::from(true))
                                .payload_map_v2("key", blob())
                                .set_sparse_payload_list_v2(Some(vec![Some(blob()), None]))
                                .nested_payload_list_v2(vec![blob()])
                                .build()
                                .unwrap();
                            assert_eq!(input.payload_list, Some(vec![v1("AQID"), Document::from(true)]));
                            assert_eq!(input.payload_list_v2(), Some(&[blob(), DocumentV2::from(true)][..]));
                            assert_eq!(input.payload_map.as_ref().unwrap().get("key"), Some(&v1("AQID")));
                            assert_eq!(input.payload_map_v2().unwrap().get("key"), Some(&blob()));
                            assert_eq!(input.sparse_payload_list, Some(vec![Some(v1("AQID")), None]));
                            assert_eq!(input.sparse_payload_list_v2(), Some(&[Some(blob()), None][..]));
                            assert_eq!(input.nested_payload_list, Some(vec![vec![v1("AQID")]]));
                            assert_eq!(input.nested_payload_list_v2(), Some(&[vec![blob()]][..]));
                        }

                        ##[test]
                        fn either_form_satisfies_a_required_member() {
                            let data = FooData::builder().body(v1("v1")).build().unwrap();
                            assert_eq!(data.body, v1("v1"));
                            assert_eq!(data.body_v2(), None);

                            let data = FooData::builder().body_v2(blob()).build().unwrap();
                            assert_eq!(data.body, v1("AQID"));
                            assert_eq!(data.body(), &v1("AQID"));
                            assert_eq!(data.body_v2(), Some(&blob()));

                            let error = FooData::builder().build().unwrap_err();
                            assert!(error.to_string().contains("body"), "{error}");
                        }

                        ##[test]
                        fn equality_and_debug_ignore_the_companion() {
                            let from_v1 = FooData::builder().body(v1("AQID")).build().unwrap();
                            let from_v2 = FooData::builder().body_v2(blob()).build().unwrap();
                            assert_eq!(from_v1, from_v2);
                            assert_eq!(format!("{from_v1:?}"), format!("{from_v2:?}"));
                            assert_eq!(
                                format!("{from_v2:?}"),
                                r##"FooData { body: String("AQID"), legacy: None, r##type: None }"##
                            );

                            // Builders compare and print their own fields, and leave out the companion in `Debug`.
                            let builder = FooData::builder().body(v1("AQID"));
                            assert_ne!(builder.clone().body_v2(blob()), builder);
                            assert_eq!(format!("{:?}", builder.clone().body_v2(blob())), format!("{builder:?}"));
                        }

                        ##[test]
                        fn raw_identifier_members_get_plain_companion_names() {
                            let data = FooData::builder().body(v1("v1")).type_v2(blob()).build().unwrap();
                            assert_eq!(data.r##type, Some(v1("AQID")));
                            assert_eq!(data.type_v2(), Some(&blob()));
                        }

                        ##[test]
                        fn clone_keeps_the_companion() {
                            let data = FooData::builder().body_v2(blob()).build().unwrap();
                            assert_eq!(data.clone().body_v2(), Some(&blob()));
                        }

                        ##[test]
                        fn public_fields_stay_readable_and_writable() {
                            let mut output = FooOutput::builder().payload_v2(blob()).build();
                            let FooOutput { payload, .. } = &output;
                            assert_eq!(payload, &Some(v1("AQID")));

                            // Once the public field changes, the companion no longer describes it.
                            output.payload = Some(v1("changed"));
                            assert_eq!(output.payload(), Some(&v1("changed")));
                            assert_eq!(output.payload_v2(), None);
                            output.payload = None;
                            assert_eq!(output.payload_v2(), None);

                            // Restoring the field's value makes the companion current again.
                            output.payload = Some(v1("AQID"));
                            assert_eq!(output.payload_v2(), Some(&blob()));

                            // The same holds for a required field, which isn't an `Option`, and for collections.
                            let mut data = FooData::builder().body_v2(blob()).build().unwrap();
                            data.body = v1("changed");
                            assert_eq!(data.body_v2(), None);

                            let mut input = FooInput::builder().payload_list_v2(blob()).build().unwrap();
                            input.payload_list.as_mut().unwrap().push(v1("added"));
                            assert_eq!(input.payload_list_v2(), None);
                        }

                        ##[test]
                        fn errors_have_companions() {
                            let error = FooError::builder().message("oops").details_v2(blob()).build();
                            assert_eq!(error.details, Some(v1("AQID")));
                            assert_eq!(error.details_v2(), Some(&blob()));
                        }

                        ##[test]
                        fn union_variants_have_an_additive_document_v2_form() {
                            let legacy = FooChoice::Doc(v1("v1"));
                            assert_eq!(legacy.as_doc(), Ok(&v1("v1")));
                            assert!(!legacy.is_doc_v2());

                            let choice = FooChoice::DocV2(blob());
                            assert_eq!(choice.as_doc_v2(), Ok(&blob()));
                            assert!(choice.is_doc_v2());
                            assert_eq!(choice.as_doc(), Err(&choice));

                            let docs = FooChoice::DocsV2(vec![blob()]);
                            assert_eq!(docs.as_docs_v2(), Ok(&vec![blob()]));

                            let document_map = FooChoice::DocumentMapV2(
                                [("key".to_owned(), blob())].into_iter().collect()
                            );
                            assert_eq!(document_map.as_document_map_v2().unwrap()["key"], blob());

                            assert_eq!(
                                format!("{:?}", FooChoice::SecretV2(blob())),
                                "*** Sensitive Data Redacted ***"
                            );
                        }

                        ##[test]
                        fn fluent_builders_delegate_to_the_input_builder() {
                            let (http_client, _request) = #{capture_request}(None);
                            let config = $moduleName::Config::builder()
                                .endpoint_url("http://localhost:1234")
                                .http_client(http_client)
                                .build();
                            let client = $moduleName::Client::from_conf(config);
                            let fluent = client
                                .foo()
                                .payload(v1("v1"))
                                .payload_v2(blob())
                                .payload_list_v2(blob())
                                .payload_map_v2("key", blob());
                            assert_eq!(fluent.get_payload_v2(), &Some(blob()));
                            assert_eq!(fluent.as_input().get_payload_list_v2(), &Some(vec![blob()]));
                            assert_eq!(fluent.get_payload_map_v2().as_ref().unwrap().get("key"), Some(&blob()));

                            let fluent = fluent.set_payload_v2(None);
                            assert_eq!(fluent.get_payload_v2(), &None);
                            assert_eq!(fluent.get_payload(), &Some(v1("v1")));
                        }
                        """,
                        "Document" to RuntimeType.document(codegenContext.runtimeConfig),
                        "DocumentV2" to RuntimeType.documentV2(codegenContext.runtimeConfig),
                        "capture_request" to RuntimeType.captureRequest(codegenContext.runtimeConfig),
                    )
                }
            }

        val sources =
            Files.walk(crateDir.resolve("src")).use { paths ->
                paths.filter { it.extension == "rs" }.map { it.readText() }.toList()
            }.joinToString("\n")

        // The output of an event stream operation with an initial response gets `into_builder`, which must carry the
        // companion while it is current. Compiling it checks the types; this checks that the setter is there.
        sources shouldContain "into_current_companion(self.payload_v2.0, self.payload.as_ref()))"

        // A deprecated member's `DocumentV2` methods are deprecated too.
        val legacyMethods = Regex("""(#\[deprecated]\s*)?pub fn (set_|get_)?legacy_v2\(""").findAll(sources).toList()
        legacyMethods.shouldNotBeEmpty()
        legacyMethods.forEach { it.groupValues[1].isNotEmpty() shouldBe true }

        // A deprecated member's additive union variant and accessors are deprecated too.
        val legacyUnionItems =
            Regex(
                """(?m)^\s*(#\[deprecated[^]]*]\s*)?(?:LegacyDocV2\(|pub fn (?:as_|is_)legacy_doc_v2\()""",
            ).findAll(sources).toList()
        legacyUnionItems.shouldNotBeEmpty()
        legacyUnionItems.forEach { it.groupValues[1].isNotEmpty() shouldBe true }
    }

    @Test
    fun `schema serde writes and reads the DocumentV2 companion`() {
        val crateDir =
            clientIntegrationTest(model(SCHEMA_SERDE_NAMESPACE)) { codegenContext, rustCrate ->
                requireSchemaSerde(codegenContext)
                val runtimeConfig = codegenContext.runtimeConfig
                val smithySchema = RuntimeType.smithySchema(runtimeConfig)
                rustCrate.testModule {
                    rustTemplate(
                        """
                        use crate::operation::foo::{FooInput, FooOutput};
                        use crate::types::error::FooError;
                        use crate::types::{FooChoice, FooData};
                        use #{Codec};
                        use #{SerializableStruct};
                        use #{ShapeDeserializer};
                        use #{ShapeSerializer};
                        use #{BigDecimal};
                        use #{BigInteger};
                        use #{Document};
                        use #{DocumentObject};
                        use #{DocumentV2};
                        use std::str::FromStr;

                        const BIG: &str = "123456789012345678901234567890";

                        // JSON writes this value as a number, and `Document` holds it as the nearest `f64`.
                        fn big() -> DocumentV2 {
                            DocumentV2::BigInteger(BigInteger::from_str(BIG).unwrap())
                        }

                        fn v1(value: &str) -> Document {
                            Document::from(value)
                        }

                        fn json(value: &dyn SerializableStruct) -> String {
                            let mut ser = #{JsonCodec}::default().create_serializer();
                            ser.write_struct(value.schema(), value).unwrap();
                            String::from_utf8(ser.finish()).unwrap()
                        }

                        fn deser(json: &str) -> impl ShapeDeserializer + '_ {
                            #{JsonCodec}::default().create_deserializer(json.as_bytes())
                        }

                        // What reading `json` as a `Document` gives, which is what the public field held before
                        // `DocumentV2`.
                        fn read_v1(json: &str) -> Document {
                            deser(json).read_document(&#{DocumentSchema}).unwrap()
                        }

                        fn big_v1() -> Document {
                            read_v1(BIG)
                        }

                        ##[test]
                        fn the_document_field_is_written_without_a_companion() {
                            let input = FooInput::builder().payload(v1("v1")).build().unwrap();
                            assert_eq!(json(&input), r##"{"payload":"v1"}"##);
                        }

                        ##[test]
                        fn the_companion_is_written_in_place_of_the_document_field() {
                            for builder in [
                                FooInput::builder().payload_v2(big()),
                                FooInput::builder().payload(v1("v1")).payload_v2(big()),
                                FooInput::builder().payload_v2(big()).payload(v1("v1")),
                            ] {
                                let input = builder.build().unwrap();
                                assert_eq!(input.payload, Some(big_v1()));
                                assert_eq!(json(&input), format!(r##"{{"payload":{BIG}}}"##));
                            }
                        }

                        ##[test]
                        fn clearing_the_companion_writes_the_document_field() {
                            let input = FooInput::builder()
                                .payload(v1("v1"))
                                .payload_v2(big())
                                .set_payload_v2(None)
                                .build()
                                .unwrap();
                            assert_eq!(json(&input), r##"{"payload":"v1"}"##);
                        }

                        ##[test]
                        fn changing_the_public_field_takes_priority_over_the_companion() {
                            let mut input = FooInput::builder().payload(v1("before")).build().unwrap();
                            input.payload = Some(v1("after"));
                            assert_eq!(json(&input), r##"{"payload":"after"}"##);

                            let mut input = FooInput::builder().payload_v2(big()).build().unwrap();
                            input.payload = Some(v1("after"));
                            assert_eq!(json(&input), r##"{"payload":"after"}"##);

                            // A companion that was read, rather than set with a builder method, works the same way.
                            let text = format!(r##"{{"payload":{BIG}}}"##);
                            let mut input = FooInput::deserialize(&mut deser(&text)).unwrap();
                            input.payload = Some(v1("after"));
                            assert_eq!(json(&input), r##"{"payload":"after"}"##);

                            // Clearing the field writes nothing for the member.
                            input.payload = None;
                            assert_eq!(json(&input), "{}");

                            // Restoring the field's value writes the exact form again.
                            input.payload = Some(big_v1());
                            assert_eq!(json(&input), text);
                        }

                        ##[test]
                        fn editing_a_response_struct_changes_what_is_resent() {
                            let output = FooOutput::deserialize(&mut deser(
                                &format!(r##"{{"data":{{"body":{BIG},"type":"before"}}}}"##),
                            ))
                            .unwrap();
                            let mut data = output.data.unwrap();

                            // Unchanged, the nested structure is resent exactly.
                            let input = FooInput::builder().data(data.clone()).build().unwrap();
                            assert_eq!(json(&input), format!(r##"{{"data":{{"body":{BIG},"type":"before"}}}}"##));

                            data.r##type = Some(v1("after"));
                            let input = FooInput::builder().data(data).build().unwrap();
                            assert_eq!(json(&input), format!(r##"{{"data":{{"body":{BIG},"type":"after"}}}}"##));
                        }

                        ##[test]
                        fn editing_a_collection_read_from_a_response_changes_what_is_resent() {
                            let text = format!(r##"{{"payloadList":[{BIG}],"payloadMap":{{"key":{BIG}}}}}"##);
                            let mut input = FooInput::deserialize(&mut deser(&text)).unwrap();
                            assert_eq!(json(&input), text);

                            input.payload_list.as_mut().unwrap()[0] = v1("edited");
                            input.payload_map.as_mut().unwrap().insert("key".to_string(), v1("edited"));
                            assert_eq!(
                                json(&input),
                                r##"{"payloadList":["edited"],"payloadMap":{"key":"edited"}}"##,
                            );
                        }

                        ##[test]
                        fn object_members_keep_their_order() {
                            let object = DocumentObject::from([
                                ("z".to_string(), DocumentV2::from(1u64)),
                                ("a".to_string(), DocumentV2::from(2u64)),
                            ]);
                            let input = FooInput::builder().payload_v2(object.into()).build().unwrap();
                            assert_eq!(json(&input), r##"{"payload":{"z":1,"a":2}}"##);
                        }

                        ##[test]
                        fn collections_write_their_companions() {
                            let input = FooInput::builder()
                                .payload_list_v2(big())
                                .payload_map_v2("key", big())
                                .set_sparse_payload_list_v2(Some(vec![Some(big()), None]))
                                .nested_payload_list_v2(vec![big()])
                                .build()
                                .unwrap();
                            assert_eq!(
                                json(&input),
                                format!(
                                    r##"{{"payloadList":[{BIG}],"payloadMap":{{"key":{BIG}}},"sparsePayloadList":[{BIG},null],"nestedPayloadList":[[{BIG}]]}}"##
                                ),
                            );
                        }

                        ##[test]
                        fn nested_structures_and_errors_write_their_companions() {
                            let data = FooData::builder().body_v2(big()).type_v2(big()).build().unwrap();
                            let input = FooInput::builder().data(data).build().unwrap();
                            assert_eq!(
                                json(&input),
                                format!(r##"{{"data":{{"body":{BIG},"type":{BIG}}}}}"##),
                            );

                            let error = FooError::builder().details_v2(big()).build();
                            assert_eq!(json(&error), format!(r##"{{"details":{BIG}}}"##));
                        }

                        ##[test]
                        fn union_variants_write_both_document_forms_under_the_modeled_member() {
                            let input = FooInput::builder().choice(FooChoice::Doc(v1("v1"))).build().unwrap();
                            assert_eq!(json(&input), r##"{"choice":{"doc":"v1"}}"##);

                            let input = FooInput::builder().choice(FooChoice::DocV2(big())).build().unwrap();
                            assert_eq!(json(&input), format!(r##"{{"choice":{{"doc":{BIG}}}}}"##));

                            let input = FooInput::builder()
                                .choice(FooChoice::DocsV2(vec![big()]))
                                .build()
                                .unwrap();
                            assert_eq!(json(&input), format!(r##"{{"choice":{{"docs":[{BIG}]}}}}"##));

                            let input = FooInput::builder()
                                .choice(FooChoice::DocumentMapV2(
                                    [("key".to_owned(), big())].into_iter().collect()
                                ))
                                .build()
                                .unwrap();
                            assert_eq!(
                                json(&input),
                                format!(r##"{{"choice":{{"documentMap":{{"key":{BIG}}}}}}}"##)
                            );
                        }

                        ##[test]
                        fn a_member_is_read_into_its_companion_and_the_field_matches_read_document() {
                            let document = r##"{"pi":3.14159265358979323846,"big":123456789012345678901234567890,"small":42}"##;
                            let output = FooOutput::deserialize(&mut deser(&format!(r##"{{"payload":{document}}}"##))).unwrap();

                            let payload = output.payload_v2().unwrap().as_object().unwrap();
                            assert_eq!(payload.keys().map(String::as_str).collect::<Vec<_>>(), ["pi", "big", "small"]);
                            assert_eq!(
                                payload["pi"],
                                DocumentV2::BigDecimal(BigDecimal::from_str("3.14159265358979323846").unwrap())
                            );
                            assert_eq!(payload["big"], big());
                            assert_eq!(payload["small"], DocumentV2::from(42u64));

                            // The public field holds what reading a `Document` gives, without a getter call.
                            assert_eq!(output.payload, Some(read_v1(document)));
                            assert_eq!(output.payload(), Some(&read_v1(document)));

                            // An explicit null leaves both empty, as it left the field before.
                            let output = FooOutput::deserialize(&mut deser(r##"{"payload":null}"##)).unwrap();
                            assert_eq!(output.payload, None);
                            assert_eq!(output.payload_v2(), None);
                        }

                        ##[test]
                        fn collections_nested_structures_and_errors_read_into_their_companions() {
                            let input = FooInput::deserialize(&mut deser(&format!(
                                r##"{{"payloadList":[{BIG}],"payloadMap":{{"key":{BIG}}},"sparsePayloadList":[{BIG},null],"nestedPayloadList":[[{BIG}]],"data":{{"body":{BIG}}}}}"##
                            )))
                            .unwrap();
                            assert_eq!(input.payload_list_v2(), Some(&[big()][..]));
                            assert_eq!(input.payload_list, Some(vec![big_v1()]));
                            assert_eq!(input.payload_map_v2().unwrap()["key"], big());
                            assert_eq!(input.payload_map.as_ref().unwrap()["key"], big_v1());
                            assert_eq!(input.sparse_payload_list_v2(), Some(&[Some(big()), None][..]));
                            assert_eq!(input.sparse_payload_list, Some(vec![Some(big_v1()), None]));
                            assert_eq!(input.nested_payload_list_v2(), Some(&[vec![big()]][..]));
                            assert_eq!(input.nested_payload_list, Some(vec![vec![big_v1()]]));
                            let data = input.data.unwrap();
                            assert_eq!(data.body_v2(), Some(&big()));
                            assert_eq!(data.body, big_v1());

                            let error = FooError::deserialize(&mut deser(&format!(r##"{{"details":{BIG}}}"##))).unwrap();
                            assert_eq!(error.details_v2(), Some(&big()));
                            assert_eq!(error.details, Some(big_v1()));
                        }

                        ##[test]
                        fn union_variants_read_the_document_v1_form_by_default() {
                            let input = FooInput::deserialize(&mut deser(&format!(r##"{{"choice":{{"doc":{BIG}}}}}"##))).unwrap();
                            let choice = input.choice.unwrap();
                            assert_eq!(choice, FooChoice::Doc(big_v1()));
                            assert!(!choice.is_doc_v2());
                        }

                        ##[test]
                        fn union_variants_read_the_document_v2_form_in_v2_mode() {
                            let read = |json: String| {
                                #{DocumentUnionDecodeMode}::V2
                                    .read_with(&mut deser(&json), |d| FooInput::deserialize(d))
                                    .unwrap()
                                    .choice
                                    .unwrap()
                            };
                            assert_eq!(read(format!(r##"{{"choice":{{"doc":{BIG}}}}}"##)), FooChoice::DocV2(big()));
                            assert_eq!(read(format!(r##"{{"choice":{{"docs":[{BIG},1]}}}}"##)), FooChoice::DocsV2(vec![big(), DocumentV2::from(1u64)]));
                            let FooChoice::DocumentMapV2(map) = read(format!(r##"{{"choice":{{"documentMap":{{"key":{BIG}}}}}}}"##)) else {
                                panic!("expected DocumentMapV2");
                            };
                            assert_eq!(map["key"], big());
                            assert_eq!(read(r##"{"choice":{"secret":"s"}}"##.into()), FooChoice::SecretV2(DocumentV2::from("s")));
                            // A member without documents reads the same in either mode.
                            assert_eq!(read(r##"{"choice":{"text":"t"}}"##.into()), FooChoice::Text("t".into()));
                        }

                        ##[test]
                        fn a_value_read_is_written_back_unchanged() {
                            let text = format!(r##"{{"payload":{{"z":{BIG},"a":0.1234567890123456789}}}}"##);
                            let input = FooInput::deserialize(&mut deser(&text)).unwrap();
                            assert_eq!(json(&input), text);
                        }

                        ##[test]
                        fn a_union_value_read_in_v2_mode_is_written_back_unchanged() {
                            let text = format!(r##"{{"choice":{{"doc":{BIG}}}}}"##);
                            let mut input = #{DocumentUnionDecodeMode}::V2
                                .read_with(&mut deser(&text), |d| FooInput::deserialize(d))
                                .unwrap();
                            assert_eq!(json(&input), text);

                            // A union value holds one variant, so replacing it leaves no `DocumentV2` copy behind.
                            input.choice = Some(FooChoice::Doc(v1("v1")));
                            assert_eq!(json(&input), r##"{"choice":{"doc":"v1"}}"##);
                        }
                        """,
                        "Codec" to smithySchema.resolve("codec::Codec"),
                        "SerializableStruct" to smithySchema.resolve("serde::SerializableStruct"),
                        "ShapeDeserializer" to smithySchema.resolve("serde::ShapeDeserializer"),
                        "ShapeSerializer" to smithySchema.resolve("serde::ShapeSerializer"),
                        "DocumentSchema" to smithySchema.resolve("prelude::DOCUMENT"),
                        "JsonCodec" to RuntimeType.smithyJson(runtimeConfig).resolve("codec::JsonCodec"),
                        "BigDecimal" to RuntimeType.bigDecimal(runtimeConfig),
                        "BigInteger" to RuntimeType.bigInteger(runtimeConfig),
                        "Document" to RuntimeType.document(runtimeConfig),
                        "DocumentObject" to RuntimeType.smithyTypes(runtimeConfig).resolve("document::DocumentObject"),
                        "DocumentV2" to RuntimeType.documentV2(runtimeConfig),
                        "DocumentUnionDecodeMode" to smithySchema.resolve("serde::DocumentUnionDecodeMode"),
                    )

                    tokioTest("the_client_sends_the_companion") {
                        rustTemplate(
                            """
                            let (http_client, request) = #{capture_request}(None);
                            let config = crate::Config::builder()
                                .endpoint_url("http://localhost:1234")
                                .http_client(http_client)
                                .behavior_version_latest()
                                .build();
                            let client = crate::Client::from_conf(config);
                            let _ = client.foo().payload(v1("v1")).payload_v2(big()).send().await;
                            let request = request.expect_request();
                            let body = std::str::from_utf8(request.body().bytes().unwrap()).unwrap();
                            assert_eq!(body, format!(r##"{{"payload":{BIG}}}"##));
                            """,
                            "capture_request" to RuntimeType.captureRequest(runtimeConfig),
                        )
                    }

                    tokioTest("the_client_reads_the_companion") {
                        rustTemplate(
                            """
                            let response = #{http_1x}::Response::builder()
                                .status(200)
                                .body(#{SdkBody}::from(format!(r##"{{"payload":{BIG}}}"##)))
                                .unwrap();
                            let (http_client, _request) = #{capture_request}(Some(response));
                            let config = crate::Config::builder()
                                .endpoint_url("http://localhost:1234")
                                .http_client(http_client)
                                .behavior_version_latest()
                                .build();
                            let client = crate::Client::from_conf(config);
                            let output = client.foo().send().await.unwrap();
                            assert_eq!(output.payload_v2(), Some(&big()));
                            assert_eq!(output.payload, Some(big_v1()));
                            """,
                            "capture_request" to RuntimeType.captureRequest(runtimeConfig),
                            "http_1x" to CargoDependency.Http1x.toType(),
                            "SdkBody" to RuntimeType.sdkBody(runtimeConfig),
                        )
                    }
                }
            }

        val sources =
            Files.walk(crateDir.resolve("src")).use { paths ->
                paths.filter { it.extension == "rs" }.map { it.readText() }.toList()
            }.joinToString("\n")
        // Both Rust variants serialize with the original member schema, and deserialization picks the variant
        // from the deserializer's `DocumentUnionDecodeMode`.
        sources shouldContain "ser.write_document(&FOOCHOICE_MEMBER_DOC, val)?;"
        sources shouldContain "ser.write_document_v2(&FOOCHOICE_MEMBER_DOC, val)?;"
        sources shouldContain "Self::Doc(deser.read_document(member)?)"
        sources shouldContain "Self::DocV2(deser.read_document_v2(member)?)"
    }

    @Test
    fun `clients without schema serde get no companions`() {
        // `SchemaSerdeAllowlist` enables awsJson1_0 for every namespace, so only the `disableSchemaSerde` setting
        // can turn schema serde off.
        val crateDir =
            clientIntegrationTest(
                model(SCHEMA_SERDE_NAMESPACE),
                params =
                    IntegrationTestParams(
                        cargoCommand = "cargo test --features behavior-version-latest",
                        additionalSettings =
                            ClientAdditionalSettings.builder()
                                .disableSchemaSerde()
                                .build()
                                .toObjectNode(),
                    ),
            ) { codegenContext, _ ->
                check(!SchemaSerdeAllowlist.usesSchemaSerdeExclusively(codegenContext)) {
                    "this test must generate a client without schema serde; check that `disableSchemaSerde` still " +
                        "turns it off"
                }
            }

        val sources = assertNoDocumentV2(crateDir)
        // Structures with documents keep their `Debug` derive.
        sources shouldContain Regex("""derive\([^)]*::std::fmt::Debug[^)]*\)]\s*pub struct FooData """)
    }

    @Test
    fun `clients that a decorator keeps on legacy serde get no companions`() {
        val legacySerde =
            object : ClientCodegenDecorator {
                override val name: String = "LegacySerde"
                override val order: Byte = 0

                override fun requiresLegacySerde(codegenContext: ClientCodegenContext): Boolean = true
            }
        val crateDir =
            clientIntegrationTest(
                model(SCHEMA_SERDE_NAMESPACE),
                params = IntegrationTestParams(cargoCommand = "cargo test --features behavior-version-latest"),
                additionalDecorators = listOf(legacySerde),
            ) { codegenContext, _ ->
                check(!SchemaSerdeAllowlist.usesSchemaSerdeExclusively(codegenContext)) {
                    "this test must generate a client without schema serde; check that `requiresLegacySerde` " +
                        "still turns it off"
                }
            }

        val sources = assertNoDocumentV2(crateDir)
        // The symbol provider can't ask decorators, so it has already removed the `Debug` derive from structures
        // with documents. They use the manual impl, which prints the same fields.
        sources shouldContain Regex("""impl\s+::std::fmt::Debug for FooData\s+\{""")
    }

    /** Asserts that the crate at [crateDir] has no `DocumentV2` APIs, and returns its sources. */
    private fun assertNoDocumentV2(crateDir: Path): String {
        val sources =
            Files.walk(crateDir.resolve("src")).use { paths ->
                paths.filter { it.extension == "rs" }.map { it.readText() }.toList()
            }.joinToString("\n")
        sources shouldNotContain "DocumentV2"
        sources shouldNotContain "payload_v2"
        sources shouldNotContain "document_union_decode_mode"
        return sources
    }

    private fun requireSchemaSerde(codegenContext: ClientCodegenContext) {
        check(SchemaSerdeAllowlist.usesSchemaSerdeExclusively(codegenContext)) {
            "this test must generate schema serde; check that $SCHEMA_SERDE_NAMESPACE is still in SchemaSerdeAllowlist"
        }
    }

    companion object {
        private const val SCHEMA_SERDE_NAMESPACE = "smithy.rust.codegen.test.schemaheaders"
    }
}
