/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use crate::sdk_feature::AwsSdkFeature;
use aws_credential_types::credential_feature::AwsCredentialFeature;
use aws_smithy_runtime::client::sdk_feature::SmithySdkFeature;

const MAX_COMMA_SEPARATED_METRICS_VALUES_LENGTH: usize = 1024;
const MAX_METRICS_ID_NUMBER: usize = 350;

macro_rules! iterable_enum {
    ($docs:tt, $enum_name:ident, $( $variant:ident ),*) => {
        #[derive(Clone, Debug, Eq, Hash, PartialEq)]
        #[non_exhaustive]
        #[doc = $docs]
        #[allow(missing_docs)] // for variants, not for the Enum itself
        pub enum $enum_name {
            $( $variant ),*
        }

        #[allow(dead_code)]
        impl $enum_name {
            const VARIANTS: &'static [$enum_name] = &[
                $( $enum_name::$variant ),*
            ];

            pub(crate) fn iter() -> impl Iterator<Item = &'static $enum_name> {
                Self::VARIANTS.iter()
            }
        }
    };
}

iterable_enum!(
    "Enumerates human readable identifiers for the features tracked by metrics",
    BusinessMetric,
    ResourceModel,
    Waiter,
    Paginator,
    RetryModeLegacy,
    RetryModeStandard,
    RetryModeAdaptive,
    S3Transfer,
    S3CryptoV1n,
    S3CryptoV2,
    S3ExpressBucket,
    S3AccessGrants,
    GzipRequestCompression,
    ProtocolRpcV2Cbor,
    EndpointOverride,
    AccountIdEndpoint,
    AccountIdModePreferred,
    AccountIdModeDisabled,
    AccountIdModeRequired,
    Sigv4aSigning,
    ResolvedAccountId,
    FlexibleChecksumsReqCrc32,
    FlexibleChecksumsReqCrc32c,
    FlexibleChecksumsReqCrc64,
    FlexibleChecksumsReqSha1,
    FlexibleChecksumsReqSha256,
    FlexibleChecksumsReqWhenSupported,
    FlexibleChecksumsReqWhenRequired,
    FlexibleChecksumsResWhenSupported,
    FlexibleChecksumsResWhenRequired,
    DdbMapper,
    CredentialsCode,
    CredentialsJvmSystemProperties,
    CredentialsEnvVars,
    CredentialsEnvVarsStsWebIdToken,
    CredentialsStsAssumeRole,
    CredentialsStsAssumeRoleSaml,
    CredentialsStsAssumeRoleWebId,
    CredentialsStsFederationToken,
    CredentialsStsSessionToken,
    CredentialsProfile,
    CredentialsProfileSourceProfile,
    CredentialsProfileNamedProvider,
    CredentialsProfileStsWebIdToken,
    CredentialsProfileSso,
    CredentialsSso,
    CredentialsProfileSsoLegacy,
    CredentialsSsoLegacy,
    CredentialsProfileProcess,
    CredentialsProcess,
    CredentialsBoto2ConfigFile,
    CredentialsAwsSdkStore,
    CredentialsHttp,
    CredentialsImds,
    SsoLoginDevice,
    SsoLoginAuth,
    BearerServiceEnvVars,
    ObservabilityTracing,
    ObservabilityMetrics,
    ObservabilityOtelTracing,
    ObservabilityOtelMetrics,
    CredentialsCognito,
    S3TransferUploadDirectory,
    S3TransferDownloadDirectory,
    CliV1ToV2MigrationDebugMode,
    LoginSameDevice,
    LoginCrossDevice,
    CredentialsProfileLogin,
    CredentialsLogin,
    FlexibleChecksumsReqMd5,
    FlexibleChecksumsReqSha512,
    FlexibleChecksumsReqXxhash3,
    FlexibleChecksumsReqXxhash64,
    FlexibleChecksumsReqXxhash128,
    HttpClientAuto,
    HttpClientExplicitInstance,
    HttpClientExplicitFactory,
    SsoLoginVanityUrl,
    AgenticCallerClaudeCode,
    AgenticCallerGeminiCli,
    AgenticCallerCodex,
    AgenticCallerKiro,
    AgenticCallerOpenCode,
    AgenticCallerAntigravity,
    AgenticCallerAmp,
    AgenticCallerPi,
    AgenticCallerCopilotCli,
    AgenticCallerCursor,
    S3CustomPartSize,
    S3CustomThroughput,
    S3CustomMemoryLimit,
    S3OnEc2,
    S3FilePath,
    DynamodbMapperV2,
    S3TransferClassicExplicit,
    S3TransferCrtExplicit,
    S3TransferClassicAuto,
    S3TransferCrtAuto,
    S3RegionRedirect
);

// Metric IDs have at most two digits, which covers this many metrics.
const _: () = assert!(BusinessMetric::VARIANTS.len() <= MAX_METRICS_ID_NUMBER);

/// The digits of business metric IDs, in order.
const METRIC_ID_DIGITS: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+-";

impl BusinessMetric {
    /// The position of this metric in the enum, which determines its ID.
    fn index(&self) -> usize {
        self.clone() as usize
    }
}

/// Appends the ID of the metric at `index` to `out`.
///
/// IDs count in base 64 with the digits of [`METRIC_ID_DIGITS`]: the first 64 metrics have the
/// one-digit IDs `A` to `-`, and the next ones the two-digit IDs `AA`, `AB`, and so on.
fn push_metric_id(index: usize, out: &mut String) {
    let digits = METRIC_ID_DIGITS.len();
    if index >= digits {
        out.push(char::from(METRIC_ID_DIGITS[index / digits - 1]));
    }
    out.push(char::from(METRIC_ID_DIGITS[index % digits]));
}

pub(crate) trait ProvideBusinessMetric {
    fn provide_business_metric(&self) -> Option<BusinessMetric>;
}

impl ProvideBusinessMetric for SmithySdkFeature {
    fn provide_business_metric(&self) -> Option<BusinessMetric> {
        use SmithySdkFeature::*;
        match self {
            Waiter => Some(BusinessMetric::Waiter),
            Paginator => Some(BusinessMetric::Paginator),
            GzipRequestCompression => Some(BusinessMetric::GzipRequestCompression),
            ProtocolRpcV2Cbor => Some(BusinessMetric::ProtocolRpcV2Cbor),
            RetryModeStandard => Some(BusinessMetric::RetryModeStandard),
            RetryModeAdaptive => Some(BusinessMetric::RetryModeAdaptive),
            FlexibleChecksumsReqCrc32 => Some(BusinessMetric::FlexibleChecksumsReqCrc32),
            FlexibleChecksumsReqCrc32c => Some(BusinessMetric::FlexibleChecksumsReqCrc32c),
            FlexibleChecksumsReqCrc64 => Some(BusinessMetric::FlexibleChecksumsReqCrc64),
            FlexibleChecksumsReqSha1 => Some(BusinessMetric::FlexibleChecksumsReqSha1),
            FlexibleChecksumsReqSha256 => Some(BusinessMetric::FlexibleChecksumsReqSha256),
            FlexibleChecksumsReqWhenSupported => {
                Some(BusinessMetric::FlexibleChecksumsReqWhenSupported)
            }
            FlexibleChecksumsReqWhenRequired => {
                Some(BusinessMetric::FlexibleChecksumsReqWhenRequired)
            }
            FlexibleChecksumsResWhenSupported => {
                Some(BusinessMetric::FlexibleChecksumsResWhenSupported)
            }
            FlexibleChecksumsResWhenRequired => {
                Some(BusinessMetric::FlexibleChecksumsResWhenRequired)
            }
            ObservabilityOtelMetrics => Some(BusinessMetric::ObservabilityOtelMetrics),
            otherwise => {
                // This may occur if a customer upgrades only the `aws-smithy-runtime-api` crate
                // while continuing to use an outdated version of an SDK crate or the `aws-runtime`
                // crate.
                tracing::warn!(
                    "Attempted to provide `BusinessMetric` for `{otherwise:?}`, which is not recognized in the current version of the `aws-runtime` crate. \
                    Consider upgrading to the latest version to ensure that all tracked features are properly reported in your metrics."
                );
                None
            }
        }
    }
}

impl ProvideBusinessMetric for AwsSdkFeature {
    fn provide_business_metric(&self) -> Option<BusinessMetric> {
        use AwsSdkFeature::*;
        match self {
            AccountIdModePreferred => Some(BusinessMetric::AccountIdModePreferred),
            AccountIdModeDisabled => Some(BusinessMetric::AccountIdModeDisabled),
            AccountIdModeRequired => Some(BusinessMetric::AccountIdModeRequired),
            S3Transfer => Some(BusinessMetric::S3Transfer),
            SsoLoginDevice => Some(BusinessMetric::SsoLoginDevice),
            SsoLoginAuth => Some(BusinessMetric::SsoLoginAuth),
            EndpointOverride => Some(BusinessMetric::EndpointOverride),
            S3TransferUploadDirectory => Some(BusinessMetric::S3TransferUploadDirectory),
            S3TransferDownloadDirectory => Some(BusinessMetric::S3TransferDownloadDirectory),
            S3CustomPartSize => Some(BusinessMetric::S3CustomPartSize),
            S3CustomThroughput => Some(BusinessMetric::S3CustomThroughput),
            S3CustomMemoryLimit => Some(BusinessMetric::S3CustomMemoryLimit),
            S3OnEc2 => Some(BusinessMetric::S3OnEc2),
            S3FilePath => Some(BusinessMetric::S3FilePath),
        }
    }
}

impl ProvideBusinessMetric for AwsCredentialFeature {
    fn provide_business_metric(&self) -> Option<BusinessMetric> {
        use AwsCredentialFeature::*;
        match self {
            ResolvedAccountId => Some(BusinessMetric::ResolvedAccountId),
            CredentialsCode => Some(BusinessMetric::CredentialsCode),
            CredentialsEnvVars => Some(BusinessMetric::CredentialsEnvVars),
            CredentialsEnvVarsStsWebIdToken => {
                Some(BusinessMetric::CredentialsEnvVarsStsWebIdToken)
            }
            CredentialsStsAssumeRole => Some(BusinessMetric::CredentialsStsAssumeRole),
            CredentialsStsAssumeRoleSaml => Some(BusinessMetric::CredentialsStsAssumeRoleSaml),
            CredentialsStsAssumeRoleWebId => Some(BusinessMetric::CredentialsStsAssumeRoleWebId),
            CredentialsStsFederationToken => Some(BusinessMetric::CredentialsStsFederationToken),
            CredentialsStsSessionToken => Some(BusinessMetric::CredentialsStsSessionToken),
            CredentialsProfile => Some(BusinessMetric::CredentialsProfile),
            CredentialsProfileSourceProfile => {
                Some(BusinessMetric::CredentialsProfileSourceProfile)
            }
            CredentialsProfileNamedProvider => {
                Some(BusinessMetric::CredentialsProfileNamedProvider)
            }
            CredentialsProfileStsWebIdToken => {
                Some(BusinessMetric::CredentialsProfileStsWebIdToken)
            }
            CredentialsProfileSso => Some(BusinessMetric::CredentialsProfileSso),
            CredentialsSso => Some(BusinessMetric::CredentialsSso),
            CredentialsProfileProcess => Some(BusinessMetric::CredentialsProfileProcess),
            CredentialsProcess => Some(BusinessMetric::CredentialsProcess),
            CredentialsHttp => Some(BusinessMetric::CredentialsHttp),
            CredentialsImds => Some(BusinessMetric::CredentialsImds),
            BearerServiceEnvVars => Some(BusinessMetric::BearerServiceEnvVars),
            S3ExpressBucket => Some(BusinessMetric::S3ExpressBucket),
            CredentialsProfileLogin => Some(BusinessMetric::CredentialsProfileLogin),
            CredentialsLogin => Some(BusinessMetric::CredentialsLogin),
            otherwise => {
                // This may occur if a customer upgrades only the `aws-smithy-runtime-api` crate
                // while continuing to use an outdated version of an SDK crate or the `aws-credential-types`
                // crate.
                tracing::warn!(
                    "Attempted to provide `BusinessMetric` for `{otherwise:?}`, which is not recognized in the current version of the `aws-runtime` crate. \
                    Consider upgrading to the latest version to ensure that all tracked features are properly reported in your metrics."
                );
                None
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct BusinessMetrics(Vec<BusinessMetric>);

impl BusinessMetrics {
    pub(super) fn push(&mut self, metric: BusinessMetric) {
        self.0.push(metric);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The business metrics that a single request adds to its user agent.
///
/// They are deduplicated and kept in the order they were added. This lives on the stack, so
/// collecting them doesn't allocate.
pub(super) struct RequestMetrics {
    /// One bit per metric, set once the metric is added.
    added: [u64; BusinessMetric::VARIANTS.len().div_ceil(64)],
    /// The indices of the added metrics, in order. Each metric is added at most once, so this
    /// can hold all of them.
    order: [u16; BusinessMetric::VARIANTS.len()],
    len: usize,
}

// Every metric's index fits in a `u16` of `RequestMetrics::order`.
const _: () = assert!(BusinessMetric::VARIANTS.len() <= u16::MAX as usize);

impl RequestMetrics {
    pub(super) fn new() -> Self {
        Self {
            added: [0; BusinessMetric::VARIANTS.len().div_ceil(64)],
            order: [0; BusinessMetric::VARIANTS.len()],
            len: 0,
        }
    }

    /// Adds `metric`, unless it was already added.
    pub(super) fn add(&mut self, metric: &BusinessMetric) {
        let index = metric.index();
        let (word, bit) = (index / 64, 1 << (index % 64));
        if self.added[word] & bit == 0 {
            self.added[word] |= bit;
            // `len` is below `order.len()` because each metric is added once, and the cast is
            // lossless because of the assertion after `RequestMetrics`.
            self.order[self.len] = index as u16;
            self.len += 1;
        }
    }

    /// The number of metrics added so far.
    pub(super) fn len(&self) -> usize {
        self.len
    }

    /// Reverses the order of the metrics added after the first `start`.
    pub(super) fn reverse_from(&mut self, start: usize) {
        self.order[start..self.len].reverse();
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.order[..self.len]
            .iter()
            .map(|&index| usize::from(index))
    }
}

/// Appends the `m/` section of the user agent to `out`: the metrics in `metrics`, then those in
/// `request_metrics`. Does nothing when both are empty.
pub(super) fn write_business_metrics(
    metrics: &BusinessMetrics,
    request_metrics: Option<&RequestMetrics>,
    out: &mut String,
) {
    if metrics.is_empty() && request_metrics.is_none_or(RequestMetrics::is_empty) {
        return;
    }
    // business-metrics = "m/" metric_id *(comma metric_id)
    out.push_str("m/");
    let start = out.len();
    let indices = metrics.0.iter().map(BusinessMetric::index);
    let indices = indices.chain(
        request_metrics
            .into_iter()
            .flat_map(RequestMetrics::indices),
    );
    for (i, index) in indices.enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_metric_id(index, out);
    }
    let kept =
        drop_unfinished_metrics_to_fit(&out[start..], MAX_COMMA_SEPARATED_METRICS_VALUES_LENGTH)
            .len();
    out.truncate(start + kept);
}

fn drop_unfinished_metrics_to_fit(csv: &str, max_len: usize) -> &str {
    if csv.len() <= max_len {
        csv
    } else {
        let truncated = &csv[..max_len];
        match truncated.rfind(',') {
            Some(pos) => &truncated[..pos],
            None => truncated,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::sdk_feature::AwsSdkFeature;
    use crate::user_agent::metrics::ProvideBusinessMetric;
    use crate::user_agent::metrics::{
        drop_unfinished_metrics_to_fit, push_metric_id, write_business_metrics, BusinessMetrics,
        RequestMetrics, MAX_METRICS_ID_NUMBER,
    };
    use crate::user_agent::BusinessMetric;
    use convert_case::{Boundary, Case, Casing};
    use std::collections::HashMap;
    use std::fmt::{Display, Formatter};

    fn id_of_index(index: usize) -> String {
        let mut id = String::new();
        push_metric_id(index, &mut id);
        id
    }

    fn id(metric: &BusinessMetric) -> String {
        id_of_index(metric.index())
    }

    impl Display for BusinessMetric {
        fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
            f.write_str(
                &format!("{:?}", self)
                    .as_str()
                    .from_case(Case::Pascal)
                    .with_boundaries(&[Boundary::DigitUpper, Boundary::LowerUpper])
                    .to_case(Case::ScreamingSnake),
            )
        }
    }

    #[test]
    fn feature_id_to_metric_value() {
        const EXPECTED: &str = include_str!("test_data/feature_id_to_metric_value.json");

        let expected: HashMap<&str, &str> = serde_json::from_str(EXPECTED).unwrap();
        assert_eq!(expected.len(), BusinessMetric::iter().count());

        for feature_id in BusinessMetric::iter() {
            let metric_value = id(feature_id);
            let expected = expected.get(format!("{feature_id}").as_str());
            assert_eq!(
                *expected.unwrap_or_else(|| panic!("Expected {feature_id} to have value `{metric_value}` but it was `{expected:?}` instead.")),
                metric_value,
            );
        }
    }

    #[test]
    fn s3_transfer_manager_metrics_encoding() {
        for (feature, id) in [
            (AwsSdkFeature::S3TransferUploadDirectory, "9"),
            (AwsSdkFeature::S3TransferDownloadDirectory, "+"),
            (AwsSdkFeature::S3CustomPartSize, "AX"),
            (AwsSdkFeature::S3CustomThroughput, "AY"),
            (AwsSdkFeature::S3CustomMemoryLimit, "AZ"),
            (AwsSdkFeature::S3OnEc2, "Aa"),
            (AwsSdkFeature::S3FilePath, "Ab"),
        ] {
            let metric = feature.provide_business_metric().unwrap();
            assert_eq!(id, self::id(&metric));
        }
    }

    #[test]
    fn test_base64_iter() {
        // 350 is the max number of metric IDs we support for now
        let ids: Vec<String> = (0..MAX_METRICS_ID_NUMBER).map(id_of_index).collect();
        assert_eq!("A", ids[0]);
        assert_eq!("Z", ids[25]);
        assert_eq!("a", ids[26]);
        assert_eq!("z", ids[51]);
        assert_eq!("0", ids[52]);
        assert_eq!("9", ids[61]);
        assert_eq!("+", ids[62]);
        assert_eq!("-", ids[63]);
        assert_eq!("AA", ids[64]);
        assert_eq!("AB", ids[65]);
        assert_eq!("A-", ids[127]);
        assert_eq!("BA", ids[128]);
        assert_eq!("Ed", ids[349]);
    }

    #[test]
    fn test_drop_unfinished_metrics_to_fit() {
        let csv = "A,10BC,E";
        assert_eq!("A", drop_unfinished_metrics_to_fit(csv, 5));

        let csv = "A10B,CE";
        assert_eq!("A10B", drop_unfinished_metrics_to_fit(csv, 5));

        let csv = "A10BC,E";
        assert_eq!("A10BC", drop_unfinished_metrics_to_fit(csv, 5));

        let csv = "A10BCE";
        assert_eq!("A10BC", drop_unfinished_metrics_to_fit(csv, 5));

        let csv = "A";
        assert_eq!("A", drop_unfinished_metrics_to_fit(csv, 5));

        let csv = "A,B";
        assert_eq!("A,B", drop_unfinished_metrics_to_fit(csv, 5));
    }

    #[test]
    fn request_metrics_dedup_and_order() {
        let mut metrics = RequestMetrics::new();
        for metric in [
            BusinessMetric::Waiter,
            BusinessMetric::Paginator,
            BusinessMetric::Waiter,
        ] {
            metrics.add(&metric);
        }
        let start = metrics.len();
        for metric in [
            BusinessMetric::CredentialsCode,
            BusinessMetric::Paginator,
            BusinessMetric::CredentialsEnvVars,
            BusinessMetric::CredentialsCode,
        ] {
            metrics.add(&metric);
        }
        metrics.reverse_from(start);
        let expected: Vec<usize> = [
            BusinessMetric::Waiter,
            BusinessMetric::Paginator,
            BusinessMetric::CredentialsEnvVars,
            BusinessMetric::CredentialsCode,
        ]
        .iter()
        .map(BusinessMetric::index)
        .collect();
        assert_eq!(expected, metrics.indices().collect::<Vec<_>>());

        // Every metric fits.
        let mut metrics = RequestMetrics::new();
        for metric in BusinessMetric::iter().chain(BusinessMetric::iter()) {
            metrics.add(metric);
        }
        assert_eq!(BusinessMetric::iter().count(), metrics.len());
    }

    #[test]
    fn write_business_metrics_matches_joined_ids() {
        let all: Vec<BusinessMetric> = BusinessMetric::iter().cloned().collect();
        for n in 0..=700 {
            let mut metrics = BusinessMetrics::default();
            for k in 0..n {
                metrics.push(all[(k * 7 + n) % all.len()].clone());
            }
            let mut request_metrics = RequestMetrics::new();
            request_metrics.add(&BusinessMetric::Waiter);
            for request_metrics in [None, Some(&request_metrics)] {
                let ids: Vec<String> = metrics
                    .0
                    .iter()
                    .map(id)
                    .chain(
                        request_metrics
                            .into_iter()
                            .flat_map(|m| m.indices().map(id_of_index)),
                    )
                    .collect();
                let csv = ids.join(",");
                let expected = if csv.is_empty() {
                    String::new()
                } else {
                    format!("m/{}", drop_unfinished_metrics_to_fit(&csv, 1024))
                };
                let mut out = String::from("prefix ");
                write_business_metrics(&metrics, request_metrics, &mut out);
                assert_eq!(format!("prefix {expected}"), out, "{n} metrics");
            }
        }
    }
}
