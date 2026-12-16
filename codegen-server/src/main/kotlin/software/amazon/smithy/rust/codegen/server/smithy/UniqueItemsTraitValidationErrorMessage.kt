/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.server.smithy

import software.amazon.smithy.model.shapes.Shape
import software.amazon.smithy.model.traits.UniqueItemsTrait

fun UniqueItemsTrait.validationErrorMessage() =
    // The message the Smithy protocol tests expect.
    "Value at '{}' failed to satisfy constraint: Member must have unique values"

fun UniqueItemsTrait.shapeConstraintViolationDisplayMessage(shape: Shape) =
    """
    Value with repeated values at indices {:?} provided for '${shape.id}' 
    failed to satisfy constraint: Member must have unique values
    """.trimIndent().replace("\n", "")
