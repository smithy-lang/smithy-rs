/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy.generators.http

import io.kotest.matchers.shouldBe
import org.junit.jupiter.api.Test
import org.junit.jupiter.params.ParameterizedTest
import org.junit.jupiter.params.provider.ValueSource
import software.amazon.smithy.model.shapes.OperationShape
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.model.shapes.StructureShape
import software.amazon.smithy.model.traits.HttpTrait
import software.amazon.smithy.rust.codegen.client.smithy.customizations.SchemaSerdeAllowlist
import software.amazon.smithy.rust.codegen.client.testutil.clientIntegrationTest
import software.amazon.smithy.rust.codegen.client.testutil.testClientCodegenContext
import software.amazon.smithy.rust.codegen.client.testutil.testSymbolProvider
import software.amazon.smithy.rust.codegen.core.rustlang.Attribute
import software.amazon.smithy.rust.codegen.core.rustlang.CargoDependency
import software.amazon.smithy.rust.codegen.core.rustlang.rust
import software.amazon.smithy.rust.codegen.core.rustlang.rustBlock
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.smithy.RustCrate
import software.amazon.smithy.rust.codegen.core.smithy.generators.operationBuildError
import software.amazon.smithy.rust.codegen.core.smithy.protocols.RestJson
import software.amazon.smithy.rust.codegen.core.smithy.transformers.OperationNormalizer
import software.amazon.smithy.rust.codegen.core.testutil.ClientAdditionalSettings
import software.amazon.smithy.rust.codegen.core.testutil.IntegrationTestParams
import software.amazon.smithy.rust.codegen.core.testutil.TestRuntimeConfig
import software.amazon.smithy.rust.codegen.core.testutil.TestWorkspace
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import software.amazon.smithy.rust.codegen.core.testutil.compileAndTest
import software.amazon.smithy.rust.codegen.core.testutil.integrationTest
import software.amazon.smithy.rust.codegen.core.testutil.renderWithModelBuilder
import software.amazon.smithy.rust.codegen.core.testutil.unitTest
import software.amazon.smithy.rust.codegen.core.util.dq
import software.amazon.smithy.rust.codegen.core.util.expectTrait

class RequestBindingGeneratorTest {
    private val baseModel =
        """
        namespace smithy.example

        @idempotent
        @http(method: "PUT", uri: "/{bucketName}/{key}", code: 200)
        operation PutObject {
            input: PutObjectRequest
        }

        list Extras {
            member: Integer
        }

        list Dates {
            member: Timestamp
        }

        @enum([
            {
                value: "variantA",
                name: "VARIANT_A",
            },
            {
                value: "variantB",
                name: "VARIANT_B",
            },
        ])
        string RequiredEnum

        @mediaType("video/quicktime")
        string Video

        map StringMap {
            key: String,
            value: String
        }

        structure PutObjectRequest {
            // Sent in the URI label named "key".
            @required
            @httpLabel
            key: Timestamp,

            // Sent in the URI label named "bucketName".
            @required
            @httpLabel
            bucketName: String,

            // Sent in the X-Dates header
            @httpHeader("X-Dates")
            dateHeaderList: Dates,

            @httpHeader("X-Ints")
            intList: Extras,

            @httpHeader("X-MediaType")
            mediaType: Video,

            // Sent in the query string as paramName
            @httpQuery("paramName")
            someValue: String,

            @httpQuery("primitive")
            primitive: PrimitiveInteger,

            @httpQuery("enabled")
            enabled: PrimitiveBoolean,

            @httpQuery("hello")
            extras: Extras,

            @required
            @httpQuery("uploadId")
            uploadId: String,

            // Sent in the body
            data: Blob,

            // Sent in the body
            additional: String,

            @httpPrefixHeaders("X-Prefix-")
            prefix: StringMap,

            @httpHeader("stringHeader")
            stringHeader: SensitiveStringHeader
        }

        @sensitive
        string SensitiveStringHeader
        """.asSmithyModel()
    private val model = OperationNormalizer.transform(baseModel)
    private val symbolProvider = testSymbolProvider(model)
    private val operationShape = model.expectShape(ShapeId.from("smithy.example#PutObject"), OperationShape::class.java)
    private val inputShape = model.expectShape(operationShape.input.get(), StructureShape::class.java)
    private val operationModule = symbolProvider.moduleForShape(inputShape)

    private fun renderOperation(rustCrate: RustCrate) {
        inputShape.renderWithModelBuilder(model, symbolProvider, rustCrate)
        rustCrate.withModule(operationModule) {
            val codegenContext = testClientCodegenContext(model)
            val bindingGen =
                RequestBindingGenerator(
                    codegenContext,
                    // Any protocol is fine for this test.
                    RestJson(codegenContext),
                    operationShape,
                )
            rustBlock("impl PutObjectInput") {
                // RequestBindingGenerator's functions expect to be rendered inside a function,
                // but the unit test needs to call some of these functions individually. This generates
                // some wrappers that can be called directly from the tests. The functions will get duplicated,
                // but that's not a problem.

                rustBlock(
                    "pub fn test_uri_query(&self, mut output: &mut String) -> Result<(), #T>",
                    TestRuntimeConfig.operationBuildError(),
                ) {
                    bindingGen.renderUpdateHttpBuilder(this)
                    rust("uri_query(self, output)")
                }

                rustBlock(
                    "pub fn test_uri_base(&self, mut output: &mut String) -> Result<(), #T>",
                    TestRuntimeConfig.operationBuildError(),
                ) {
                    bindingGen.renderUpdateHttpBuilder(this)
                    rust("uri_base(self, output)")
                }

                rustBlock(
                    "pub fn test_request_builder_base(&self) -> Result<#T, #T>",
                    RuntimeType.HttpRequestBuilder1x,
                    TestRuntimeConfig.operationBuildError(),
                ) {
                    bindingGen.renderUpdateHttpBuilder(this)
                    rust("let builder = #T::new();", RuntimeType.HttpRequestBuilder1x)
                    rust("update_http_builder(self, builder)")
                }
            }
        }
    }

    @Test
    fun `produces correct uri format strings`() {
        val httpTrait = operationShape.expectTrait<HttpTrait>()
        httpTrait.uriFormatString() shouldBe ("/{bucketName}/{key}".dq())
    }

    @Test
    fun `generates valid request bindings`() {
        val project = TestWorkspace.testProject(symbolProvider)
        renderOperation(project)
        project.withModule(operationModule) { // Currently rendering the operation renders the protocols—I want to separate that at some point.
            unitTest(
                name = "generate_uris",
                test = """
                    let ts = aws_smithy_types::DateTime::from_secs(10123125);
                    let inp = PutObjectInput::builder()
                        .bucket_name("somebucket/ok")
                        .key(ts.clone())
                        .upload_id("some-valid-id")
                        .set_extras(Some(vec![0,1,2,44]))
                        .some_value("svq!!%&")
                        .build().expect("build should succeed");
                    let mut o = String::new();
                    inp.test_uri_base(&mut o);
                    assert_eq!(o.as_str(), "/somebucket%2Fok/1970-04-28T03%3A58%3A45Z");
                    o.clear();
                    inp.test_uri_query(&mut o);
                    assert_eq!(o.as_str(), "?paramName=svq%21%21%25%26&hello=0&hello=1&hello=2&hello=44&uploadId=some-valid-id")
                """,
            )

            unitTest(
                name = "serialize_non_zero_values",
                test = """
                    let ts = aws_smithy_types::DateTime::from_secs(10123125);
                    let inp = PutObjectInput::builder()
                        .bucket_name("somebucket/ok")
                        .key(ts.clone())
                        .upload_id("some-valid-id")
                        .primitive(1)
                        .enabled(true)
                        .build().expect("build should succeed");
                    let mut o = String::new();
                    inp.test_uri_query(&mut o);
                    assert_eq!(o.as_str(), "?primitive=1&enabled=true&uploadId=some-valid-id")
                """,
            )

            unitTest(
                name = "build_http_requests",
                test = """
                    use std::collections::HashMap;
                    let ts = aws_smithy_types::DateTime::from_secs(10123125);
                    let inp = PutObjectInput::builder()
                        .bucket_name("buk")
                        .set_date_header_list(Some(vec![ts.clone()]))
                        .set_int_list(Some(vec![0,1,44]))
                        .key(ts.clone())
                        .upload_id("some-valid-id")
                        .set_extras(Some(vec![0,1]))
                        .some_value("qp")
                        .media_type("base64encodethis")
                        .prefix("k".to_string(), "😹".to_string())
                        .build().unwrap();
                    let http_request = inp.test_request_builder_base().expect("valid input").body(()).unwrap();
                    assert_eq!(http_request.uri(), "/buk/1970-04-28T03%3A58%3A45Z?paramName=qp&hello=0&hello=1&uploadId=some-valid-id");
                    assert_eq!(http_request.method(), "PUT");
                    let mut date_header = http_request.headers().get_all("X-Dates").iter();
                    assert_eq!(date_header.next().unwrap(), "Tue, 28 Apr 1970 03:58:45 GMT");
                    assert_eq!(date_header.next(), None);

                    let int_header = http_request.headers().get_all("X-Ints").iter().map(|hv|hv.to_str().unwrap()).collect::<Vec<_>>();
                    assert_eq!(int_header, vec!["0", "1", "44"]);

                    let base64_header = http_request.headers().get_all("X-MediaType").iter().map(|hv|hv.to_str().unwrap()).collect::<Vec<_>>();
                    assert_eq!(base64_header, vec!["YmFzZTY0ZW5jb2RldGhpcw=="]);

                    let prefix_header = http_request.headers().get_all("X-Prefix-k").iter().map(|hv|std::str::from_utf8(hv.as_ref()).unwrap()).collect::<Vec<_>>();
                    assert_eq!(prefix_header, vec!["😹"])
                """,
            )

            unitTest(
                name = "invalid_header_name_produces_error",
                test = """
                    use std::collections::HashMap;
                    let ts = aws_smithy_types::DateTime::from_secs(10123125);
                    let inp = PutObjectInput::builder()
                        .bucket_name("buk")
                        .key(ts.clone())
                        .upload_id("some-valid-id")
                        .prefix("😹".to_string(), "😹".to_string())
                        .build().unwrap();
                    let err = inp.test_request_builder_base().expect_err("can't make a header out of a cat emoji");
                    assert_eq!(format!("{}", err), "invalid field in input: prefix (details: `😹` cannot be used as a header name: invalid HTTP header name)");
                """,
            )

            unitTest(
                name = "invalid_prefix_header_value_produces_an_error",
                test = """
                    use std::collections::HashMap;
                    let ts = aws_smithy_types::DateTime::from_secs(10123125);
                    let inp = PutObjectInput::builder()
                        .bucket_name("buk")
                        .key(ts.clone())
                        .upload_id("some-valid-id")
                        .prefix("valid-key".to_string(), "\n can't put a newline in a header value".to_string())
                        .build().unwrap();
                    let err = inp.test_request_builder_base().expect_err("can't make a header with a newline");
                    assert_eq!(format!("{}", err), "invalid field in input: prefix (details: `\n can\'t put a newline in a header value` cannot be used as a header value: failed to parse header value)");
                """,
            )

            unitTest(
                name = "invalid_header_value_produces_an_error",
                test = """
                    let ts = aws_smithy_types::DateTime::from_secs(10123125);
                    let inp = PutObjectInput::builder()
                        .bucket_name("buk")
                        .key(ts.clone())
                        .upload_id("some-valid-id")
                        .string_header("\n is not valid")
                        .build().unwrap();
                    let err = inp.test_request_builder_base().expect_err("can't make a header with a newline");
                    // make sure we obey the sensitive trait
                    assert_eq!(format!("{}", err), "invalid field in input: string_header (details: `*** Sensitive Data Redacted ***` cannot be used as a header value: failed to parse header value)");
                """,
            )

            unitTest(
                name = "missing_uri_label_produces_an_error",
                test = """
                    let ts = aws_smithy_types::DateTime::from_secs(10123125);
                    let inp = PutObjectInput::builder()
                        // don't set bucket
                        // .bucket_name("buk")
                        .key(ts.clone())
                        .upload_id("some-valid-id")
                        .build().unwrap();
                    let err = inp.test_request_builder_base().expect_err("can't build request with bucket unset");
                    let message = err.to_string();
                    let expected = "bucket_name was missing: cannot be empty or unset";
                    assert!(message.contains(expected), "expected '{message}' to contain '{expected}'");
                """,
            )

            unitTest(
                name = "missing_timestamp_uri_label_produces_an_error",
                test = """
                    let ts = aws_smithy_types::DateTime::from_secs(10123125);
                    let inp = PutObjectInput::builder()
                        .bucket_name("buk")
                        // don't set key
                        // .key(ts.clone())
                        .upload_id("some-valid-id")
                        .build().unwrap();
                    let err = inp.test_request_builder_base().expect_err("can't build request with bucket unset");
                    let message = err.to_string();
                    let expected = "key was missing: cannot be empty or unset";
                    assert!(message.contains(expected), "expected '{message}' to contain '{expected}'");
                """,
            )

            unitTest(
                name = "empty_uri_label_produces_an_error",
                test = """
                    let ts = aws_smithy_types::DateTime::from_secs(10123125);
                    let inp = PutObjectInput::builder()
                        .bucket_name("")
                        .key(ts.clone())
                        .upload_id("some-valid-id")
                        .build().unwrap();
                    let err = inp.test_request_builder_base().expect_err("can't build request with bucket unset");
                    let message = err.to_string();
                    let expected = "bucket_name was missing: cannot be empty or unset";
                    assert!(message.contains(expected), "expected '{message}' to contain '{expected}'");
                """,
            )

            unitTest(
                name = "error_when_required_query_param_is_missing",
                test = """
                    let ts = aws_smithy_types::DateTime::from_secs(10123125);
                    let inp = PutObjectInput::builder()
                        .bucket_name("buk")
                        // don't set uploadId
                        // .upload_id("some-id")
                        .key(ts.clone())
                        .build().unwrap();
                    let err = inp.test_request_builder_base().expect_err("can't build request with uploadId unset");
                    let message = err.to_string();
                    let expected = "upload_id was missing: cannot be empty or unset";
                    assert!(message.contains(expected), "expected '{message}' to contain '{expected}'");
                """,
            )

            unitTest(
                name = "error_when_required_query_param_is_empty",
                test = """
                    let ts = aws_smithy_types::DateTime::from_secs(10123125);
                    let inp = PutObjectInput::builder()
                        .bucket_name("buk")
                        .key(ts.clone())
                        .upload_id("")
                        .build().unwrap();
                    let err = inp.test_request_builder_base().expect_err("can't build request with uploadId unset");
                    let message = err.to_string();
                    let expected = "upload_id was missing: cannot be empty or unset";
                    assert!(message.contains(expected), "expected '{message}' to contain '{expected}'");
                """,
            )
        }

        project.compileAndTest()
    }

    @Test
    fun `unnamed enums in query params and labels use as_str`() {
        val testModel =
            """
            namespace smithy.example

            use aws.protocols#restJson1

            @restJson1
            service TestService {
                operations: [GetThing]
            }

            @http(method: "GET", uri: "/things/{label}", code: 200)
            operation GetThing {
                input: GetThingInput
            }

            @enum([
                { value: "a" },
                { value: "b" },
            ])
            string UnnamedEnum

            structure GetThingInput {
                @required
                @httpLabel
                label: UnnamedEnum,

                @httpQuery("q")
                query: UnnamedEnum,
            }
            """.asSmithyModel()

        clientIntegrationTest(testModel) { codegenContext, rustCrate ->
            val moduleName = codegenContext.moduleUseName()
            rustCrate.integrationTest("unnamed_enum_query_and_label") {
                rust(
                    """
                    ##[test]
                    fn unnamed_enum_in_query_and_label() {
                        let conf = $moduleName::Config::builder()
                            .endpoint_url("http://localhost")
                            .behavior_version_latest()
                            .build();
                        let client = $moduleName::Client::from_conf(conf);
                        let _ = client.get_thing()
                            .label($moduleName::types::UnnamedEnum::from("a"))
                            .query($moduleName::types::UnnamedEnum::from("b"));
                    }
                    """,
                )
            }
        }
    }

    /**
     * Runs once with the generated header serializer and once with the schema-based serializer,
     * selected with the `disableSchemaSerde` codegen setting.
     */
    @ParameterizedTest(name = "disableSchemaSerde={0}")
    @ValueSource(booleans = [true, false])
    fun `sensitive header values are redacted from request logs`(disableSchemaSerde: Boolean) {
        val testModel =
            """
            namespace smithy.rust.codegen.test.schemaheaders

            use aws.protocols#restJson1

            @restJson1
            service TestService {
                version: "2023-01-01",
                operations: [PutSecret]
            }

            @optionalAuth
            @http(method: "PUT", uri: "/secret", code: 200)
            operation PutSecret {
                input: PutSecretInput
            }

            @sensitive
            string SecretString

            list SecretStrings {
                member: SecretString
            }

            @sensitive
            list SecretKeys {
                member: String
            }

            structure PutSecretInput {
                @httpHeader("x-secret")
                secret: SecretString,

                @httpHeader("x-secret-list")
                secretList: SecretStrings,

                @httpHeader("x-secret-keys")
                secretKeys: SecretKeys,

                @httpHeader("x-plain")
                plain: String,

                secretBody: SecretString,
            }
            """.asSmithyModel()

        clientIntegrationTest(
            testModel,
            params =
                IntegrationTestParams(
                    additionalSettings =
                        ClientAdditionalSettings.builder()
                            .disableSchemaSerde(disableSchemaSerde)
                            .build()
                            .toObjectNode(),
                ),
        ) { codegenContext, rustCrate ->
            check(SchemaSerdeAllowlist.usesSchemaSerdeExclusively(codegenContext) == !disableSchemaSerde) {
                "disableSchemaSerde=$disableSchemaSerde must select the serializer this test is named for"
            }
            val moduleName = codegenContext.moduleUseName()
            val rc = codegenContext.runtimeConfig
            rustCrate.integrationTest("sensitive_request_headers") {
                Attribute.TokioTest.render(this)
                rustTemplate(
                    """
                    async fn sensitive_header_values_are_redacted_from_request_logs() {
                        let (_logs, logs_rx) = #{capture_test_logs}();
                        let (http_client, request) = #{capture_request}(None);
                        // With stalled stream protection off, only the body wrapper that every
                        // generated client installs for telemetry keeps body bytes out of the logs.
                        let conf = $moduleName::Config::builder()
                            .endpoint_url("http://localhost:1234")
                            .http_client(http_client)
                            .stalled_stream_protection($moduleName::config::StalledStreamProtectionConfig::disabled())
                            .behavior_version_latest()
                            .build();
                        let client = $moduleName::Client::from_conf(conf);
                        let _ = client.put_secret()
                            .secret("SECRET_HEADER_VALUE")
                            .secret_list("SECRET_LIST_VALUE")
                            .secret_keys("SECRET_KEYS_VALUE")
                            .plain("plain-value")
                            .secret_body("SECRET_BODY_VALUE")
                            .send()
                            .await;

                        let logs = logs_rx.contents();
                        assert!(logs.contains("transmitting request"));
                        assert!(logs.contains("\"x-plain\": ** redacted (length=11) **"), "{logs}");
                        for value in ["SECRET_HEADER_VALUE", "SECRET_LIST_VALUE", "SECRET_KEYS_VALUE", "SECRET_BODY_VALUE"] {
                            assert!(!logs.contains(value), "a sensitive value was logged");
                        }

                        let request = request.expect_request().try_into_http1x().unwrap();
                        for name in ["x-secret", "x-secret-list", "x-secret-keys"] {
                            assert!(request.headers()[name].is_sensitive(), "{name} should be marked sensitive");
                        }
                        assert!(!request.headers()["x-plain"].is_sensitive());
                        // The body does carry the value, so its absence from the logs is redaction.
                        let body = #{ByteStream}::new(request.into_body()).collect().await.unwrap().into_bytes();
                        assert!(body.windows(17).any(|w| w == b"SECRET_BODY_VALUE"));
                    }
                    """,
                    "capture_test_logs" to
                        CargoDependency.smithyRuntimeTestUtil(rc).toType()
                            .resolve("test_util::capture_test_logs::capture_test_logs"),
                    "capture_request" to RuntimeType.captureRequest(rc),
                    "ByteStream" to RuntimeType.byteStream(rc),
                )
            }
        }
    }

    /**
     * The schema-based serializer marks every header of an input structure that is itself
     * `@sensitive` (`is_sensitive` in aws-smithy-schema's `binding.rs`). Runs with both serializers.
     */
    @ParameterizedTest(name = "disableSchemaSerde={0}")
    @ValueSource(booleans = [true, false])
    fun `headers of a sensitive input are marked sensitive`(disableSchemaSerde: Boolean) {
        val testModel =
            """
            namespace smithy.rust.codegen.test.sensitiveinput

            use aws.protocols#restJson1

            @restJson1
            service TestService {
                version: "2023-01-01",
                operations: [PutSensitiveInput]
            }

            @optionalAuth
            @http(method: "PUT", uri: "/sensitive-input", code: 200)
            operation PutSensitiveInput {
                input: PutSensitiveInputInput
            }

            @sensitive
            structure PutSensitiveInputInput {
                @httpHeader("x-whole-input")
                value: String,
            }
            """.asSmithyModel()

        clientIntegrationTest(
            testModel,
            params =
                IntegrationTestParams(
                    additionalSettings =
                        ClientAdditionalSettings.builder()
                            .disableSchemaSerde(disableSchemaSerde)
                            .build()
                            .toObjectNode(),
                ),
        ) { codegenContext, rustCrate ->
            check(SchemaSerdeAllowlist.usesSchemaSerdeExclusively(codegenContext) == !disableSchemaSerde) {
                "disableSchemaSerde=$disableSchemaSerde must select the serializer this test is named for"
            }
            val moduleName = codegenContext.moduleUseName()
            val rc = codegenContext.runtimeConfig
            rustCrate.integrationTest("sensitive_input_headers") {
                Attribute.TokioTest.render(this)
                rustTemplate(
                    """
                    async fn headers_of_a_sensitive_input_are_marked_sensitive() {
                        let (_logs, logs_rx) = #{capture_test_logs}();
                        let (http_client, request) = #{capture_request}(None);
                        let conf = $moduleName::Config::builder()
                            .endpoint_url("http://localhost:1234")
                            .http_client(http_client)
                            .behavior_version_latest()
                            .build();
                        let client = $moduleName::Client::from_conf(conf);
                        let _ = client.put_sensitive_input()
                            .value("SECRET_WHOLE_INPUT_VALUE")
                            .send()
                            .await;

                        let request = request.expect_request().try_into_http1x().unwrap();
                        assert_eq!(request.headers()["x-whole-input"], "SECRET_WHOLE_INPUT_VALUE");
                        let logs = logs_rx.contents();
                        assert!(logs.contains("transmitting request"));
                        assert!(!logs.contains("SECRET_WHOLE_INPUT_VALUE"), "a header of a @sensitive input was logged");
                        assert!(request.headers()["x-whole-input"].is_sensitive(), "x-whole-input should be marked sensitive");

                        // A value that is not a valid header value fails the request, and the error leaves the value out.
                        let err = client.put_sensitive_input()
                            .value("SECRET_INVALID_VALUE\n")
                            .send()
                            .await
                            .expect_err("a newline is not a valid header value");
                        assert!(!format!("{err:?}").contains("SECRET_INVALID_VALUE"), "the error repeats a header value of a @sensitive input");
                    }
                    """,
                    "capture_test_logs" to
                        CargoDependency.smithyRuntimeTestUtil(rc).toType()
                            .resolve("test_util::capture_test_logs::capture_test_logs"),
                    "capture_request" to RuntimeType.captureRequest(rc),
                )
            }
        }
    }

    /**
     * The schema-based serializer marks the `@httpPrefixHeaders` values of a map whose values are
     * `@sensitive`. Runs with both serializers.
     */
    @ParameterizedTest(name = "disableSchemaSerde={0}")
    @ValueSource(booleans = [true, false])
    fun `prefix header values of a sensitive map are marked sensitive`(disableSchemaSerde: Boolean) {
        val testModel =
            """
            namespace smithy.rust.codegen.test.sensitiveprefix

            use aws.protocols#restJson1

            @restJson1
            service TestService {
                version: "2023-01-01",
                operations: [PutPrefix]
            }

            @optionalAuth
            @http(method: "PUT", uri: "/prefix", code: 200)
            operation PutPrefix {
                input: PutPrefixInput
            }

            @sensitive
            string SecretString

            map SecretValues {
                key: String
                value: SecretString
            }

            structure PutPrefixInput {
                @httpPrefixHeaders("x-meta-")
                metadata: SecretValues,

                @httpHeader("x-plain")
                plain: String,
            }
            """.asSmithyModel()

        clientIntegrationTest(
            testModel,
            params =
                IntegrationTestParams(
                    additionalSettings =
                        ClientAdditionalSettings.builder()
                            .disableSchemaSerde(disableSchemaSerde)
                            .build()
                            .toObjectNode(),
                ),
        ) { codegenContext, rustCrate ->
            check(SchemaSerdeAllowlist.usesSchemaSerdeExclusively(codegenContext) == !disableSchemaSerde) {
                "disableSchemaSerde=$disableSchemaSerde must select the serializer this test is named for"
            }
            val moduleName = codegenContext.moduleUseName()
            val rc = codegenContext.runtimeConfig
            rustCrate.integrationTest("sensitive_prefix_headers") {
                Attribute.TokioTest.render(this)
                rustTemplate(
                    """
                    async fn prefix_header_values_of_a_sensitive_map_are_marked_sensitive() {
                        let (_logs, logs_rx) = #{capture_test_logs}();
                        let (http_client, request) = #{capture_request}(None);
                        let conf = $moduleName::Config::builder()
                            .endpoint_url("http://localhost:1234")
                            .http_client(http_client)
                            .behavior_version_latest()
                            .build();
                        let client = $moduleName::Client::from_conf(conf);
                        let _ = client.put_prefix()
                            .metadata("owner", "SECRET_PREFIX_VALUE")
                            .plain("plain-value")
                            .send()
                            .await;

                        let request = request.expect_request().try_into_http1x().unwrap();
                        assert_eq!(request.headers()["x-meta-owner"], "SECRET_PREFIX_VALUE");
                        let logs = logs_rx.contents();
                        assert!(logs.contains("\"x-plain\": ** redacted (length=11) **"), "{logs}");
                        assert!(!logs.contains("SECRET_PREFIX_VALUE"), "a sensitive prefix header value was logged");
                        assert!(request.headers()["x-meta-owner"].is_sensitive(), "x-meta-owner should be marked sensitive");
                        assert!(!request.headers()["x-plain"].is_sensitive());

                        // A value that is not a valid header value fails the request, and the error leaves the value out.
                        let err = client.put_prefix()
                            .metadata("owner", "SECRET_INVALID_VALUE\n")
                            .send()
                            .await
                            .expect_err("a newline is not a valid header value");
                        assert!(!format!("{err:?}").contains("SECRET_INVALID_VALUE"), "the error repeats a sensitive prefix header value");
                    }
                    """,
                    "capture_test_logs" to
                        CargoDependency.smithyRuntimeTestUtil(rc).toType()
                            .resolve("test_util::capture_test_logs::capture_test_logs"),
                    "capture_request" to RuntimeType.captureRequest(rc),
                )
            }
        }
    }
}
