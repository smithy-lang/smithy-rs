/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy.generators

import org.junit.jupiter.api.Test
import software.amazon.smithy.rust.codegen.client.testutil.clientIntegrationTest
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.testutil.BasicTestModels
import software.amazon.smithy.rust.codegen.core.testutil.testModule
import software.amazon.smithy.rust.codegen.core.testutil.unitTest

class OperationRuntimePluginGeneratorTest {
    @Test
    fun `operation runtime plugin config and components are built once and shared`() {
        clientIntegrationTest(BasicTestModels.AwsJson10TestModel) { ctx, rustCrate ->
            val rc = ctx.runtimeConfig
            rustCrate.testModule {
                unitTest("operation_runtime_plugin_is_built_once") {
                    rustTemplate(
                        """
                        use #{RuntimePlugin};
                        use crate::operation::say_hello::SayHello;

                        let first = SayHello::new().config().expect("operation plugins always return a layer");
                        let second = SayHello::new().config().expect("operation plugins always return a layer");
                        assert!(::std::ptr::eq(&*first, &*second), "every request should reuse the same frozen layer");

                        let current = #{RuntimeComponentsBuilder}::new("test");
                        assert!(
                            matches!(SayHello::new().runtime_components(&current), ::std::borrow::Cow::Borrowed(_)),
                            "the operation's components should be borrowed from the shared copy"
                        );
                        """,
                        "RuntimePlugin" to RuntimeType.runtimePlugin(rc),
                        "RuntimeComponentsBuilder" to RuntimeType.runtimeComponentsBuilder(rc),
                    )
                }
            }
        }
    }
}
