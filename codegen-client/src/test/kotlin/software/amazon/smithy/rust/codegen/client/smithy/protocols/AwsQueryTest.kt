/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy.protocols

import org.junit.jupiter.api.Test
import software.amazon.smithy.rust.codegen.client.smithy.customizations.SchemaSerdeAllowlist
import software.amazon.smithy.rust.codegen.client.testutil.clientIntegrationTest
import software.amazon.smithy.rust.codegen.core.rustlang.CargoDependency
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import software.amazon.smithy.rust.codegen.core.testutil.testModule
import software.amazon.smithy.rust.codegen.core.testutil.tokioTest

class AwsQueryTest {
    private val model =
        """
        namespace test
        use aws.protocols#awsQuery

        @awsQuery
        @xmlNamespace(uri: "https://example.com/")
        service TestService {
            version: "2019-12-16",
            operations: [SomeOperation]
        }

        operation SomeOperation {
            input: SomeOperationInputOutput,
            output: SomeOperationInputOutput,
        }

        structure SomeOperationInputOutput {
            payload: String,
            a: String,
            b: Integer
        }
        """.asSmithyModel()

    private val inputUnionWithEmptyStructure =
        """
        namespace test
        use aws.protocols#awsQuery

        @awsQuery
        @xmlNamespace(uri: "https://example.com/")
        service TestService {
            version: "2019-12-16",
            operations: [TestOp]
        }

        operation TestOp {
            input: TestInput
        }

        structure TestInput {
            testUnion: TestUnion
        }

        union TestUnion {
            // Empty struct - should generate _inner to avoid unused variable warning
            emptyStruct: EmptyStruct,

            // Normal struct - should generate inner (without underscore)
            normalStruct: NormalStruct
        }

        structure EmptyStruct {}

        structure NormalStruct {
            value: String
        }
        """.asSmithyModel()

    private val malformedErrorModel =
        """
        namespace aws.protocoltests.query
        use aws.protocols#awsQuery

        @awsQuery
        @xmlNamespace(uri: "https://example.com/")
        service MalformedErrorService {
            version: "2019-12-16",
            operations: [GetThing]
        }

        operation GetThing {
            input: GetThingInput,
            output: GetThingOutput,
            errors: [InternalFailure]
        }

        @input
        structure GetThingInput {}

        @output
        structure GetThingOutput {}

        @error("server")
        structure InternalFailure {
            message: String
        }
        """.asSmithyModel()

    @Test
    fun `generate an aws query service that compiles`() {
        clientIntegrationTest(model) { _, _ -> }
    }

    @Test
    fun `union with empty struct generates warning-free code`() {
        // This test will fail with unused variable warnings if the fix is not applied
        // clientIntegrationTest enforces -D warnings via codegenIntegrationTest
        clientIntegrationTest(inputUnionWithEmptyStructure) { _, _ -> }
    }

    @Test
    fun `a malformed error body remains a service error`() {
        clientIntegrationTest(malformedErrorModel) { codegenContext, rustCrate ->
            check(SchemaSerdeAllowlist.usesSchemaSerdeExclusively(codegenContext)) {
                "this test must exercise schema-based awsQuery error deserialization"
            }
            rustCrate.testModule {
                tokioTest("non_xml_error_body_is_an_unhandled_service_error") {
                    rustTemplate(
                        """
                        let http_client = #{infallible_client_fn}(|_req| {
                            #{http_1x}::Response::builder()
                                .status(503)
                                .body(#{SdkBody}::from("Service Unavailable"))
                                .unwrap()
                        });
                        let client = crate::Client::from_conf(
                            crate::Config::builder()
                                .http_client(http_client)
                                .endpoint_url("http://localhost:1234")
                                .build(),
                        );

                        let err = client.get_thing().send().await.expect_err("the response is a 503");
                        match err {
                            #{SdkError}::ServiceError(context) => match context.err() {
                                crate::operation::get_thing::GetThingError::Unhandled(_) => {}
                                other => panic!("expected an unhandled service error, got {other:?}"),
                            },
                            other => panic!("expected SdkError::ServiceError, got {other:?}"),
                        }
                        """,
                        "SdkBody" to RuntimeType.sdkBody(codegenContext.runtimeConfig),
                        "SdkError" to RuntimeType.sdkError(codegenContext.runtimeConfig),
                        "http_1x" to CargoDependency.Http1x.toType(),
                        "infallible_client_fn" to
                            CargoDependency.smithyHttpClientTestUtil(codegenContext.runtimeConfig)
                                .toType().resolve("test_util::infallible_client_fn"),
                    )
                }
            }
        }
    }
}
