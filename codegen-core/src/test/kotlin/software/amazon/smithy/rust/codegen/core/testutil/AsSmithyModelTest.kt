/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.core.testutil

import io.kotest.matchers.shouldBe
import org.junit.jupiter.params.ParameterizedTest
import org.junit.jupiter.params.provider.CsvSource

class AsSmithyModelTest {
    @ParameterizedTest
    @CsvSource(
        // Gradle cache layout
        "jar:file:/home/u/.gradle/caches/modules-2/files-2.1/software.amazon.smithy/smithy-protocol-tests/1.75.1/ab12/smithy-protocol-tests-1.75.1.jar!/META-INF/smithy/v2/core.smithy, true",
        "jar:file:/home/u/.gradle/caches/modules-2/files-2.1/software.amazon.smithy/smithy-rules-engine-tests/1.75.1/ab12/smithy-rules-engine-tests-1.75.1.jar!/META-INF/smithy/manifest-tests.smithy, true",
        "jar:file:/home/u/.gradle/caches/modules-2/files-2.1/software.amazon.smithy/smithy-aws-protocol-tests/1.75.1/ab12/smithy-aws-protocol-tests-1.75.1.jar!/META-INF/smithy/v2/awsjson10/core-test.smithy, true",
        "jar:file:/home/u/.gradle/caches/modules-2/files-2.1/software.amazon.smithy/smithy-aws-protocol-tests/1.75.1/ab12/smithy-aws-protocol-tests-1.75.1.jar!/META-INF/smithy/shared-types.smithy, false",
        "jar:file:/home/u/.gradle/caches/modules-2/files-2.1/software.amazon.smithy/smithy-aws-protocol-tests/1.75.1/ab12/smithy-aws-protocol-tests-1.75.1.jar!/META-INF/smithy/awsJson1_0/main.smithy, false",
        "jar:file:/home/u/.gradle/caches/modules-2/files-2.1/software.amazon.smithy/smithy-aws-traits/1.75.1/ab12/smithy-aws-traits-1.75.1.jar!/META-INF/smithy/aws.api.smithy, false",
        // Brazil package cache layout
        "jar:file:/opt/brazil-pkg-cache/packages/Maven-software-amazon-smithy_smithy-aws-protocol-tests/Maven-software-amazon-smithy_smithy-aws-protocol-tests-1.x.129638.0/AL2023_aarch64/DEV.STD.PTHREAD/build/lib/smithy-aws-protocol-tests-1.75.1.jar!/META-INF/smithy/v2/awsjson11/main.smithy, true",
        "jar:file:/opt/brazil-pkg-cache/packages/Maven-software-amazon-smithy_smithy-aws-protocol-tests/Maven-software-amazon-smithy_smithy-aws-protocol-tests-1.x.129638.0/AL2023_aarch64/DEV.STD.PTHREAD/build/lib/smithy-aws-protocol-tests-1.75.1.jar!/META-INF/smithy/shared-types.smithy, false",
    )
    fun `skips test corpora and models that depend on them`(
        modelUrl: String,
        denied: Boolean,
    ) {
        isModelDeniedByDefault(modelUrl) shouldBe denied
    }
}
