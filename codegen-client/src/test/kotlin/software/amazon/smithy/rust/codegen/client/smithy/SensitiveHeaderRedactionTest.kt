/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy

import org.junit.jupiter.api.Test
import software.amazon.smithy.rust.codegen.client.testutil.clientIntegrationTest
import software.amazon.smithy.rust.codegen.core.rustlang.CargoDependency
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import software.amazon.smithy.rust.codegen.core.testutil.testModule
import software.amazon.smithy.rust.codegen.core.testutil.tokioTest

/**
 * Request headers bound to `@sensitive` members are sent as modeled but redacted in the request the
 * orchestrator logs at TRACE level.
 */
class SensitiveHeaderRedactionTest {
    private val model =
        """
        namespace test

        use aws.protocols#restJson1

        @restJson1
        service SensitiveService {
            version: "1",
            operations: [PutThing],
        }

        @optionalAuth
        @http(uri: "/thing", method: "PUT")
        operation PutThing {
            input: PutThingInput,
        }

        @sensitive
        string Secret

        list SecretList { member: Secret }

        map SecretValueMap { key: String, value: Secret }

        structure PutThingInput {
            @httpHeader("X-Token")
            token: Secret,

            @httpHeader("X-Codes")
            codes: SecretList,

            @httpPrefixHeaders("X-Meta-")
            meta: SecretValueMap,

            @httpHeader("X-Color")
            color: String,
        }
        """.asSmithyModel()

    @Test
    fun `sensitive request headers are redacted in trace logs`() {
        clientIntegrationTest(model) { codegenContext, rustCrate ->
            val rc = codegenContext.runtimeConfig
            rustCrate.testModule {
                tokioTest("sensitive_request_headers_are_redacted_in_trace_logs") {
                    rustTemplate(
                        """
                        let (_logs, logs_rx) = #{capture_test_logs}();
                        let (http_client, rx) = #{capture_request}(None);
                        let config = crate::Config::builder()
                            .endpoint_url("http://localhost:1234")
                            .http_client(http_client)
                            .build();
                        let client = crate::Client::from_conf(config);
                        let _ = client
                            .put_thing()
                            .token("SECRET_TOKEN")
                            .codes("SECRET_CODE")
                            .meta_value("Owner", "SECRET_OWNER")
                            .color("blue")
                            .send()
                            .await;

                        let request = rx.expect_request();
                        assert_eq!(request.headers().get("X-Token"), Some("SECRET_TOKEN"));
                        assert_eq!(request.headers().get("X-Codes"), Some("SECRET_CODE"));
                        assert_eq!(request.headers().get("X-Meta-Owner"), Some("SECRET_OWNER"));

                        let logs = logs_rx.contents();
                        assert!(logs.contains("transmitting request"), "{logs}");
                        assert!(!logs.contains("SECRET"), "{logs}");
                        for name in ["x-token", "x-codes", "x-meta-owner"] {
                            assert!(logs.contains(&format!("\"{name}\": ** redacted")), "{name}: {logs}");
                        }
                        // Not `@sensitive`, but not a header whose value is logged either
                        assert!(logs.contains("\"x-color\": ** redacted (length=4) **"), "{logs}");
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
}
