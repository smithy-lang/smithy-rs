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
    // type, as a generated resolver's `Option` arguments do.
    pub(crate) fn call(
        self,
        count: usize,
        argument: &dyn Fn(usize) -> Option<RuleValue>,
    ) -> Option<RuleValue> {
        let string = |index: usize| argument(index).and_then(|v| v.as_str().map(str::to_owned));
        let boolean = |index: usize| argument(index).and_then(|value| value.as_bool());
        let mut diagnostics = DiagnosticCollector::new();
        Some(match self {
            Function::BooleanEquals => RuleValue::Bool(boolean(0)? == boolean(1)?),
            Function::StringEquals => RuleValue::Bool(string(0)? == string(1)?),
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
                &string(0)?,
                boolean(1)?,
                &mut diagnostics,
            )),
            Function::ParseUrl => {
                let input = string(0)?;
                let url = parse_url::parse_url(&input, &mut diagnostics)?;
                record([
                    ("scheme", RuleValue::String(url.scheme().to_owned())),
                    ("authority", RuleValue::String(url.authority().to_owned())),
                    ("path", RuleValue::String(url.path().to_owned())),
                    (
                        "normalizedPath",
                        RuleValue::String(url.normalized_path().to_owned()),
                    ),
                    ("isIp", RuleValue::Bool(url.is_ip())),
                ])
            }
            Function::Substring => {
                let input = string(0)?;
                let start = argument(1)?.as_usize()?;
                let stop = argument(2)?.as_usize()?;
                let found =
                    substring::substring(&input, start, stop, boolean(3)?, &mut diagnostics)?;
                RuleValue::String(found.to_owned())
            }
            Function::UriEncode => RuleValue::String(
                uri_encode::uri_encode(&string(0)?, &mut diagnostics).into_owned(),
            ),
            Function::Split => {
                let input = string(0)?;
                let delimiter = string(1)?;
                let limit = argument(2)?.as_usize()?;
                let parts = split::split(&input, &delimiter, limit, &mut diagnostics);
                RuleValue::Array(
                    parts
                        .into_iter()
                        .map(|part| RuleValue::String(part.to_owned()))
                        .collect(),
                )
            }
            #[cfg(feature = "aws")]
            Function::Partition => {
                let region = string(0)?;
                let found = partitions().resolve_partition(&region, &mut diagnostics)?;
                record([
                    ("name", RuleValue::String(found.name().to_owned())),
                    (
                        "dnsSuffix",
                        RuleValue::String(found.dns_suffix().to_owned()),
                    ),
                    (
                        "dualStackDnsSuffix",
                        RuleValue::String(found.dual_stack_dns_suffix().to_owned()),
                    ),
                    ("supportsFIPS", RuleValue::Bool(found.supports_fips())),
                    (
                        "supportsDualStack",
                        RuleValue::Bool(found.supports_dual_stack()),
                    ),
                    (
                        "implicitGlobalRegion",
                        RuleValue::String(found.implicit_global_region().to_owned()),
                    ),
                ])
            }
            #[cfg(feature = "aws")]
            Function::ParseArn => {
                let input = string(0)?;
                let parsed = arn::parse_arn(&input, &mut diagnostics)?;
                let resource_id = parsed.resource_id().iter();
                record([
                    (
                        "partition",
                        RuleValue::String(parsed.partition().to_owned()),
                    ),
                    ("service", RuleValue::String(parsed.service().to_owned())),
                    ("region", RuleValue::String(parsed.region().to_owned())),
                    (
                        "accountId",
                        RuleValue::String(parsed.account_id().to_owned()),
                    ),
                    (
                        "resourceId",
                        RuleValue::Array(
                            resource_id
                                .map(|id| RuleValue::String((*id).to_owned()))
                                .collect(),
                        ),
                    ),
                ])
            }
            #[cfg(feature = "aws")]
            Function::IsVirtualHostableS3Bucket => RuleValue::Bool(
                s3::is_virtual_hostable_s3_bucket(&string(0)?, boolean(1)?, &mut diagnostics),
            ),
        })
    }
}

fn record<const N: usize>(fields: [(&str, RuleValue); N]) -> RuleValue {
    RuleValue::Record(
        fields
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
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

    fn call(function: Function, arguments: Vec<Option<RuleValue>>) -> Option<RuleValue> {
        function.call(arguments.len(), &|index| {
            arguments.get(index).cloned().flatten()
        })
    }

    fn string(value: &str) -> Option<RuleValue> {
        Some(RuleValue::String(value.to_owned()))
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
