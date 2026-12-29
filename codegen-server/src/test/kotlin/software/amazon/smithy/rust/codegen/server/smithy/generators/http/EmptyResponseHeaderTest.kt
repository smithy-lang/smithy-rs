/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */
package software.amazon.smithy.rust.codegen.server.smithy.generators.http

import org.junit.jupiter.params.ParameterizedTest
import org.junit.jupiter.params.provider.ValueSource
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.testutil.IntegrationTestParams
import software.amazon.smithy.rust.codegen.core.testutil.ServerAdditionalSettings
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import software.amazon.smithy.rust.codegen.core.testutil.testModule
import software.amazon.smithy.rust.codegen.core.testutil.tokioTest
import software.amazon.smithy.rust.codegen.server.smithy.ServerCargoDependency
import software.amazon.smithy.rust.codegen.server.smithy.testutil.HttpTestType
import software.amazon.smithy.rust.codegen.server.smithy.testutil.serverIntegrationTest

/**
 * A set response member bound by `@httpHeader` whose value is empty (`""` or an empty list) must be sent as an empty
 * header, so that clients read it back as empty rather than as unset, as in the `RestJsonNullAndEmptyHeaders` and
 * restXml `NullAndEmptyHeaders` server protocol tests.
 */
class EmptyResponseHeaderTest {
    private val model =
        """
        ${'$'}version: "2"
        namespace test

        use aws.protocols#restJson1

        @restJson1
        service TestService {
            version: "2023-01-01",
            operations: [EmptyHeaders],
        }

        @http(uri: "/empty", method: "GET")
        @readonly
        operation EmptyHeaders {
            input := {}
            output := {
                @httpHeader("X-A")
                a: String

                @httpHeader("X-B")
                b: String

                @httpHeader("X-C")
                c: Strings

                @httpHeader("X-D")
                d: Strings

                @httpHeader("X-E")
                @required
                e: String

                @httpHeader("X-F")
                @required
                f: Strings
            }
        }

        list Strings { member: String }
        """.asSmithyModel()

    @ParameterizedTest
    @ValueSource(booleans = [false, true])
    fun `empty response headers are sent`(schemaSerde: Boolean) {
        serverIntegrationTest(
            model,
            IntegrationTestParams(
                additionalSettings =
                    ServerAdditionalSettings.builder().withHttp1x().schemaSerde(schemaSerde).toObjectNode(),
            ),
            testCoverage = HttpTestType.Default,
        ) { context, crate ->
            crate.testModule {
                tokioTest("empty_response_headers_are_sent") {
                    rustTemplate(
                        """
                        let app = crate::TestService::builder(crate::TestServiceConfig::builder().build())
                            .empty_headers(|_: crate::input::EmptyHeadersInput| async {
                                crate::output::EmptyHeadersOutput {
                                    a: #{None},
                                    b: #{Some}("".into()),
                                    c: #{Some}(vec![]),
                                    d: #{Some}(vec!["".into(), "one".into()]),
                                    e: "".into(),
                                    f: vec![],
                                }
                            })
                            .build()
                            .unwrap();
                        let request = #{Http}::Request::get("/empty")
                            .body(#{Server}::body::to_boxed_sync(""))
                            .unwrap();
                        let response = #{Tower}::ServiceExt::oneshot(app, request).await.unwrap();
                        assert_eq!(response.status().as_u16(), 200);
                        let headers = response.headers();
                        let values = |name: &str| {
                            headers.get_all(name).iter().map(|v| v.to_str().unwrap().to_owned()).collect::<#{Vec}<_>>()
                        };
                        assert_eq!(values("x-a"), #{Vec}::<#{String}>::new(), "unset member must not be sent");
                        assert_eq!(values("x-b"), vec![""], "empty string must be sent as an empty header");
                        assert_eq!(values("x-c"), vec![""], "empty list must be sent as an empty header");
                        assert_eq!(values("x-d"), vec!["\"\"", "one"], "empty list elements must be quoted");
                        let d: #{Vec}<#{String}> =
                            #{read_many_from_str}(headers.get_all("x-d").iter().map(|v| v.to_str().unwrap())).unwrap();
                        assert_eq!(d, vec!["", "one"], "empty list elements must round-trip");
                        assert_eq!(values("x-e"), vec![""], "required empty string must be sent");
                        assert_eq!(values("x-f"), vec![""], "required empty list must be sent");
                        """,
                        *RuntimeType.preludeScope,
                        "Http" to RuntimeType.http(context.runtimeConfig),
                        "Tower" to ServerCargoDependency.tower(context).toType(),
                        "Server" to ServerCargoDependency.smithyHttpServer(context.runtimeConfig).toType(),
                        "read_many_from_str" to
                            RuntimeType.smithyHttp(context.runtimeConfig).resolve("header::read_many_from_str"),
                    )
                }
            }
        }
    }
}
