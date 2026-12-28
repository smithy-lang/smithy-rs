/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy.generators

import org.junit.jupiter.api.Test
import software.amazon.smithy.rust.codegen.client.testutil.clientIntegrationTest
import software.amazon.smithy.rust.codegen.core.rustlang.CargoDependency
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import software.amazon.smithy.rust.codegen.core.testutil.testModule
import software.amazon.smithy.rust.codegen.core.testutil.tokioTest

/**
 * The `@default` value of a blob is a base64-encoded string
 * (https://smithy.io/2.0/spec/type-refinement-traits.html#default-value-constraints), so a client fills a blob
 * member missing from a response with the decoded bytes, not with the bytes of the encoded string.
 */
class BlobDefaultValueTest {
    private val model =
        """
        namespace com.example

        use aws.protocols#restJson1

        @restJson1
        service BlobDefaultService {
            version: "2023-01-01",
            operations: [GetBlobs],
        }

        @http(uri: "/blobs", method: "GET")
        operation GetBlobs {
            output := {
                // base64("abc")
                blob: Blob = "YWJj"
                nested: Nested
            }
        }

        structure Nested {
            // base64 of the bytes 0x00 0xff 0x22 0x5c 0x23 0x41.
            blob: Blob = "AP8iXCNB"
        }
        """.asSmithyModel(smithyVersion = "2.0")

    @Test
    fun `blob members missing from a response are filled with the base64-decoded default`() {
        clientIntegrationTest(model) { codegenContext, rustCrate ->
            rustCrate.testModule {
                tokioTest("blob_default_values_are_base64_decoded") {
                    rustTemplate(
                        """
                        // Builders fill the default when the member is not set.
                        let output = crate::operation::get_blobs::GetBlobsOutput::builder().build();
                        assert_eq!(output.blob().as_ref(), b"abc");
                        let nested = crate::types::Nested::builder().build();
                        assert_eq!(nested.blob().as_ref(), &[0x00, 0xff, 0x22, 0x5c, 0x23, 0x41]);

                        // A response that omits the members is deserialized with the defaults.
                        let http_client = #{infallible_client_fn}(|_req| {
                            #{http_1x}::Response::builder()
                                .status(200)
                                .body(#{SdkBody}::from(r##"{"nested": {}}"##))
                                .unwrap()
                        });
                        let config = crate::Config::builder()
                            .http_client(http_client)
                            .endpoint_url("http://localhost:1234")
                            .build();
                        let client = crate::Client::from_conf(config);
                        let output = client.get_blobs().send().await.expect("success");
                        assert_eq!(output.blob().as_ref(), b"abc");
                        assert_eq!(
                            output.nested().expect("nested is set").blob().as_ref(),
                            &[0x00, 0xff, 0x22, 0x5c, 0x23, 0x41],
                        );
                        """,
                        *RuntimeType.preludeScope,
                        "SdkBody" to RuntimeType.sdkBody(codegenContext.runtimeConfig),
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
