/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.serde

import io.kotest.assertions.throwables.shouldNotThrowAny
import io.kotest.assertions.withClue
import io.kotest.matchers.collections.shouldBeEmpty
import io.kotest.matchers.optional.shouldBePresent
import org.junit.jupiter.api.Test
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel

/**
 * Checks `asSmithyModel` against the models Smithy actually ships, with `smithy-aws-protocol-tests` on the classpath.
 * `AsSmithyModelTest` in codegen-core checks the skip rules against model URLs; this checks that those rules are
 * enough for the real jars.
 */
class AsSmithyModelClasspathTest {
    @Test
    fun `aws protocol tests load without the smithy-protocol-tests corpus`() {
        val model =
            withClue(
                "A classpath model that asSmithyModel loads depends on one it skips by default, such as the " +
                    "smithy-protocol-tests corpus. Skip it too in isModelDeniedByDefault.",
            ) {
                shouldNotThrowAny { "namespace test\nstructure Foo {}".asSmithyModel() }
            }

        withClue(
            "asSmithyModel no longer loads smithy-aws-protocol-tests outside META-INF/smithy/v2/. Other protocol " +
                "test models use its aws.protocoltests.shared shapes.",
        ) {
            model.getShape(ShapeId.from("aws.protocoltests.shared#StringList")).shouldBePresent()
        }

        withClue("asSmithyModel loaded shapes from the smithy-protocol-tests corpus, which it should skip.") {
            model.shapeIds.filter { it.namespace.startsWith("smithy.protocoltests.") }.shouldBeEmpty()
        }
    }
}
