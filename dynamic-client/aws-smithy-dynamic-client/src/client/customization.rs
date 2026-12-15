/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// This module checks that a plugin claims each customization a service requires. The check
// reads the private service table. The module also applies the model transforms from runtime
// plugins, before `build()` builds schemas.

use crate::config::ClaimedCustomization;
use crate::error::BuildError;
use aws_smithy_dynamic_client_api::customization::{SharedModelTransformer, TransformModel};
use aws_smithy_lang::{Model, ShapeId};
use aws_smithy_types::config_bag::ConfigBag;
use std::collections::BTreeSet;

const S3: ShapeId = ShapeId::from_static("com.amazonaws.s3#AmazonS3");
const S3_CUSTOMIZATION: ShapeId = ShapeId::from_static("aws.customizations#s3");
const S3_CONTROL: ShapeId =
    ShapeId::from_static("com.amazonaws.s3control#AWSS3ControlServiceV20180820");
const S3_CONTROL_CUSTOMIZATION: ShapeId = ShapeId::from_static("aws.customizations#s3control");

// Each entry gives a service ID and the customizations that the service requires.
pub(super) type RequiredCustomizations = [(ShapeId, &'static [ShapeId])];

// `build()` checks the claims for each service against this table.
pub(super) const REQUIRED_CUSTOMIZATIONS: &RequiredCustomizations = &[
    (S3, &[S3_CUSTOMIZATION]),
    (S3_CONTROL, &[S3_CONTROL_CUSTOMIZATION]),
];

// Applies `transforms` to `model` in order.
pub(super) fn transform(
    model: Model,
    service: &ShapeId,
    transforms: &[SharedModelTransformer],
) -> Result<Model, BuildError> {
    let mut model = model;
    for transform in transforms {
        model = transform.apply(model, service).map_err(|source| {
            BuildError::customization_transform_failed(transform.name(), service.clone(), source)
        })?;
    }
    Ok(model)
}

// Checks the claims in `cfg` against the customizations that `required` lists for `service`.
// Fails when a listed customization has no claim, or when a claim matches no listed
// customization. IDs compare as exact strings.
pub(super) fn check_claims(
    service: &ShapeId,
    cfg: &ConfigBag,
    required: &RequiredCustomizations,
) -> Result<(), BuildError> {
    // Sorted IDs keep the order in the error stable.
    let required: BTreeSet<ShapeId> = required
        .iter()
        .filter(|(id, _)| id == service)
        .flat_map(|(_, ids)| ids.iter().cloned())
        .collect();
    let claimed: BTreeSet<ShapeId> = cfg
        .load::<ClaimedCustomization>()
        .map(|claim| claim.id().clone())
        .collect();
    let unclaimed: Vec<ShapeId> = required.difference(&claimed).cloned().collect();
    if !unclaimed.is_empty() {
        return Err(BuildError::unclaimed_customizations(
            service.clone(),
            unclaimed,
        ));
    }
    let unexpected: Vec<ShapeId> = claimed.difference(&required).cloned().collect();
    if !unexpected.is_empty() {
        return Err(BuildError::unexpected_customization_claims(
            service.clone(),
            unexpected,
        ));
    }
    Ok(())
}

// Returns a runtime plugin that claims every customization that `service` requires, for tests
// that build a client of such a service with no customization crate.
#[cfg(test)]
pub(crate) fn test_claims(
    service: &ShapeId,
) -> aws_smithy_runtime_api::client::runtime_plugin::StaticRuntimePlugin {
    let mut layer = aws_smithy_types::config_bag::Layer::new("TestClaims");
    for (_, ids) in REQUIRED_CUSTOMIZATIONS
        .iter()
        .filter(|(id, _)| id == service)
    {
        for id in ids.iter() {
            layer.store_append(ClaimedCustomization::new(id.clone()));
        }
    }
    aws_smithy_runtime_api::client::runtime_plugin::StaticRuntimePlugin::new()
        .with_config(layer.freeze())
}

#[cfg(test)]
mod tests {
    use super::{check_claims, transform, RequiredCustomizations};
    use crate::config::{BehaviorVersion, ClaimedCustomization, Config};
    use crate::error::BuildErrorKind;
    use crate::{BuildError, DynamicClient};
    use aws_smithy_async::test_util::instant_time_and_sleep;
    use aws_smithy_dynamic_client_api::customization::{
        ModelTransformerError, SharedModelTransformer, TransformModel,
    };
    use aws_smithy_http_client::test_util::NeverClient;
    use aws_smithy_lang::shape::{ShapeType, SimpleShape};
    use aws_smithy_lang::{Model, ShapeId};
    use aws_smithy_runtime_api::client::runtime_plugin::StaticRuntimePlugin;
    use aws_smithy_types::config_bag::{ConfigBag, Layer};
    use std::path::PathBuf;
    use std::time::UNIX_EPOCH;

    const SPROCKETS: ShapeId = ShapeId::from_static("example.customizations#Sprockets");
    const NO_REQUIREMENT: ShapeId = ShapeId::from_static("example.customizations#NoRequirement");
    const WIDGET: ShapeId = ShapeId::from_static("smithy.example#Widget");
    const REQUIRED: &RequiredCustomizations = &[(SPROCKETS, &[WIDGET])];

    fn id(id: &str) -> ShapeId {
        ShapeId::new(id).unwrap()
    }

    fn model() -> Model {
        Model::from_json_file(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/customizations.json"),
        )
        .unwrap()
    }

    // Checks `claims` for `service` against the test table.
    fn check(service: &ShapeId, claims: &[&str]) -> Result<(), BuildError> {
        let mut layer = Layer::new("TestClaims");
        for claim in claims {
            layer.store_append(ClaimedCustomization::new(id(claim)));
        }
        check_claims(service, &ConfigBag::of_layers(vec![layer]), REQUIRED)
    }

    fn unclaimed(err: &BuildError) -> &[ShapeId] {
        match err.kind() {
            BuildErrorKind::UnclaimedCustomizations { ids, .. } => ids,
            kind => panic!("unexpected error kind: {kind:?}"),
        }
    }

    fn unexpected(err: &BuildError) -> &[ShapeId] {
        match err.kind() {
            BuildErrorKind::UnexpectedCustomizationClaims { ids, .. } => ids,
            kind => panic!("unexpected error kind: {kind:?}"),
        }
    }

    const MARKER: ShapeId = ShapeId::from_static("example.customizations#Marker");

    #[derive(Debug)]
    struct AddMarker;

    impl TransformModel for AddMarker {
        fn name(&self) -> &'static str {
            "add marker"
        }

        fn apply(&self, model: Model, _service: &ShapeId) -> Result<Model, ModelTransformerError> {
            let mut assembler = Model::assembler();
            for (key, value) in model.metadata().iter() {
                assembler = assembler.put_metadata(key.to_owned(), value.clone());
            }
            for shape in model.non_prelude_shapes() {
                assembler = assembler.add_shape(shape.shape().clone());
            }
            assembler = assembler.add_shape(
                SimpleShape::builder(ShapeType::String, MARKER)
                    .build()
                    .expect("a string shape with a valid ID"),
            );
            assembler
                .assemble()
                .into_result()
                .map_err(ModelTransformerError::new)
        }
    }

    #[derive(Debug)]
    struct CheckMarker;

    impl TransformModel for CheckMarker {
        fn name(&self) -> &'static str {
            "check marker"
        }

        fn apply(&self, model: Model, _service: &ShapeId) -> Result<Model, ModelTransformerError> {
            if model.get_shape(&MARKER).is_some() {
                Ok(model)
            } else {
                Err(ModelTransformerError::new(std::io::Error::other(
                    "the marker shape is missing",
                )))
            }
        }
    }

    #[test]
    fn plugin_transforms_apply_in_order() {
        let model = transform(
            model(),
            &SPROCKETS,
            &[
                SharedModelTransformer::new(AddMarker),
                SharedModelTransformer::new(CheckMarker),
            ],
        )
        .unwrap();
        assert!(model.get_shape(&MARKER).is_some());
    }

    #[test]
    fn a_required_customization_without_a_claim_fails() {
        let err = check(&SPROCKETS, &[]).unwrap_err();
        assert_eq!([WIDGET], unclaimed(&err));
    }

    #[test]
    fn a_matching_claim_passes() {
        check(&SPROCKETS, &["smithy.example#Widget"]).unwrap();
    }

    #[test]
    fn a_claim_for_another_id_leaves_the_requirement_unclaimed() {
        let err = check(&SPROCKETS, &["smithy.example#Sprocket"]).unwrap_err();
        assert_eq!([WIDGET], unclaimed(&err));
    }

    #[test]
    fn a_claim_that_differs_only_in_case_leaves_the_requirement_unclaimed() {
        let err = check(&SPROCKETS, &["smithy.example#widget"]).unwrap_err();
        assert_eq!([WIDGET], unclaimed(&err));
    }

    #[test]
    fn a_claim_for_a_service_that_requires_none_fails() {
        let err = check(&NO_REQUIREMENT, &["smithy.example#Widget"]).unwrap_err();
        assert_eq!([WIDGET], unexpected(&err));
    }

    #[test]
    fn a_service_that_requires_none_passes_without_claims() {
        check(&NO_REQUIREMENT, &[]).unwrap();
    }

    // Returns a config layer that claims each of `claims`.
    fn claims(claims: &[&str]) -> Layer {
        let mut layer = Layer::new("TestClaims");
        for claim in claims {
            layer.store_append(ClaimedCustomization::new(id(claim)));
        }
        layer
    }

    // `build()` checks the claims from the runtime plugins against the production table.
    #[test]
    fn build_checks_the_claims_of_the_runtime_plugins() {
        let (_, sleep) = instant_time_and_sleep(UNIX_EPOCH);
        let err = DynamicClient::builder()
            .model_file(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/models/customizations.json"),
            )
            .service(SPROCKETS)
            .config(
                Config::builder()
                    .behavior_version(BehaviorVersion::latest())
                    .http_client(NeverClient::new())
                    .sleep_impl(sleep)
                    .runtime_plugin(
                        StaticRuntimePlugin::new()
                            .with_config(claims(&["smithy.example#Widget"]).freeze()),
                    ),
            )
            .build()
            .unwrap_err();
        let BuildErrorKind::UnexpectedCustomizationClaims { ids, .. } = err.kind() else {
            panic!("unexpected error kind: {:?}", err.kind());
        };
        assert_eq!([WIDGET], ids.as_slice());
    }
}
