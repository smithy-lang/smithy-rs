/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// Response checksum validation for operations with `@aws.protocols#httpChecksum`.

use super::HTTP_CHECKSUM;
use crate::DynamicInput;
use aws_smithy_checksums::ChecksumAlgorithm;
use aws_smithy_lang::shape::OperationView;
use aws_smithy_lang::Node;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::interceptors::context::{
    BeforeDeserializationInterceptorContextMut, BeforeSerializationInterceptorContextMut,
};
use aws_smithy_runtime_api::client::interceptors::{dyn_dispatch_hint, Intercept};
use aws_smithy_runtime_api::client::retries::RequestAttempts;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_runtime_api::client::unit_of_work::checksums::{
    ChecksumEvent, ChecksumEventKind, ChecksumSkip, Match, Mismatch, NotValidated,
    ObserveResponseChecksum, SharedResponseChecksumObserver, Validating,
};
use aws_smithy_runtime_api::http::Headers;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::checksum_config::ResponseChecksumValidation;
use aws_smithy_types::config_bag::{ConfigBag, Layer, Storable, StoreReplace};
use aws_smithy_types::DocumentV2;
use std::mem;

// The value of the validation mode member that turns on response checksum validation.
const ENABLED: &str = "ENABLED";

// Returns the response checksum interceptor of `operation`, or `None` when its `@httpChecksum`
// has no `requestValidationModeMember`.
pub(crate) fn response_checksum_interceptor(
    operation: &OperationView<'_>,
) -> Option<ResponseChecksumInterceptor> {
    let http_checksum = operation.get_trait(&HTTP_CHECKSUM)?.as_object()?;
    let validation_mode_member = http_checksum
        .get("requestValidationModeMember")
        .and_then(Node::as_str)?
        .to_owned();
    // The interceptor compares algorithm names in lowercase, such as `crc32` for `CRC32`.
    let response_algorithms = http_checksum
        .get("responseAlgorithms")
        .and_then(Node::as_array)
        .unwrap_or_default()
        .iter()
        .filter_map(Node::as_str)
        .map(str::to_ascii_lowercase)
        .collect();
    Some(ResponseChecksumInterceptor {
        response_algorithms,
        validation_mode_member,
    })
}

#[derive(Debug)]
struct ResponseChecksumInterceptorState {
    validation_enabled: bool,
}
impl Storable for ResponseChecksumInterceptorState {
    type Storer = StoreReplace<Self>;
}

#[derive(Debug)]
pub(crate) struct ResponseChecksumInterceptor {
    // The algorithms of `responseAlgorithms`, in lowercase.
    response_algorithms: Vec<String>,
    // The input member that `requestValidationModeMember` specifies.
    validation_mode_member: String,
}

#[dyn_dispatch_hint]
impl Intercept for ResponseChecksumInterceptor {
    fn name(&self) -> &'static str {
        "ResponseChecksumInterceptor"
    }

    fn modify_before_serialization(
        &self,
        context: &mut BeforeSerializationInterceptorContextMut<'_>,
        _runtime_components: &RuntimeComponents,
        cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        // `ResponseChecksumValidation` comes from the client config or an `SdkConfig`. The default
        // is `WhenSupported`.
        let response_checksum_validation = cfg
            .load::<ResponseChecksumValidation>()
            .unwrap_or(&ResponseChecksumValidation::WhenSupported);
        // TODO(dynamic-client): Read the operation's `@httpChecksum` trait and set the checksum
        // mode header on the request. Then this interceptor stops depending on the input type, and
        // generated clients can share it. This is part of the decision about inlineables. Until
        // then, the downcast to `DynamicInput` sets the validation mode member.
        let input = context
            .input_mut()
            .downcast_mut::<DynamicInput>()
            .ok_or("the input of the call is not a `DynamicInput`")?;
        let members = input
            .members_mut()
            .as_object_mut()
            .ok_or("the input members of the call are not an object")?;
        let request_validation_enabled = members
            .get(&self.validation_mode_member)
            .and_then(DocumentV2::as_string)
            == Some(ENABLED);
        // `WhenSupported` turns validation on. `WhenRequired` leaves it off, because a model can't
        // mark a response checksum as required. A call that sets the mode member to `ENABLED`
        // turns validation on with either setting.
        let validation_enabled = request_validation_enabled
            || *response_checksum_validation != ResponseChecksumValidation::WhenRequired;
        if !request_validation_enabled && validation_enabled {
            members.insert(
                self.validation_mode_member.clone(),
                DocumentV2::String(ENABLED.to_owned()),
            );
        }

        let mut layer = Layer::new("ResponseChecksumInterceptor");
        layer.store_put(ResponseChecksumInterceptorState { validation_enabled });
        cfg.push_layer(layer);

        Ok(())
    }

    fn modify_before_deserialization(
        &self,
        context: &mut BeforeDeserializationInterceptorContextMut<'_>,
        _runtime_components: &RuntimeComponents,
        cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let state = cfg
            .load::<ResponseChecksumInterceptorState>()
            .expect("set in `modify_before_serialization`");

        // `ResponseChecksumValidation` comes from the client config or an `SdkConfig`. The default
        // is `WhenSupported`.
        let response_checksum_validation = cfg
            .load::<ResponseChecksumValidation>()
            .unwrap_or(&ResponseChecksumValidation::WhenSupported);

        // When the call did not turn validation on, `WhenSupported` turns it on and `WhenRequired`
        // leaves it off.
        let validation_enabled = if !state.validation_enabled {
            match response_checksum_validation {
                ResponseChecksumValidation::WhenRequired => false,
                ResponseChecksumValidation::WhenSupported => true,
                _ => true,
            }
        } else {
            true
        };

        let response = context.response_mut();
        // A caller that wants to know how validation went registers an observer, such as a
        // `Capture` from `aws-smithy-observability`. Most calls have no observer.
        let observers: Vec<SharedResponseChecksumObserver> = cfg
            .load::<SharedResponseChecksumObserver>()
            .cloned()
            .collect();
        // The interceptor reads the attempt number only when an observer needs it. A call without
        // an observer does one config-bag lookup.
        let attempt = if observers.is_empty() {
            1
        } else {
            cfg.load::<RequestAttempts>()
                .map_or(1, RequestAttempts::attempts)
        };
        // The interceptor never validates an error response. A mismatch would replace the modeled
        // error with a body error, and the retry classifier treats a body error as transient.
        if !response.status().is_success() {
            notify(
                &observers,
                attempt,
                ChecksumEventKind::NotValidated(NotValidated::new(ChecksumSkip::ErrorResponse)),
            );
            return Ok(());
        }

        if !validation_enabled {
            notify(
                &observers,
                attempt,
                ChecksumEventKind::NotValidated(NotValidated::new(ChecksumSkip::Disabled)),
            );
            return Ok(());
        }

        match check_headers_for_precalculated_checksum(
            response.headers(),
            &self.response_algorithms,
        ) {
            Ok((checksum_algorithm, precalculated_checksum)) => {
                notify(
                    &observers,
                    attempt,
                    ChecksumEventKind::Validating(Validating::new(checksum_algorithm.as_str())),
                );

                let mut body = SdkBody::taken();
                mem::swap(&mut body, response.body_mut());

                let mut body = wrap_body_with_checksum_validator(
                    body,
                    checksum_algorithm,
                    precalculated_checksum,
                    observers,
                    attempt,
                );
                mem::swap(&mut body, response.body_mut());
            }
            Err(skip) => {
                let skip = if skip == ChecksumSkip::NoChecksum
                    && !observers.is_empty()
                    && has_unsupported_checksum_header(
                        response.headers(),
                        &self.response_algorithms,
                    ) {
                    ChecksumSkip::UnsupportedAlgorithm
                } else {
                    skip
                };
                notify(
                    &observers,
                    attempt,
                    ChecksumEventKind::NotValidated(NotValidated::new(skip)),
                );
            }
        }

        Ok(())
    }
}

// Returns `body` wrapped so that it calculates a checksum with `checksum_algorithm` as it streams,
// and compares it with `precalculated_checksum`. When validation ends, each of `observers` gets an
// event for `attempt`.
pub(crate) fn wrap_body_with_checksum_validator(
    body: SdkBody,
    checksum_algorithm: ChecksumAlgorithm,
    precalculated_checksum: bytes::Bytes,
    observers: Vec<SharedResponseChecksumObserver>,
    attempt: u32,
) -> SdkBody {
    use aws_smithy_checksums::body::validate;

    body.map(move |body: SdkBody| {
        let body = validate::ChecksumBody::new(
            body,
            checksum_algorithm.into_impl(),
            precalculated_checksum.clone(),
        );
        if observers.is_empty() {
            return SdkBody::from_body_1_x(body);
        }
        let observers = observers.clone();
        SdkBody::from_body_1_x(
            body.with_completion(move |end| report_end(&observers, attempt, end)),
        )
    })
}

// Sends one event to every observer.
fn notify(observers: &[SharedResponseChecksumObserver], attempt: u32, kind: ChecksumEventKind<'_>) {
    let event = ChecksumEvent::new(attempt, kind);
    observers.iter().for_each(|o| o.on_event(&event));
}

fn report_end(
    observers: &[SharedResponseChecksumObserver],
    attempt: u32,
    end: aws_smithy_checksums::body::validate::ValidationEnd,
) {
    use aws_smithy_checksums::body::validate::ValidationEnd;
    use aws_smithy_types::base64;

    match &end {
        ValidationEnd::Matched { actual } => {
            let computed = base64::encode(actual);
            notify(
                observers,
                attempt,
                ChecksumEventKind::Matched(Match::new(&computed)),
            );
        }
        ValidationEnd::Mismatched { expected, actual } => {
            let (expected, computed) = (base64::encode(expected), base64::encode(actual));
            let kind = ChecksumEventKind::Mismatched(Mismatch::new(&expected, &computed));
            notify(observers, attempt, kind);
        }
        ValidationEnd::Dropped => notify(observers, attempt, ChecksumEventKind::Dropped),
        // The interceptor never reports a match for an ending that a later `aws-smithy-checksums`
        // adds.
        _ => notify(observers, attempt, ChecksumEventKind::Errored),
    }
}

// Returns whether the response has a checksum header for an algorithm that the operation lists
// but the SDK does not compute, such as MD5.
fn has_unsupported_checksum_header(
    headers: &Headers,
    response_algorithms: &[impl AsRef<str>],
) -> bool {
    response_algorithms
        .iter()
        .filter(|algorithm| {
            !aws_smithy_checksums::http::CHECKSUM_ALGORITHMS_IN_PRIORITY_ORDER
                .iter()
                .any(|supported| supported.eq_ignore_ascii_case(algorithm.as_ref()))
        })
        .any(|algorithm| {
            headers
                .get(format!(
                    "x-amz-checksum-{}",
                    algorithm.as_ref().to_ascii_lowercase()
                ))
                .is_some()
        })
}

// Returns the checksum from `headers` to validate the response body against. With several
// checksum headers, the algorithm that is fastest to compute wins. When the interceptor can't use
// that header, or the response has no checksum header, the function returns the reason to skip.
pub(crate) fn check_headers_for_precalculated_checksum(
    headers: &Headers,
    response_algorithms: &[impl AsRef<str>],
) -> Result<(ChecksumAlgorithm, bytes::Bytes), ChecksumSkip> {
    let checksum_algorithms_to_check =
        aws_smithy_checksums::http::CHECKSUM_ALGORITHMS_IN_PRIORITY_ORDER
            .into_iter()
            // The algorithms that may have checksummed the response body, from fastest to slowest.
            // The iterator skips an algorithm that the model does not list.
            .flat_map(|algo| {
                // The closure uses a `for` loop, because the compiler does not infer the right
                // lifetimes for `iter().find()`.
                for res_algo in response_algorithms {
                    if algo.eq_ignore_ascii_case(res_algo.as_ref()) {
                        return Some(algo);
                    }
                }

                None
            });

    for checksum_algorithm in checksum_algorithms_to_check {
        let checksum_algorithm: ChecksumAlgorithm = checksum_algorithm.parse().expect(
            "CHECKSUM_ALGORITHMS_IN_PRIORITY_ORDER only contains valid checksum algorithm names",
        );
        if let Some(base64_encoded_precalculated_checksum) =
            headers.get(checksum_algorithm.into_impl().header_name())
        {
            // S3 needs special handling for checksums of objects uploaded with `MultiPartUpload`.
            if is_part_level_checksum(base64_encoded_precalculated_checksum) {
                tracing::warn!(
                      more_info = "See https://docs.aws.amazon.com/AmazonS3/latest/userguide/checking-object-integrity.html#large-object-checksums for more information.",
                      "This checksum is a part-level checksum which can't be validated by the Rust SDK. Disable checksum validation for this request to fix this warning.",
                  );

                return Err(ChecksumSkip::PartLevelChecksum);
            }

            let precalculated_checksum = match aws_smithy_types::base64::decode(
                base64_encoded_precalculated_checksum,
            ) {
                Ok(decoded_checksum) => decoded_checksum.into(),
                Err(_) => {
                    tracing::error!("Checksum received from server could not be base64 decoded. No checksum validation will be performed.");
                    return Err(ChecksumSkip::InvalidChecksumHeader);
                }
            };

            return Ok((checksum_algorithm, precalculated_checksum));
        }
    }

    Err(ChecksumSkip::NoChecksum)
}

fn is_part_level_checksum(checksum: &str) -> bool {
    let mut found_number = false;
    let mut found_dash = false;

    for ch in checksum.chars().rev() {
        if ch.is_ascii_digit() {
            found_number = true;
            continue;
        }

        // Read from the end, digits and then a dash mark a part-level checksum.
        if found_number && ch == '-' {
            if found_dash {
                // A second dash means the value is not a part-level checksum.
                return false;
            }

            found_dash = true;
            continue;
        }

        break;
    }

    found_number && found_dash
}

#[cfg(test)]
mod tests {
    use super::{
        check_headers_for_precalculated_checksum, is_part_level_checksum,
        wrap_body_with_checksum_validator,
    };
    use aws_smithy_checksums::ChecksumAlgorithm;
    use aws_smithy_runtime_api::client::unit_of_work::checksums::ChecksumSkip;
    use aws_smithy_runtime_api::http::Headers;
    use aws_smithy_types::body::SdkBody;
    use aws_smithy_types::byte_stream::ByteStream;
    use aws_smithy_types::error::display::DisplayErrorContext;
    use bytes::Bytes;

    // The CRC32 of "Hello world", in base64.
    const HELLO_WORLD_CRC32: &str = "i9aeUg==";

    fn select(
        headers: &[(&'static str, &'static str)],
        response_algorithms: &[&str],
    ) -> Result<(ChecksumAlgorithm, Bytes), ChecksumSkip> {
        let mut map = Headers::new();
        for (name, value) in headers {
            map.insert(*name, *value);
        }
        check_headers_for_precalculated_checksum(&map, response_algorithms)
    }

    #[test]
    fn header_selection() {
        let crc32 = |bytes: &'static [u8]| Ok((ChecksumAlgorithm::Crc32, Bytes::from(bytes)));
        for (headers, response_algorithms, expected) in [
            (&[][..], &["crc32"][..], Err(ChecksumSkip::NoChecksum)),
            (
                &[("x-amz-checksum-crc32", HELLO_WORLD_CRC32)],
                &["crc32"],
                crc32(&[0x8b, 0xd6, 0x9e, 0x52]),
            ),
            // The model's algorithm names match in any case.
            (
                &[("x-amz-checksum-crc32", HELLO_WORLD_CRC32)],
                &["CRC32"],
                crc32(&[0x8b, 0xd6, 0x9e, 0x52]),
            ),
            // The interceptor ignores a header for an algorithm that the model does not list.
            (
                &[("x-amz-checksum-sha256", HELLO_WORLD_CRC32)],
                &["crc32"],
                Err(ChecksumSkip::NoChecksum),
            ),
            (
                &[("x-amz-checksum-crc32", "i9aeUg==-3")],
                &["crc32"],
                Err(ChecksumSkip::PartLevelChecksum),
            ),
            (
                &[("x-amz-checksum-crc32", "not base64!")],
                &["crc32"],
                Err(ChecksumSkip::InvalidChecksumHeader),
            ),
            // The interceptor still validates an empty or wrong-length value, so the value fails
            // as a mismatch.
            (&[("x-amz-checksum-crc32", "")], &["crc32"], crc32(&[])),
            (
                &[("x-amz-checksum-crc32", "AAA=")],
                &["crc32"],
                crc32(&[0, 0]),
            ),
            // The fastest algorithm wins. Its header decides, even when the interceptor can't use
            // it.
            (
                &[
                    ("x-amz-checksum-crc32", HELLO_WORLD_CRC32),
                    ("x-amz-checksum-crc32c", "AAAAAA=="),
                ],
                &["crc32", "crc32c"],
                Ok((ChecksumAlgorithm::Crc32c, Bytes::from_static(&[0, 0, 0, 0]))),
            ),
            (
                &[
                    ("x-amz-checksum-crc32", HELLO_WORLD_CRC32),
                    ("x-amz-checksum-crc32c", "AAAAAA==-3"),
                ],
                &["crc32", "crc32c"],
                Err(ChecksumSkip::PartLevelChecksum),
            ),
        ] {
            assert_eq!(
                select(headers, response_algorithms),
                expected,
                "{headers:?} for {response_algorithms:?}"
            );
        }
    }

    #[tokio::test]
    async fn empty_and_wrong_length_checksums_fail_as_a_mismatch() {
        for value in ["", "AAA="] {
            let (algorithm, precalculated) = select(&[("x-amz-checksum-crc32", value)], &["crc32"])
                .expect("the header is selected");
            let body = wrap_body_with_checksum_validator(
                SdkBody::from("Hello world"),
                algorithm,
                precalculated,
                Vec::new(),
                1,
            );

            let error = ByteStream::new(body).collect().await.unwrap_err();
            let source = std::error::Error::source(&error).expect("the body's error");
            assert!(
                source
                    .downcast_ref::<aws_smithy_checksums::body::validate::Error>()
                    .is_some(),
                "{value:?}: {error}"
            );
        }
    }

    #[tokio::test]
    async fn test_build_checksum_validated_body_works() {
        let checksum_algorithm = "crc32".parse().unwrap();
        let input_text = "Hello world";
        let precalculated_checksum = Bytes::from_static(&[0x8b, 0xd6, 0x9e, 0x52]);
        let body = ByteStream::new(SdkBody::from(input_text));

        let body = body.map(move |sdk_body| {
            wrap_body_with_checksum_validator(
                sdk_body,
                checksum_algorithm,
                precalculated_checksum.clone(),
                Vec::new(),
                1,
            )
        });

        let mut validated_body = Vec::new();
        if let Err(e) = tokio::io::copy(&mut body.into_async_read(), &mut validated_body).await {
            tracing::error!("{}", DisplayErrorContext(&e));
            panic!("checksum validation has failed");
        };
        let body = std::str::from_utf8(&validated_body).unwrap();

        assert_eq!(input_text, body);
    }

    #[test]
    fn test_is_multipart_object_checksum() {
        // Each value below has no part number.
        assert!(!is_part_level_checksum("abcd"));
        assert!(!is_part_level_checksum("abcd="));
        assert!(!is_part_level_checksum("abcd=="));
        assert!(!is_part_level_checksum("1234"));
        assert!(!is_part_level_checksum("1234="));
        assert!(!is_part_level_checksum("1234=="));
        // Each value below has a part number.
        assert!(is_part_level_checksum("abcd-1"));
        assert!(is_part_level_checksum("abcd=-12"));
        assert!(is_part_level_checksum("abcd12-134"));
        assert!(is_part_level_checksum("abcd==-10000"));
        // Each value below is not a checksum, and so not a part-level checksum.
        assert!(!is_part_level_checksum(""));
        assert!(!is_part_level_checksum("Spaces? In my header values?"));
        assert!(!is_part_level_checksum("abcd==-134!#{!#"));
        assert!(!is_part_level_checksum("abcd==-"));
        assert!(!is_part_level_checksum("abcd==--11"));
        assert!(!is_part_level_checksum("abcd==-AA"));
    }

    #[test]
    fn part_level_checksum_detection_works() {
        let a_real_checksum = is_part_level_checksum("C9A5A6878D97B48CC965C1E41859F034-14");
        assert!(a_real_checksum);
        let close_but_not_quite = is_part_level_checksum("a4-");
        assert!(!close_but_not_quite);
        let backwards = is_part_level_checksum("14-C9A5A6878D97B48CC965C1E41859F034");
        assert!(!backwards);
        let double_dash = is_part_level_checksum("C9A5A6878D97B48CC965C1E41859F03-4-14");
        assert!(!double_dash);
    }

    mod producer {
        use super::HELLO_WORLD_CRC32;
        use crate::checksum::response::{
            ResponseChecksumInterceptor, ResponseChecksumInterceptorState,
        };
        use aws_smithy_runtime_api::client::interceptors::context::{Input, InterceptorContext};
        use aws_smithy_runtime_api::client::interceptors::Intercept;
        use aws_smithy_runtime_api::client::retries::RequestAttempts;
        use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
        use aws_smithy_runtime_api::client::unit_of_work::checksums::{
            ChecksumEvent, ChecksumEventKind, ObserveResponseChecksum,
            SharedResponseChecksumObserver,
        };
        use aws_smithy_runtime_api::http::{Response, StatusCode};
        use aws_smithy_types::body::SdkBody;
        use aws_smithy_types::byte_stream::ByteStream;
        use aws_smithy_types::checksum_config::ResponseChecksumValidation;
        use aws_smithy_types::config_bag::{ConfigBag, Layer};
        use std::sync::{Arc, Mutex};

        // GetObject's response algorithms, lowercased as codegen passes them.
        const GET_OBJECT_ALGORITHMS: &[&str] = &[
            "crc64nvme",
            "crc32",
            "crc32c",
            "sha256",
            "sha1",
            "sha512",
            "md5",
            "xxhash64",
            "xxhash3",
            "xxhash128",
        ];

        // Records the events it receives. It stands in for any observer, including one from a
        // second copy of `aws-smithy-observability`.
        #[derive(Clone, Debug, Default)]
        struct Recorder(Arc<Mutex<Vec<(u32, String)>>>);

        impl Recorder {
            fn events(&self) -> Vec<String> {
                let recorded = self.0.lock().unwrap();
                recorded.iter().map(|(_, event)| event.clone()).collect()
            }

            fn attempts(&self) -> Vec<u32> {
                let recorded = self.0.lock().unwrap();
                recorded.iter().map(|(attempt, _)| *attempt).collect()
            }
        }

        impl ObserveResponseChecksum for Recorder {
            fn on_event(&self, event: &ChecksumEvent<'_>) {
                let recorded = match event.kind() {
                    ChecksumEventKind::Validating(data) => {
                        format!("validating {}", data.algorithm())
                    }
                    ChecksumEventKind::NotValidated(data) => {
                        format!("not_validated {:?}", data.reason())
                    }
                    ChecksumEventKind::Matched(data) => format!("matched {}", data.computed()),
                    ChecksumEventKind::Mismatched(data) => {
                        format!("mismatched {} {}", data.expected(), data.computed())
                    }
                    ChecksumEventKind::Errored => "errored".to_string(),
                    ChecksumEventKind::Dropped => "dropped".to_string(),
                    other => format!("unknown {other:?}"),
                };
                self.0.lock().unwrap().push((event.attempt(), recorded));
            }
        }

        // Runs the response hook of the interceptor on a "Hello world" response, and returns the
        // response body. The test registers `observers` the way a capture registers them.
        fn produce(
            status: u16,
            headers: &[(&'static str, &'static str)],
            validation: ResponseChecksumValidation,
            observers: &[&Recorder],
        ) -> SdkBody {
            let interceptor = ResponseChecksumInterceptor {
                response_algorithms: GET_OBJECT_ALGORITHMS
                    .iter()
                    .map(|algorithm| (*algorithm).to_owned())
                    .collect(),
                validation_mode_member: "ChecksumMode".to_owned(),
            };
            let mut layer = Layer::new("test");
            layer.store_put(ResponseChecksumInterceptorState {
                validation_enabled: false,
            });
            layer.store_put(validation);
            layer.store_put(RequestAttempts::new(2));
            let mut cfg = ConfigBag::of_layers(vec![layer]);
            for observer in observers {
                cfg.interceptor_state()
                    .store_append(SharedResponseChecksumObserver::new((*observer).clone()));
            }

            let mut response = Response::new(
                StatusCode::try_from(status).unwrap(),
                SdkBody::from("Hello world"),
            );
            for (name, value) in headers {
                response.headers_mut().insert(*name, *value);
            }
            let mut context = InterceptorContext::new(Input::doesnt_matter());
            context.set_response(response);
            interceptor
                .modify_before_deserialization(
                    &mut (&mut context).into(),
                    &RuntimeComponentsBuilder::for_tests().build().unwrap(),
                    &mut cfg,
                )
                .unwrap();
            context.response_mut().unwrap().take_body()
        }

        const CRC32_HEADER: (&str, &str) = ("x-amz-checksum-crc32", HELLO_WORLD_CRC32);
        const WRONG_CRC32_HEADER: (&str, &str) = ("x-amz-checksum-crc32", "AAAAAA==");

        #[tokio::test]
        async fn every_observer_hears_validating_then_matched() {
            let (first, second) = (Recorder::default(), Recorder::default());
            let body = produce(
                200,
                &[CRC32_HEADER],
                ResponseChecksumValidation::WhenSupported,
                &[&first, &second],
            );
            assert_eq!(first.events(), ["validating crc32"]);

            ByteStream::new(body).collect().await.unwrap();
            for recorder in [first, second] {
                assert_eq!(
                    recorder.events(),
                    [
                        "validating crc32".to_string(),
                        format!("matched {HELLO_WORLD_CRC32}"),
                    ]
                );
                assert_eq!(recorder.attempts(), [2, 2]);
            }
        }

        #[tokio::test]
        async fn a_mismatch_is_reported_with_both_checksums_in_base64() {
            let recorder = Recorder::default();
            let body = produce(
                200,
                &[WRONG_CRC32_HEADER],
                ResponseChecksumValidation::WhenSupported,
                &[&recorder],
            );

            ByteStream::new(body).collect().await.unwrap_err();
            assert_eq!(
                recorder.events(),
                [
                    "validating crc32".to_string(),
                    format!("mismatched AAAAAA== {HELLO_WORLD_CRC32}"),
                ]
            );
        }

        #[test]
        fn a_body_dropped_before_its_end_reports_dropped() {
            let recorder = Recorder::default();
            drop(produce(
                200,
                &[CRC32_HEADER],
                ResponseChecksumValidation::WhenSupported,
                &[&recorder],
            ));
            assert_eq!(recorder.events(), ["validating crc32", "dropped"]);
        }

        #[test]
        fn a_response_that_is_not_validated_reports_why() {
            for (headers, validation, expected) in [
                (
                    &[][..],
                    ResponseChecksumValidation::WhenSupported,
                    "not_validated NoChecksum",
                ),
                (
                    &[("x-amz-checksum-crc32", "i9aeUg==-3")],
                    ResponseChecksumValidation::WhenSupported,
                    "not_validated PartLevelChecksum",
                ),
                (
                    &[("x-amz-checksum-crc32", "not base64!")],
                    ResponseChecksumValidation::WhenSupported,
                    "not_validated InvalidChecksumHeader",
                ),
                // GetObject lists MD5 and the XXHASH algorithms. The SDK computes neither. Parsing
                // "md5" as a `ChecksumAlgorithm` would give CRC32.
                (
                    &[("x-amz-checksum-md5", "AAAAAAAAAAAAAAAAAAAAAA==")],
                    ResponseChecksumValidation::WhenSupported,
                    "not_validated UnsupportedAlgorithm",
                ),
                (
                    &[("x-amz-checksum-xxhash64", "AAAAAAAAAAA=")],
                    ResponseChecksumValidation::WhenSupported,
                    "not_validated UnsupportedAlgorithm",
                ),
                // A header for an algorithm the SDK computes decides, even when the interceptor
                // can't use it.
                (
                    &[
                        ("x-amz-checksum-md5", "AAAAAAAAAAAAAAAAAAAAAA=="),
                        ("x-amz-checksum-crc32", "i9aeUg==-3"),
                    ],
                    ResponseChecksumValidation::WhenSupported,
                    "not_validated PartLevelChecksum",
                ),
                (
                    &[
                        ("x-amz-checksum-md5", "AAAAAAAAAAAAAAAAAAAAAA=="),
                        ("x-amz-checksum-crc32", "not base64!"),
                    ],
                    ResponseChecksumValidation::WhenSupported,
                    "not_validated InvalidChecksumHeader",
                ),
                (
                    &[CRC32_HEADER],
                    ResponseChecksumValidation::WhenRequired,
                    "not_validated Disabled",
                ),
            ] {
                let recorder = Recorder::default();
                drop(produce(200, headers, validation, &[&recorder]));
                assert_eq!(recorder.events(), [expected], "{headers:?}");
            }
        }

        #[tokio::test]
        async fn a_checksum_the_sdk_computes_wins_over_one_it_does_not() {
            let recorder = Recorder::default();
            let body = produce(
                200,
                &[
                    ("x-amz-checksum-md5", "AAAAAAAAAAAAAAAAAAAAAA=="),
                    CRC32_HEADER,
                ],
                ResponseChecksumValidation::WhenSupported,
                &[&recorder],
            );

            ByteStream::new(body).collect().await.unwrap();
            assert_eq!(
                recorder.events(),
                [
                    "validating crc32".to_string(),
                    format!("matched {HELLO_WORLD_CRC32}"),
                ]
            );
        }

        #[tokio::test]
        async fn an_error_response_is_reported_but_never_validated() {
            for status in [404, 503] {
                let recorder = Recorder::default();
                let body = produce(
                    status,
                    &[WRONG_CRC32_HEADER],
                    ResponseChecksumValidation::WhenSupported,
                    &[&recorder],
                );

                // The interceptor must not turn the modeled error into a body error over a wrong
                // checksum.
                ByteStream::new(body)
                    .collect()
                    .await
                    .unwrap_or_else(|e| panic!("{status} was validated: {e}"));
                assert_eq!(
                    recorder.events(),
                    ["not_validated ErrorResponse"],
                    "{status}"
                );
            }
        }

        #[tokio::test]
        async fn without_observers_a_mismatch_still_fails_the_read() {
            let body = produce(
                200,
                &[WRONG_CRC32_HEADER],
                ResponseChecksumValidation::WhenSupported,
                &[],
            );
            ByteStream::new(body).collect().await.unwrap_err();
        }
    }
}
