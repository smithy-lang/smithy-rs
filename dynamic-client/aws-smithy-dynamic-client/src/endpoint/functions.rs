/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// The functions the endpoint rules can call, mapped to `endpoint_lib`, as codegen's `StdLib.kt`
// maps them for generated resolvers.

use super::value::RuleValue;
use crate::endpoint_lib::diagnostic::DiagnosticCollector;
#[cfg(feature = "aws")]
use crate::endpoint_lib::{arn, partition, s3};
use crate::endpoint_lib::{host, parse_url, split, substring, uri_encode};
use std::borrow::Cow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Function {
    BooleanEquals,
    StringEquals,
    IsSet,
    Not,
    Coalesce,
    Ite,
    IsValidHostLabel,
    ParseUrl,
    Substring,
    UriEncode,
    Split,
    #[cfg(feature = "aws")]
    Partition,
    #[cfg(feature = "aws")]
    ParseArn,
    #[cfg(feature = "aws")]
    IsVirtualHostableS3Bucket,
}

impl Function {
    // Returns the function with the rules name `name`, or `None` when the client lacks it.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "booleanEquals" => Self::BooleanEquals,
            "stringEquals" => Self::StringEquals,
            "isSet" => Self::IsSet,
            "not" => Self::Not,
            "coalesce" => Self::Coalesce,
            "ite" => Self::Ite,
            "isValidHostLabel" => Self::IsValidHostLabel,
            "parseURL" => Self::ParseUrl,
            "substring" => Self::Substring,
            "uriEncode" => Self::UriEncode,
            "split" => Self::Split,
            #[cfg(feature = "aws")]
            "aws.partition" => Self::Partition,
            #[cfg(feature = "aws")]
            "aws.parseArn" => Self::ParseArn,
            #[cfg(feature = "aws")]
            "aws.isVirtualHostableS3Bucket" => Self::IsVirtualHostableS3Bucket,
            _ => return None,
        })
    }

    // Calls the function. `argument(i)` evaluates the `i`th argument, and `count` is the number
    // of arguments. Returns `None` when an argument the function needs is unset or has the wrong
    // type, as a generated resolver's `Option` arguments do. `coalesce` and `ite` return an
    // argument as it is, so a borrowed argument stays borrowed.
    pub(crate) fn call<'s>(
        self,
        count: usize,
        argument: &dyn Fn(usize) -> Option<Cow<'s, RuleValue>>,
    ) -> Option<Cow<'s, RuleValue>> {
        let boolean = |index: usize| argument(index).and_then(|value| value.as_bool());
        let mut diagnostics = DiagnosticCollector::new();
        Some(Cow::Owned(match self {
            Function::BooleanEquals => RuleValue::Bool(boolean(0)? == boolean(1)?),
            Function::StringEquals => {
                let (left, right) = (argument(0)?, argument(1)?);
                RuleValue::Bool(left.as_str()? == right.as_str()?)
            }
            Function::IsSet => RuleValue::Bool(argument(0).is_some()),
            Function::Not => RuleValue::Bool(!boolean(0)?),
            Function::Coalesce => return (0..count).find_map(argument),
            Function::Ite => {
                return if boolean(0)? {
                    argument(1)
                } else {
                    argument(2)
                }
            }
            Function::IsValidHostLabel => RuleValue::Bool(host::is_valid_host_label(
                argument(0)?.as_str()?,
                boolean(1)?,
                &mut diagnostics,
            )),
            Function::ParseUrl => {
                let input = argument(0)?;
                let url = parse_url::parse_url(input.as_str()?, &mut diagnostics)?;
                record([
                    ("scheme", RuleValue::String(url.scheme().to_owned().into())),
                    (
                        "authority",
                        RuleValue::String(url.authority().to_owned().into()),
                    ),
                    ("path", RuleValue::String(url.path().to_owned().into())),
                    (
                        "normalizedPath",
                        RuleValue::String(url.normalized_path().to_owned().into()),
                    ),
                    ("isIp", RuleValue::Bool(url.is_ip())),
                ])
            }
            Function::Substring => {
                let input = argument(0)?;
                let start = argument(1)?.as_usize()?;
                let stop = argument(2)?.as_usize()?;
                let found = substring::substring(
                    input.as_str()?,
                    start,
                    stop,
                    boolean(3)?,
                    &mut diagnostics,
                )?;
                RuleValue::String(found.to_owned().into())
            }
            Function::UriEncode => RuleValue::String(
                uri_encode::uri_encode(argument(0)?.as_str()?, &mut diagnostics)
                    .into_owned()
                    .into(),
            ),
            Function::Split => {
                let (input, delimiter) = (argument(0)?, argument(1)?);
                let limit = argument(2)?.as_usize()?;
                let parts = split::split(
                    input.as_str()?,
                    delimiter.as_str()?,
                    limit,
                    &mut diagnostics,
                );
                RuleValue::Array(
                    parts
                        .into_iter()
                        .map(|part| RuleValue::String(part.to_owned().into()))
                        .collect(),
                )
            }
            #[cfg(feature = "aws")]
            Function::Partition => {
                let region = argument(0)?;
                let found = partitions().resolve_partition(region.as_str()?, &mut diagnostics)?;
                record([
                    ("name", RuleValue::String(Cow::Borrowed(found.name()))),
                    (
                        "dnsSuffix",
                        RuleValue::String(Cow::Borrowed(found.dns_suffix())),
                    ),
                    (
                        "dualStackDnsSuffix",
                        RuleValue::String(Cow::Borrowed(found.dual_stack_dns_suffix())),
                    ),
                    ("supportsFIPS", RuleValue::Bool(found.supports_fips())),
                    (
                        "supportsDualStack",
                        RuleValue::Bool(found.supports_dual_stack()),
                    ),
                    (
                        "implicitGlobalRegion",
                        RuleValue::String(Cow::Borrowed(found.implicit_global_region())),
                    ),
                ])
            }
            #[cfg(feature = "aws")]
            Function::ParseArn => {
                let input = argument(0)?;
                let parsed = arn::parse_arn(input.as_str()?, &mut diagnostics)?;
                let resource_id = parsed.resource_id().iter();
                record([
                    (
                        "partition",
                        RuleValue::String(parsed.partition().to_owned().into()),
                    ),
                    (
                        "service",
                        RuleValue::String(parsed.service().to_owned().into()),
                    ),
                    (
                        "region",
                        RuleValue::String(parsed.region().to_owned().into()),
                    ),
                    (
                        "accountId",
                        RuleValue::String(parsed.account_id().to_owned().into()),
                    ),
                    (
                        "resourceId",
                        RuleValue::Array(
                            resource_id
                                .map(|id| RuleValue::String((*id).to_owned().into()))
                                .collect(),
                        ),
                    ),
                ])
            }
            #[cfg(feature = "aws")]
            Function::IsVirtualHostableS3Bucket => {
                RuleValue::Bool(s3::is_virtual_hostable_s3_bucket(
                    argument(0)?.as_str()?,
                    boolean(1)?,
                    &mut diagnostics,
                ))
            }
        }))
    }
}

fn record<const N: usize>(fields: [(&'static str, RuleValue); N]) -> RuleValue {
    RuleValue::Record(
        fields
            .into_iter()
            .map(|(name, value)| (Cow::Borrowed(name), value))
            .collect(),
    )
}

// The partitions of `aws.partition`, read once from the crate's copy of the AWS SDK partitions
// file. The copy is in the crate, so a published crate has it.
#[cfg(feature = "aws")]
fn partitions() -> &'static partition::PartitionResolver {
    static PARTITIONS: std::sync::LazyLock<partition::PartitionResolver> =
        std::sync::LazyLock::new(|| {
            partition::PartitionResolver::new_from_json(include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/data/partitions.json"
            )))
            .expect("the embedded partitions file is valid")
        });
    &PARTITIONS
}

#[cfg(test)]
mod tests {
    use super::Function;
    use crate::endpoint::value::RuleValue;
    use std::borrow::Cow;

    fn call(function: Function, arguments: Vec<Option<RuleValue>>) -> Option<RuleValue> {
        function
            .call(arguments.len(), &|index| {
                arguments
                    .get(index)
                    .and_then(Option::as_ref)
                    .map(Cow::Borrowed)
            })
            .map(Cow::into_owned)
    }

    fn string(value: &str) -> Option<RuleValue> {
        Some(RuleValue::String(value.to_owned().into()))
    }

    #[test]
    fn an_unset_argument_gives_no_value() {
        assert_eq!(None, call(Function::StringEquals, vec![None, string("a")]));
        assert_eq!(None, call(Function::Not, vec![None]));
    }

    #[test]
    fn is_set_and_coalesce_take_unset_arguments() {
        assert_eq!(
            Some(RuleValue::Bool(false)),
            call(Function::IsSet, vec![None])
        );
        assert_eq!(
            string("b"),
            call(Function::Coalesce, vec![None, string("b"), string("c")])
        );
    }

    #[test]
    fn ite_picks_by_its_condition() {
        let arguments =
            |condition| vec![Some(RuleValue::Bool(condition)), string("a"), string("b")];
        assert_eq!(string("a"), call(Function::Ite, arguments(true)));
        assert_eq!(string("b"), call(Function::Ite, arguments(false)));
    }

    #[test]
    fn functions_without_a_lib_name_are_unknown() {
        assert_eq!(None, Function::from_name("getAttr"));
        assert_eq!(None, Function::from_name("example.unknown"));
    }

    #[cfg(feature = "aws")]
    #[test]
    fn partition_gives_a_record_with_the_partition_outputs() {
        let partition = call(Function::Partition, vec![string("cn-north-1")]).unwrap();
        let get = |key: &str| {
            partition
                .get(&[crate::endpoint::value::Path::Key(key.into())])
                .cloned()
        };
        assert_eq!(string("aws-cn"), get("name"));
        assert_eq!(string("amazonaws.com.cn"), get("dnsSuffix"));
    }
}
