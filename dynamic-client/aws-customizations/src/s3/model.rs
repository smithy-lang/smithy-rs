/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use aws_smithy_dynamic_client_api::customization::{ModelTransformerError, TransformModel};
use aws_smithy_lang::knowledge::ServiceClosureIndex;
use aws_smithy_lang::shape::{
    MemberShape, OperationShape, Shape, ShapeType, SimpleShape, StructureShape,
};
use aws_smithy_lang::{Model, Node, NodeObject, NodeValue, ShapeId};
use std::error::Error;
use std::fmt;

const S3: ShapeId = ShapeId::from_static("com.amazonaws.s3#AmazonS3");
const S3_MODEL_TRANSFORMED: &str = "aws.customizations#s3ModelTransformed";
const EXPIRES: ShapeId = ShapeId::from_static("com.amazonaws.s3#Expires");
const EXPIRES_STRING: ShapeId = ShapeId::from_static("aws.sdk.rust.s3.synthetic#ExpiresString");
const AUTH: ShapeId = ShapeId::from_static("smithy.api#auth");
const DEFAULT: ShapeId = ShapeId::from_static("smithy.api#default");
const DEPRECATED: ShapeId = ShapeId::from_static("smithy.api#deprecated");
const DOCUMENTATION: ShapeId = ShapeId::from_static("smithy.api#documentation");
const HTTP: ShapeId = ShapeId::from_static("smithy.api#http");
const HTTP_HEADER: ShapeId = ShapeId::from_static("smithy.api#httpHeader");
const OPTIONAL_AUTH: ShapeId = ShapeId::from_static("smithy.api#optionalAuth");
const OUTPUT: ShapeId = ShapeId::from_static("smithy.api#output");

// The S3 model changes. `Expires` becomes a timestamp. Each output with `Expires` gets
// `@deprecated` on `Expires`, and an `ExpiresString` member with the raw header and the docs of
// `Expires`. The transform removes `@default` from bool, number and `intEnum` shapes and from
// the members that target them, so a missing value stays unset in an output. It also removes
// `/{Bucket}` from the `@http` URI of each operation with a `Bucket` input member. The endpoint
// rules put the bucket in the host, or back in the path for a path-style request. Each operation
// without its own `@auth` gets `@optionalAuth`, so the client sends a call without credentials
// unsigned. A public bucket accepts unsigned calls.
#[derive(Debug)]
pub(super) struct S3ModelTransformer;

impl TransformModel for S3ModelTransformer {
    fn name(&self) -> &'static str {
        "s3"
    }

    fn apply(&self, model: Model, service: &ShapeId) -> Result<Model, ModelTransformerError> {
        if service != &S3 {
            return Ok(model);
        }
        if model
            .metadata()
            .get(S3_MODEL_TRANSFORMED)
            .and_then(Node::as_bool)
            == Some(true)
        {
            return Ok(model);
        }
        let Some(closure) = model.knowledge::<ServiceClosureIndex<'_>>().get(service) else {
            return Ok(model);
        };
        let mut assembler = Model::assembler();
        for (key, value) in model.metadata().iter() {
            assembler = assembler.put_metadata(key.to_owned(), value.clone());
        }
        assembler = assembler.put_metadata(S3_MODEL_TRANSFORMED.to_owned(), Node::from(true));
        for shape in model.non_prelude_shapes() {
            if !closure.contains(shape.id()) {
                assembler = assembler.add_shape(shape.shape().clone());
                continue;
            }
            let shape = match shape.shape().clone() {
                Shape::Simple(simple) if simple.id() == &EXPIRES => timestamp(simple).into(),
                Shape::Structure(structure) => {
                    without_defaults(&model, expires_string(structure)).into()
                }
                Shape::Simple(simple) if is_bool_or_number(simple.shape_type()) => simple
                    .to_builder()
                    .remove_trait(&DEFAULT)
                    .build()
                    .expect("removing a trait keeps a shape valid")
                    .into(),
                Shape::IntEnum(int_enum) => int_enum
                    .to_builder()
                    .remove_trait(&DEFAULT)
                    .build()
                    .expect("removing a trait keeps a shape valid")
                    .into(),
                Shape::Operation(operation) => {
                    optional_auth(strip_bucket(&model, operation)?).into()
                }
                shape => shape,
            };
            assembler = assembler.add_shape(shape);
        }
        assembler = assembler.add_shape(
            SimpleShape::builder(ShapeType::String, EXPIRES_STRING)
                .build()
                .expect("a string shape with a valid ID"),
        );
        assembler
            .assemble()
            .into_result()
            .map_err(ModelTransformerError::new)
    }
}

// Returns `operation` without `/{Bucket}` at the start of its `@http` URI, when its input has a
// `Bucket` member. `/{Bucket}/{Key+}` becomes `/{Key+}`, and `/{Bucket}?list-type=2` becomes
// `/?list-type=2`.
fn strip_bucket(
    model: &Model,
    operation: OperationShape,
) -> Result<OperationShape, ModelTransformerError> {
    let has_bucket = model
        .get_shape(operation.input())
        .and_then(|input| input.as_shape())
        .is_some_and(|input| input.member("Bucket").is_some());
    let Some(http) = operation.traits().get(&HTTP).and_then(Node::as_object) else {
        return Ok(operation);
    };
    if !has_bucket {
        return Ok(operation);
    }
    let uri = http.get("uri").and_then(Node::as_str).unwrap_or_default();
    let Some(rest) = uri.strip_prefix("/{Bucket}") else {
        return Err(ModelTransformerError::new(UnexpectedBucketUri(
            uri.to_owned(),
        )));
    };
    let rest = if rest.starts_with('/') {
        rest.to_owned()
    } else {
        format!("/{rest}")
    };
    let mut http = http.clone();
    http.insert("uri", rest);
    Ok(operation
        .to_builder()
        .add_trait(HTTP, http)
        .build()
        .expect("replacing the URI keeps an operation valid"))
}

// Returns `operation` with `@optionalAuth`, when the operation has no `@auth` of its own.
fn optional_auth(operation: OperationShape) -> OperationShape {
    if operation.traits().contains(&AUTH) {
        return operation;
    }
    operation
        .to_builder()
        .add_trait(OPTIONAL_AUTH, NodeObject::new())
        .build()
        .expect("adding a trait keeps an operation valid")
}

// This error means an operation has a `Bucket` input member, and its `@http` URI doesn't start
// with `/{Bucket}`.
#[derive(Debug)]
struct UnexpectedBucketUri(String);

impl fmt::Display for UnexpectedBucketUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the S3 URI `{}` doesn't start with `/{{Bucket}}`",
            self.0
        )
    }
}

impl Error for UnexpectedBucketUri {}

// Returns `shape` as a timestamp shape with the same traits.
fn timestamp(shape: SimpleShape) -> SimpleShape {
    let mut builder = SimpleShape::builder(ShapeType::Timestamp, shape.id().clone());
    for applied in shape.traits().iter() {
        builder = builder.add_trait(applied.id().clone(), applied.value().clone());
    }
    builder
        .build()
        .expect("the traits were valid on the string shape")
}

// Returns `structure` with `@deprecated` on `Expires` and an `ExpiresString` member, when
// `structure` is an output with an `Expires` member.
fn expires_string(structure: StructureShape) -> StructureShape {
    let mut builder = structure.to_builder();
    let expires = structure
        .members()
        .find(|member| member.name().eq_ignore_ascii_case("Expires"));
    if let Some(expires) = expires.filter(|_| structure.traits().contains(&OUTPUT)) {
        let mut deprecated = NodeObject::new();
        deprecated.insert(
            "message",
            "Please use `ExpiresString`, which contains the raw, unparsed value of this field.",
        );
        builder = builder.add_member(
            expires
                .to_builder()
                .add_trait(DEPRECATED, deprecated)
                .build()
                .expect("adding a trait keeps a member valid"),
        );
        let id = format!("{}String", expires.id());
        let mut string_member = MemberShape::builder(id.as_str(), EXPIRES_STRING).add_trait(
            HTTP_HEADER,
            Node::new(NodeValue::String("ExpiresString".into())),
        );
        if let Some(docs) = expires.traits().get(&DOCUMENTATION) {
            string_member = string_member.add_trait(DOCUMENTATION, docs.clone());
        }
        builder = builder.add_member(
            string_member
                .build()
                .expect("a member with a valid ID and target"),
        );
    }
    builder
        .build()
        .expect("the structure was valid before the changes")
}

// Returns `structure` without `@default` on the members that target a bool or number shape.
fn without_defaults(model: &Model, structure: StructureShape) -> StructureShape {
    let mut builder = structure.to_builder();
    for member in structure.members() {
        let target = model
            .get_shape(member.target())
            .and_then(|shape| shape.as_shape());
        if target.is_some_and(|target| is_bool_or_number(target.shape_type())) {
            builder = builder.add_member(
                member
                    .to_builder()
                    .remove_trait(&DEFAULT)
                    .build()
                    .expect("removing a trait keeps a member valid"),
            );
        }
    }
    builder
        .build()
        .expect("the structure was valid before the changes")
}

fn is_bool_or_number(shape_type: ShapeType) -> bool {
    matches!(
        shape_type,
        ShapeType::Boolean
            | ShapeType::Byte
            | ShapeType::Short
            | ShapeType::Integer
            | ShapeType::Long
            | ShapeType::Float
            | ShapeType::Double
            | ShapeType::BigInteger
            | ShapeType::BigDecimal
            | ShapeType::IntEnum
    )
}

#[cfg(test)]
mod tests {
    use super::{S3ModelTransformer, DEFAULT, DEPRECATED, DOCUMENTATION, HTTP, OPTIONAL_AUTH, S3};
    use aws_smithy_dynamic_client_api::customization::TransformModel;
    use aws_smithy_lang::{Model, Node, ShapeId};
    use std::path::PathBuf;

    #[test]
    fn expires_is_deprecated_and_expires_string_has_its_docs() {
        let model = Model::from_json_file(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../aws/sdk/aws-models/s3.json"),
        )
        .unwrap();
        let model = S3ModelTransformer.apply(model, &S3).unwrap();
        let member = |id: &str| {
            model
                .get_shape(&ShapeId::new(id).unwrap())
                .and_then(|shape| shape.as_member())
                .unwrap()
        };
        let expires = member("com.amazonaws.s3#HeadObjectOutput$Expires");
        let expires_string = member("com.amazonaws.s3#HeadObjectOutput$ExpiresString");
        assert!(expires.traits().contains(&DEPRECATED));
        assert_eq!(
            expires.traits().get(&DOCUMENTATION),
            expires_string.traits().get(&DOCUMENTATION),
        );
        assert!(expires_string.traits().get(&DOCUMENTATION).is_some());
    }

    #[test]
    fn bool_and_number_members_lose_their_default() {
        let model = Model::from_json_str(
            "s3.json",
            r#"{
                "smithy": "2.0",
                "shapes": {
                    "com.amazonaws.s3#AmazonS3": {
                        "type": "service",
                        "version": "2006-03-01",
                        "operations": [{ "target": "com.amazonaws.s3#Op" }]
                    },
                    "com.amazonaws.s3#Op": {
                        "type": "operation",
                        "output": { "target": "com.amazonaws.s3#Output" }
                    },
                    "com.amazonaws.s3#Count": {
                        "type": "integer",
                        "traits": { "smithy.api#default": 0 }
                    },
                    "com.amazonaws.s3#Level": {
                        "type": "intEnum",
                        "members": {
                            "LOW": { "target": "smithy.api#Unit", "traits": { "smithy.api#enumValue": 1 } }
                        },
                        "traits": { "smithy.api#default": 1 }
                    },
                    "com.amazonaws.s3#Output": {
                        "type": "structure",
                        "members": {
                            "Count": {
                                "target": "com.amazonaws.s3#Count",
                                "traits": { "smithy.api#default": 0 }
                            },
                            "Level": {
                                "target": "com.amazonaws.s3#Level",
                                "traits": { "smithy.api#default": 1 }
                            },
                            "Name": { "target": "smithy.api#String" }
                        }
                    }
                }
            }"#,
        )
        .unwrap();
        let model = S3ModelTransformer.apply(model, &S3).unwrap();
        let shape = |id: &str| model.get_shape(&ShapeId::new(id).unwrap()).unwrap();
        for id in ["com.amazonaws.s3#Count", "com.amazonaws.s3#Level"] {
            assert!(!shape(id).as_shape().unwrap().has_trait(&DEFAULT), "{id}");
        }
        for id in [
            "com.amazonaws.s3#Output$Count",
            "com.amazonaws.s3#Output$Level",
        ] {
            assert!(
                !shape(id).as_member().unwrap().traits().contains(&DEFAULT),
                "{id}"
            );
        }
    }

    #[test]
    fn operations_without_their_own_auth_get_optional_auth() {
        let model = Model::from_json_file(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../aws/sdk/aws-models/s3.json"),
        )
        .unwrap();
        let model = S3ModelTransformer.apply(model, &S3).unwrap();
        let has_optional_auth = |name: &str| {
            model
                .get_shape(&ShapeId::new(&format!("com.amazonaws.s3#{name}")).unwrap())
                .and_then(|shape| shape.as_shape())
                .unwrap()
                .has_trait(&OPTIONAL_AUTH)
        };
        assert!(has_optional_auth("GetObject"));
        assert!(!has_optional_auth("WriteGetObjectResponse"));
    }

    #[test]
    fn only_the_s3_service_closure_is_transformed() {
        let model = Model::from_json_str(
            "multi-service.json",
            r#"{
                "smithy": "2.0",
                "shapes": {
                    "com.amazonaws.s3#AmazonS3": {
                        "type": "service",
                        "version": "2006-03-01",
                        "operations": [{"target": "com.amazonaws.s3#GetObject"}]
                    },
                    "com.amazonaws.s3#GetObject": {
                        "type": "operation",
                        "input": {"target": "com.amazonaws.s3#GetObjectInput"},
                        "traits": {
                            "smithy.api#http": {"method": "GET", "uri": "/{Bucket}/{Key+}"}
                        }
                    },
                    "com.amazonaws.s3#GetObjectInput": {
                        "type": "structure",
                        "members": {
                            "Bucket": {"target": "smithy.api#String"},
                            "Key": {"target": "smithy.api#String"}
                        }
                    },
                    "example#OtherService": {
                        "type": "service",
                        "version": "1",
                        "operations": [{"target": "example#OtherOperation"}]
                    },
                    "example#OtherOperation": {
                        "type": "operation",
                        "input": {"target": "example#OtherInput"},
                        "traits": {
                            "smithy.api#http": {
                                "method": "GET",
                                "uri": "/v20180820/accesspoint/{Name}"
                            }
                        }
                    },
                    "example#OtherInput": {
                        "type": "structure",
                        "members": {
                            "Bucket": {"target": "smithy.api#String"},
                            "Name": {"target": "smithy.api#String"},
                            "Flag": {
                                "target": "example#Flag",
                                "traits": {"smithy.api#default": false}
                            }
                        }
                    },
                    "example#Flag": {
                        "type": "boolean",
                        "traits": {"smithy.api#default": false}
                    }
                }
            }"#,
        )
        .unwrap();
        let model = S3ModelTransformer.apply(model, &S3).unwrap();
        let shape = |id: &str| {
            model
                .get_shape(&ShapeId::new(id).unwrap())
                .and_then(|shape| shape.as_shape())
                .unwrap()
        };
        let http = shape("example#OtherOperation")
            .traits()
            .get(&HTTP)
            .and_then(Node::as_object)
            .unwrap();
        assert_eq!(
            Some("/v20180820/accesspoint/{Name}"),
            http.get("uri").and_then(Node::as_str)
        );
        assert!(shape("example#Flag").has_trait(&DEFAULT));
        let flag_member = model
            .get_shape(&ShapeId::new("example#OtherInput$Flag").unwrap())
            .and_then(|shape| shape.as_member())
            .unwrap();
        assert!(flag_member.traits().contains(&DEFAULT));
        assert!(shape("com.amazonaws.s3#GetObject")
            .traits()
            .get(&HTTP)
            .and_then(Node::as_object)
            .and_then(|http| http.get("uri"))
            .and_then(Node::as_str)
            .is_some_and(|uri| uri == "/{Key+}"));
    }
}
