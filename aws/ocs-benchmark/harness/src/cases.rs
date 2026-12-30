/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Select and run cases from the five generated clients.

use aws_types::SdkConfig;

use crate::measure::{Measurement, Settings};
use crate::target::Target;
use crate::BoxError;

/// The 71 cases every AWS SDK reports, in reporting order.
const CANONICAL: &str = include_str!("../canonical-benchmarks.txt");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Protocol {
    AwsJson10,
    RpcV2Cbor,
    AwsQuery,
    RestJson1,
    RestXml,
}

impl Protocol {
    pub const ALL: [Protocol; 5] = [
        Protocol::AwsJson10,
        Protocol::RpcV2Cbor,
        Protocol::AwsQuery,
        Protocol::RestJson1,
        Protocol::RestXml,
    ];

    pub fn id_prefix(self) -> &'static str {
        match self {
            Protocol::AwsJson10 => "awsJson1_0",
            Protocol::RpcV2Cbor => "rpcv2Cbor",
            Protocol::AwsQuery => "awsQuery",
            Protocol::RestJson1 => "restJson1",
            Protocol::RestXml => "restXml",
        }
    }

    pub fn summary_name(self) -> &'static str {
        match self {
            Protocol::AwsJson10 => "AwsJson10",
            Protocol::RpcV2Cbor => "RpcV2Cbor",
            Protocol::AwsQuery => "AwsQuery",
            Protocol::RestJson1 => "RestJson1",
            Protocol::RestXml => "RestXml",
        }
    }

    pub fn parse(name: &str) -> Result<Self, String> {
        Protocol::ALL
            .into_iter()
            .find(|protocol| {
                protocol.id_prefix().eq_ignore_ascii_case(name)
                    || protocol.summary_name().eq_ignore_ascii_case(name)
            })
            .ok_or_else(|| {
                let names: Vec<_> = Protocol::ALL
                    .iter()
                    .map(|protocol| protocol.id_prefix())
                    .collect();
                format!(
                    "unknown protocol '{name}'; expected one of: {}",
                    names.join(", ")
                )
            })
    }

    fn cases(self) -> Vec<CaseMeta> {
        match self {
            Protocol::AwsJson10 => aws_json_1_0::cases(),
            Protocol::RpcV2Cbor => rpc_v2_cbor::cases(),
            Protocol::AwsQuery => aws_query::cases(),
            Protocol::RestJson1 => rest_json_1::cases(),
            Protocol::RestXml => rest_xml::cases(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    Request,
    Response,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Request => "request",
            Source::Response => "response",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CaseMeta {
    pub id: &'static str,
    pub protocol: Protocol,
    pub operation: &'static str,
    pub source: Source,
    pub fingerprint: &'static str,
    pub response_status: u16,
    pub response_headers: &'static [(&'static str, &'static str)],
    pub response_body: &'static [u8],
}

pub fn canonical_ids() -> Vec<&'static str> {
    CANONICAL
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

/// Return canonical cases in report order, followed by other cases in ID order.
///
/// Return an error if the model does not contain a canonical case.
pub fn all_cases() -> Result<Vec<CaseMeta>, String> {
    let mut generated: Vec<CaseMeta> = Protocol::ALL
        .into_iter()
        .flat_map(Protocol::cases)
        .collect();
    let mut ordered = Vec::with_capacity(generated.len());
    for id in canonical_ids() {
        let index = generated
            .iter()
            .position(|case| case.id == id)
            .ok_or_else(|| {
                format!("canonical benchmark '{id}' is not a serde-benchmark case of the model")
            })?;
        ordered.push(generated.swap_remove(index));
    }
    generated.sort_by_key(|case| case.id);
    ordered.extend(generated);
    Ok(ordered)
}

/// Select canonical cases by default, then apply the protocol and ID filters.
pub fn select(
    cases: Vec<CaseMeta>,
    all_model_cases: bool,
    protocols: &[Protocol],
    filters: &[String],
) -> Vec<CaseMeta> {
    let canonical = canonical_ids();
    let filters: Vec<String> = filters
        .iter()
        .map(|filter| filter.to_ascii_lowercase())
        .collect();
    cases
        .into_iter()
        .filter(|case| all_model_cases || canonical.contains(&case.id))
        .filter(|case| protocols.is_empty() || protocols.contains(&case.protocol))
        .filter(|case| {
            let id = case.id.to_ascii_lowercase();
            filters.is_empty() || filters.iter().any(|filter| id.contains(filter))
        })
        .collect()
}

pub struct RunContext {
    pub target: Target,
    pub settings: Settings,
    pub telemetry: crate::telemetry::Telemetry,
}

pub struct Clients {
    aws_json_1_0: ocs_aws_json_1_0::Client,
    rpc_v2_cbor: ocs_rpc_v2_cbor::Client,
    aws_query: ocs_aws_query::Client,
    rest_json_1: ocs_rest_json_1::Client,
    rest_xml: ocs_rest_xml::Client,
}

impl Clients {
    pub fn new(config: &SdkConfig) -> Self {
        Self {
            aws_json_1_0: ocs_aws_json_1_0::Client::new(config),
            rpc_v2_cbor: ocs_rpc_v2_cbor::Client::new(config),
            aws_query: ocs_aws_query::Client::new(config),
            rest_json_1: ocs_rest_json_1::Client::new(config),
            rest_xml: ocs_rest_xml::Client::new(config),
        }
    }

    pub async fn run(
        &self,
        context: &RunContext,
        case: &CaseMeta,
    ) -> Result<Measurement, BoxError> {
        let outcome = match case.protocol {
            Protocol::AwsJson10 => aws_json_1_0::run(&self.aws_json_1_0, context, case).await,
            Protocol::RpcV2Cbor => rpc_v2_cbor::run(&self.rpc_v2_cbor, context, case).await,
            Protocol::AwsQuery => aws_query::run(&self.aws_query, context, case).await,
            Protocol::RestJson1 => rest_json_1::run(&self.rest_json_1, context, case).await,
            Protocol::RestXml => rest_xml::run(&self.rest_xml, context, case).await,
        };
        outcome.unwrap_or_else(|| {
            Err(format!(
                "the {} client has no case '{}'",
                case.protocol.id_prefix(),
                case.id
            )
            .into())
        })
    }
}

async fn measure_case<F, Fut>(
    context: &RunContext,
    case: &CaseMeta,
    mut prepare: F,
) -> Result<Measurement, BoxError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), BoxError>> + Send + 'static,
{
    context.target.respond_with(case)?;
    // Check request framing and deserialization before the warmup. Later calls repeat the output checks.
    prepare().await?;
    context.target.check_first_request()?;

    let span = context.telemetry.case(case.id);
    crate::measure::run(&context.settings, prepare, || span.measuring()).await
}

// Each generated crate defines distinct `Case` and `Visitor` traits.
macro_rules! protocol_client {
    ($module:ident, $krate:ident, $protocol:expr) => {
        mod $module {
            use super::{measure_case, CaseMeta, RunContext, Source};
            use crate::measure::Measurement;
            use crate::BoxError;
            use $krate::ocs_benchmark as generated;

            pub(super) fn cases() -> Vec<CaseMeta> {
                generated::CASES
                    .iter()
                    .map(|info| CaseMeta {
                        id: info.id,
                        protocol: $protocol,
                        operation: info.operation,
                        source: match info.source {
                            generated::Source::Request => Source::Request,
                            generated::Source::Response => Source::Response,
                        },
                        fingerprint: info.fingerprint,
                        response_status: info.response_status,
                        response_headers: info.response_headers,
                        response_body: info.response_body,
                    })
                    .collect()
            }

            struct Measure<'a> {
                client: &'a $krate::Client,
                context: &'a RunContext,
                case: &'a CaseMeta,
            }

            impl generated::Visitor for Measure<'_> {
                type Output = Result<Measurement, BoxError>;

                async fn visit<C: generated::Case>(&mut self) -> Self::Output {
                    let client = self.client;
                    measure_case(self.context, self.case, || C::prepare(client)).await
                }
            }

            pub(super) async fn run(
                client: &$krate::Client,
                context: &RunContext,
                case: &CaseMeta,
            ) -> Option<Result<Measurement, BoxError>> {
                generated::visit_case(
                    case.id,
                    &mut Measure {
                        client,
                        context,
                        case,
                    },
                )
                .await
            }
        }
    };
}

protocol_client!(aws_json_1_0, ocs_aws_json_1_0, super::Protocol::AwsJson10);
protocol_client!(rpc_v2_cbor, ocs_rpc_v2_cbor, super::Protocol::RpcV2Cbor);
protocol_client!(aws_query, ocs_aws_query, super::Protocol::AwsQuery);
protocol_client!(rest_json_1, ocs_rest_json_1, super::Protocol::RestJson1);
protocol_client!(rest_xml, ocs_rest_xml, super::Protocol::RestXml);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_has_every_canonical_case() {
        let cases = all_cases().unwrap();
        let canonical = canonical_ids();
        assert_eq!(canonical.len(), 71);
        let ids: Vec<_> = cases.iter().map(|case| case.id).collect();
        assert_eq!(&ids[..71], &canonical[..]);
        for (protocol, count) in [
            (Protocol::AwsJson10, 22),
            (Protocol::RpcV2Cbor, 19),
            (Protocol::AwsQuery, 10),
            (Protocol::RestJson1, 10),
            (Protocol::RestXml, 10),
        ] {
            let selected = select(cases.clone(), false, &[protocol], &[]);
            assert_eq!(selected.len(), count, "{protocol:?}");
            assert!(selected
                .iter()
                .all(|case| case.id.starts_with(protocol.id_prefix())));
        }
    }

    #[test]
    fn every_response_declares_the_length_of_its_body() {
        for case in all_cases().unwrap() {
            let declared = case
                .response_headers
                .iter()
                .find(|(name, _)| *name == "content-length")
                .map(|(_, value)| value.parse::<usize>().unwrap());
            assert_eq!(declared, Some(case.response_body.len()), "{}", case.id);
        }
    }

    #[test]
    fn selection_narrows_by_protocol_and_filter() {
        let cases = all_cases().unwrap();
        assert_eq!(select(cases.clone(), false, &[], &[]).len(), 71);
        assert!(select(cases.clone(), true, &[], &[]).len() > 71);
        let selected = select(
            cases.clone(),
            false,
            &[Protocol::RestXml],
            &["getobject".into()],
        );
        let ids: Vec<_> = selected.iter().map(|case| case.id).collect();
        assert_eq!(
            ids,
            [
                "restXml_GetObject_S",
                "restXml_GetObject_M",
                "restXml_GetObject_L"
            ]
        );
        assert!(select(cases, false, &[], &["no-such-case".into()]).is_empty());
    }

    #[test]
    fn protocols_parse_by_either_name() {
        assert_eq!(Protocol::parse("rpcv2cbor"), Ok(Protocol::RpcV2Cbor));
        assert_eq!(Protocol::parse("AwsJson10"), Ok(Protocol::AwsJson10));
        assert!(Protocol::parse("soap").is_err());
    }
}
