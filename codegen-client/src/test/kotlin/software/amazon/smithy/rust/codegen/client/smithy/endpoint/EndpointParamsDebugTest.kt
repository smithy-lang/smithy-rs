/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy.endpoint

import org.junit.jupiter.api.Test
import software.amazon.smithy.rust.codegen.client.testutil.clientIntegrationTest
import software.amazon.smithy.rust.codegen.core.rustlang.rust
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import software.amazon.smithy.rust.codegen.core.testutil.integrationTest

class EndpointParamsDebugTest {
    private val model =
        """
        namespace test

        use smithy.rules#endpointRuleSet
        use aws.protocols#awsJson1_1

        @awsJson1_1
        @endpointRuleSet({
            "version": "1.0",
            "parameters": {
                "Endpoint": { "required": false, "type": "string", "builtIn": "SDK::Endpoint", "documentation": "endpoint" },
                "Bucket": { "required": false, "type": "string", "documentation": "bucket" }
            },
            "rules": [
                {
                    "conditions": [{ "fn": "isSet", "argv": [{ "ref": "Endpoint" }] }],
                    "type": "endpoint",
                    "endpoint": { "url": { "ref": "Endpoint" } }
                },
                { "conditions": [], "type": "error", "error": "no endpoint" }
            ]
        })
        service TestService {
            version: "1",
            operations: [Ping]
        }

        operation Ping {}
        """.asSmithyModel(disableValidation = true)

    @Test
    fun `debug output of params redacts the user info of the endpoint`() {
        clientIntegrationTest(model) { clientCodegenContext, rustCrate ->
            val moduleName = clientCodegenContext.moduleUseName()
            rustCrate.integrationTest("endpoint_params_debug") {
                rust(
                    """
                    ##[test]
                    fn debug_redacts_user_info() {
                        let params = $moduleName::config::endpoint::Params::builder()
                            .endpoint("https://user:notarealpassword@localhost:8443/path")
                            .bucket("bucket")
                            .build()
                            .unwrap();
                        let debug = format!("{params:?}");
                        assert!(!debug.contains("notarealpassword"), "{debug}");
                        assert!(
                            debug.contains("endpoint: Some(\"https://** redacted (length=21) **@localhost:8443/path\")"),
                            "{debug}"
                        );
                        assert!(debug.contains("bucket: Some(\"bucket\")"), "{debug}");
                        assert_eq!(params.endpoint(), Some("https://user:notarealpassword@localhost:8443/path"));
                    }
                    """,
                )
            }
        }
    }
}
