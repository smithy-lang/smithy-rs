/*
 * Copyright Amazon.com, Inc. or affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.server.smithy.protocols.restjson

import org.junit.jupiter.api.Test
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType.Companion.preludeScope
import software.amazon.smithy.rust.codegen.core.testutil.IntegrationTestParams
import software.amazon.smithy.rust.codegen.core.testutil.ServerAdditionalSettings
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import software.amazon.smithy.rust.codegen.core.testutil.testModule
import software.amazon.smithy.rust.codegen.core.testutil.tokioTest
import software.amazon.smithy.rust.codegen.server.smithy.ServerCargoDependency
import software.amazon.smithy.rust.codegen.server.smithy.testutil.HttpTestType
import software.amazon.smithy.rust.codegen.server.smithy.testutil.HttpTestVersion
import software.amazon.smithy.rust.codegen.server.smithy.testutil.ServerHttpTestHelpers
import software.amazon.smithy.rust.codegen.server.smithy.testutil.serverIntegrationTest

/**
 * Regression test for https://github.com/smithy-lang/smithy-rs/issues/3750.
 *
 * A `String` member bound with `@httpPayload` whose request body is not valid UTF-8 must be
 * rejected before the handler runs (and must not be reported as
 * `PercentEncodedUriNotValidUtf8`, which is reserved for percent-decoded URIs). A valid UTF-8
 * body still reaches the handler unchanged. Both the legacy and schema-serde generators are
 * exercised.
 */
internal class StringPayloadUtf8Test {
    @Test
    fun `invalid UTF-8 string payload is rejected before the handler`() = checkStringPayload(schemaSerde = false)

    @Test
    fun `invalid UTF-8 string payload is rejected before the handler in schema mode`() =
        checkStringPayload(schemaSerde = true)

    private fun checkStringPayload(schemaSerde: Boolean) {
        val model =
            """
            ${'$'}version: "2"
            namespace test.stringpayload
            use aws.protocols#restJson1
            @restJson1
            service Echoes { version: "1", operations: [Echo] }
            @http(method: "POST", uri: "/echo")
            operation Echo {
                input: EchoInput
                output: EchoOutput
            }
            structure EchoInput {
                @httpPayload message: String
            }
            structure EchoOutput {
                @httpPayload message: String
            }
            """.asSmithyModel()
        serverIntegrationTest(
            model,
            IntegrationTestParams(
                additionalSettings =
                    ServerAdditionalSettings.builder().schemaSerde(schemaSerde).toObjectNode(),
                cargoCommand = "cargo test --quiet --lib -- --nocapture",
            ),
            testCoverage = HttpTestType.Only(HttpTestVersion.HTTP_1_X),
        ) { context, crate ->
            crate.testModule {
                tokioTest("string_payload_utf8") {
                    rustTemplate(
                        """
                        let handler_called = ::std::sync::Arc::new(::std::sync::atomic::AtomicBool::new(false));
                        let config = crate::service::EchoesConfig::builder().build();
                        let handler_called_clone = handler_called.clone();
                        let app = crate::service::Echoes::builder(config)
                            .echo(move |input: crate::input::EchoInput| {
                                handler_called_clone.store(true, ::std::sync::atomic::Ordering::SeqCst);
                                let message = input.message.clone();
                                async move { crate::output::EchoOutput::builder().message(message).build() }
                            })
                            .build_unchecked();
                        // Invalid UTF-8 in a `@httpPayload` String body (0xFF is never valid UTF-8):
                        // the request must be rejected before the handler runs.
                        for body in [&[0xFFu8][..], b"hello \xFF".as_slice()] {
                            handler_called.store(false, ::std::sync::atomic::Ordering::SeqCst);
                            let request = #{Http}::Request::builder().method("POST").uri("/echo")
                                .header("content-type", "text/plain")
                                .body(#{Server}::body::to_boxed_sync(body.to_vec())).unwrap();
                            let response = #{Tower}::ServiceExt::oneshot(app.clone(), request).await.unwrap();
                            assert!(
                                !handler_called.load(::std::sync::atomic::Ordering::SeqCst),
                                "handler must not run for invalid UTF-8 payload {body:?}"
                            );
                            assert!(
                                response.status().is_client_error() || response.status().is_server_error(),
                                "invalid UTF-8 payload must be rejected, got {}",
                                response.status()
                            );
                        }
                        // Valid UTF-8 still reaches the handler and round-trips.
                        handler_called.store(false, ::std::sync::atomic::Ordering::SeqCst);
                        let request = #{Http}::Request::builder().method("POST").uri("/echo")
                            .header("content-type", "text/plain")
                            .body(#{Server}::body::to_boxed_sync("héllo")).unwrap();
                        let response = #{Tower}::ServiceExt::oneshot(app, request).await.unwrap();
                        assert!(handler_called.load(::std::sync::atomic::Ordering::SeqCst));
                        assert_eq!(response.status().as_u16(), 200);
                        #{BodyToBytes:W}
                        assert_eq!(bytes.as_ref(), "héllo".as_bytes());
                        """,
                        *preludeScope,
                        "Http" to RuntimeType.http(context.runtimeConfig),
                        "Tower" to ServerCargoDependency.tower(context).toType(),
                        "Server" to ServerCargoDependency.smithyHttpServer(context.runtimeConfig).toType(),
                        "BodyToBytes" to ServerHttpTestHelpers.httpBodyToBytes(context.runtimeConfig, "bytes", "response"),
                    )
                }
            }
        }
    }
}
