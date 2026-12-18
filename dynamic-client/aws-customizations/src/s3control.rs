/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! The Amazon S3 Control customization.

use crate::sigv4::SigningOptionsInterceptor;
use aws_smithy_dynamic_client_api::customization::{
    ClaimedCustomization, ModelTransformerError, SharedModelTransformer, TransformModel,
};
use aws_smithy_dynamic_client_api::endpoint::EndpointParam;
use aws_smithy_lang::knowledge::ServiceClosureIndex;
use aws_smithy_lang::shape::{OperationShape, Shape, StructureShape};
use aws_smithy_lang::{Model, Node, ShapeId};
use aws_smithy_runtime_api::client::interceptors::SharedInterceptor;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
use aws_smithy_runtime_api::client::runtime_plugin::{RuntimePlugin, StaticRuntimePlugin};
use aws_smithy_types::config_bag::Layer;

const S3_CONTROL: ShapeId =
    ShapeId::from_static("com.amazonaws.s3control#AWSS3ControlServiceV20180820");
const S3_CONTROL_CUSTOMIZATION: ShapeId = ShapeId::from_static("aws.customizations#s3control");
const ENDPOINT: ShapeId = ShapeId::from_static("smithy.api#endpoint");
const DEFAULT: ShapeId = ShapeId::from_static("smithy.api#default");
const PUBLIC_ACCESS_BLOCK_CONFIGURATION: ShapeId =
    ShapeId::from_static("com.amazonaws.s3control#PublicAccessBlockConfiguration");

/// The `UseArnRegion` endpoint parameter of S3 Control.
pub const USE_ARN_REGION: EndpointParam<bool> = EndpointParam::from_static("UseArnRegion");

/// Returns the plugin for a dynamic client of Amazon S3 Control.
///
/// The plugin claims `aws.customizations#s3control`. Building an S3 Control client fails
/// without the plugin.
pub fn plugin() -> impl RuntimePlugin {
    let mut layer = Layer::new("S3ControlCustomization");
    layer.store_append(ClaimedCustomization::new(S3_CONTROL_CUSTOMIZATION));
    layer.store_append(SharedModelTransformer::new(S3ControlModelTransformer));
    StaticRuntimePlugin::new()
        .with_config(layer.freeze())
        .with_runtime_components(
            RuntimeComponentsBuilder::new("S3ControlCustomization").with_interceptor(
                SharedInterceptor::permanent(SigningOptionsInterceptor {
                    content_sha256_header: true,
                    double_uri_encode: true,
                    normalize_uri_path: true,
                }),
            ),
        )
}

// Removes the `@endpoint` trait with an `AccountId` host prefix from S3 Control operations. The
// endpoint rules already add the account prefix, so the operation trait would add it a second
// time. Also removes `@default` from the members of `PublicAccessBlockConfiguration`. Both changes
// apply only to the shapes in the closure of the S3 Control service.
#[derive(Debug)]
struct S3ControlModelTransformer;

impl TransformModel for S3ControlModelTransformer {
    fn name(&self) -> &'static str {
        "s3control"
    }

    fn apply(&self, model: Model, service: &ShapeId) -> Result<Model, ModelTransformerError> {
        if service != &S3_CONTROL {
            return Ok(model);
        }
        let Some(closure) = model.knowledge::<ServiceClosureIndex<'_>>().get(service) else {
            return Ok(model);
        };
        let mut assembler = Model::assembler();
        for (key, value) in model.metadata().iter() {
            assembler = assembler.put_metadata(key.to_owned(), value.clone());
        }
        for shape in model.non_prelude_shapes() {
            let shape = match shape.shape().clone() {
                Shape::Operation(operation)
                    if closure.contains(operation.id())
                        && has_account_id_host_prefix(&operation) =>
                {
                    operation
                        .to_builder()
                        .remove_trait(&ENDPOINT)
                        .build()
                        .expect("removing the endpoint trait keeps the operation valid")
                        .into()
                }
                Shape::Structure(structure)
                    if structure.id() == &PUBLIC_ACCESS_BLOCK_CONFIGURATION =>
                {
                    without_defaults(structure).into()
                }
                shape => shape,
            };
            assembler = assembler.add_shape(shape);
        }
        assembler
            .assemble()
            .into_result()
            .map_err(ModelTransformerError::new)
    }
}

// Returns `structure` without `@default` on its members, so a setting that a response leaves out
// stays absent instead of reading as `false`.
fn without_defaults(structure: StructureShape) -> StructureShape {
    let mut builder = structure.to_builder();
    for member in structure.members() {
        builder = builder.add_member(
            member
                .to_builder()
                .remove_trait(&DEFAULT)
                .build()
                .expect("removing a trait keeps a member valid"),
        );
    }
    builder
        .build()
        .expect("the structure was valid before the change")
}

// Returns whether `operation` has an `@endpoint` trait with an `AccountId` host-prefix label.
fn has_account_id_host_prefix(operation: &OperationShape) -> bool {
    operation
        .traits()
        .get(&ENDPOINT)
        .and_then(Node::as_object)
        .and_then(|endpoint| endpoint.get("hostPrefix"))
        .and_then(Node::as_str)
        .is_some_and(|template| {
            template
                .split('{')
                .skip(1)
                .any(|part| part.split('}').next() == Some("AccountId"))
        })
}

#[cfg(test)]
mod tests {
    use super::{S3ControlModelTransformer, ENDPOINT, S3_CONTROL};
    use aws_smithy_dynamic_client_api::customization::TransformModel;
    use aws_smithy_lang::{Model, ShapeId};

    #[test]
    fn only_the_s3_control_service_closure_is_transformed() {
        let model = Model::from_json_str(
            "multi-service.json",
            r#"{
                "smithy": "2.0",
                "shapes": {
                    "com.amazonaws.s3control#AWSS3ControlServiceV20180820": {
                        "type": "service",
                        "version": "2018-08-20",
                        "operations": [
                            {"target": "com.amazonaws.s3control#GetPublicAccessBlock"}
                        ]
                    },
                    "com.amazonaws.s3control#GetPublicAccessBlock": {
                        "type": "operation",
                        "traits": {
                            "smithy.api#endpoint": {"hostPrefix": "{AccountId}."}
                        }
                    },
                    "example#OtherService": {
                        "type": "service",
                        "version": "1",
                        "operations": [{"target": "example#OtherOperation"}]
                    },
                    "example#OtherOperation": {
                        "type": "operation",
                        "traits": {
                            "smithy.api#endpoint": {"hostPrefix": "{AccountId}."}
                        }
                    }
                }
            }"#,
        )
        .unwrap();
        let model = S3ControlModelTransformer.apply(model, &S3_CONTROL).unwrap();
        let has_endpoint = |id: &str| {
            model
                .get_shape(&ShapeId::new(id).unwrap())
                .and_then(|shape| shape.as_shape())
                .unwrap()
                .has_trait(&ENDPOINT)
        };
        assert!(!has_endpoint(
            "com.amazonaws.s3control#GetPublicAccessBlock"
        ));
        assert!(has_endpoint("example#OtherOperation"));
    }
}
