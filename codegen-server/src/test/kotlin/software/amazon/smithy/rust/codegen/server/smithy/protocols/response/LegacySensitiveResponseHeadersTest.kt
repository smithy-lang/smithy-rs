/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.server.smithy.protocols.response

import org.junit.jupiter.api.Test
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.testutil.IntegrationTestParams
import software.amazon.smithy.rust.codegen.core.testutil.ServerAdditionalSettings
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import software.amazon.smithy.rust.codegen.core.testutil.testModule
import software.amazon.smithy.rust.codegen.core.testutil.unitTest
import software.amazon.smithy.rust.codegen.server.smithy.testutil.serverIntegrationTest

/**
 * Converts an output with header-bound members through the generated legacy IntoResponse
 * implementation. Values of members that target a `@sensitive` string, a `@sensitive` list, or a
 * list of `@sensitive` strings are marked sensitive on the response, and a plain header is not.
 */
internal class LegacySensitiveResponseHeadersTest {
    @Test
    fun `legacy response headers mark values of sensitive members`() {
        val model =
            """
            ${'$'}version: "2"
            namespace test.legacysensitiveheaders
            use aws.protocols#restJson1
            @restJson1
            service Secrets { version: "1", operations: [Read] }
            @http(uri: "/", method: "GET")
            operation Read { output: Headers }
            structure Headers {
                @httpHeader("x-scalar") scalar: Secret
                @httpHeader("x-list") list: SecretList
                @httpHeader("x-elements") elements: SecretsList
                @httpHeader("x-public") public: String
            }
            @sensitive string Secret
            @sensitive list SecretList { member: String }
            list SecretsList { member: Secret }
            """.asSmithyModel()
        serverIntegrationTest(
            model,
            IntegrationTestParams(
                additionalSettings = ServerAdditionalSettings.builder().schemaSerde(false).toObjectNode(),
                cargoCommand = "cargo test --quiet --lib",
            ),
        ) { context, crate ->
            check(!context.usesSchemaHttpSerde)
            crate.testModule {
                unitTest("legacy_response_headers_mark_sensitive_values") {
                    rustTemplate(
                        """
                        use crate::server::protocol::rest_json_1::RestJson1;
                        use crate::server::response::{IntoResponse, Response};

                        let output = crate::output::ReadOutput {
                            scalar: Some("scalar-value".to_owned()),
                            list: Some(vec!["list-value".to_owned()]),
                            elements: Some(vec!["element-value".to_owned()]),
                            public: Some("public-value".to_owned()),
                        };
                        let response: Response = IntoResponse::<RestJson1>::into_response(output);
                        for name in ["x-scalar", "x-list", "x-elements"] {
                            assert!(response.headers()[name].is_sensitive(), "{name} should be marked sensitive");
                        }
                        assert!(!response.headers()["x-public"].is_sensitive());
                        assert_eq!(response.headers()["x-public"], "public-value");
                        """,
                    )
                }
            }
        }
    }
}
