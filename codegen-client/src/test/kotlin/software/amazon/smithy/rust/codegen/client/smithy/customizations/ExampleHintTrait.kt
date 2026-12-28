/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rust.codegen.client.smithy.customizations

import software.amazon.smithy.model.FromSourceLocation
import software.amazon.smithy.model.SourceLocation
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.model.traits.StringTrait

/**
 * `test.protocols#exampleHint`: a string trait that stands in for a trait shipped by a protocol package
 * outside smithy-rs, with the Java representation such a package would provide.
 *
 * The [Provider] is registered in `src/test/resources/META-INF/services/software.amazon.smithy.model.traits.TraitService`,
 * so a model applying `@exampleHint("...")` loads it as a [StringTrait] rather than as a `DynamicTrait`.
 * [software.amazon.smithy.rust.codegen.core.smithy.generators.SchemaGenerator] renders a [StringTrait] into a
 * schema's `TraitMap` as `aws_smithy_schema::StringTrait`, which is what [SchemaSerdeDecoratorOptInTest] asserts.
 * A trait without a Java representation is rendered as a `DocumentTrait` instead.
 */
class ExampleHintTrait(
    value: String,
    sourceLocation: FromSourceLocation = SourceLocation.NONE,
) : StringTrait(ID, value, sourceLocation) {
    class Provider : StringTrait.Provider<ExampleHintTrait>(ID, { value, sourceLocation -> ExampleHintTrait(value, sourceLocation) })

    companion object {
        val ID: ShapeId = ShapeId.from("test.protocols#exampleHint")
    }
}
