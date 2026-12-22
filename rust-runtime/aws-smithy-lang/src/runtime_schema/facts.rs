/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Decoding of the traits that runtime schemas carry.
//!
//! A `Model` guarantees that references resolve, not that every trait value is well formed,
//! so every selected schema-relevant trait is validated here while planning, before anything
//! is allocated. The decoded facts borrow their strings from the model. They are used at once
//! for eager materialization, and decoded again when a schema is materialized later, which
//! cannot fail because the model is immutable.

use crate::diagnostic::{Diagnostic, DiagnosticCode, DiagnosticSet};
use crate::node::Node;
use crate::shape::Traits;
use crate::ShapeId;
use aws_smithy_schema::traits::{HttpTrait, TimestampFormat};
use aws_smithy_schema::Schema;

/// The schema-relevant traits applied to one shape or member.
///
/// Mirrors the known trait fields of `Schema` and `knownTraitSetter` in `SchemaGenerator.kt`.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct TraitFacts<'m> {
    /// `@sensitive`.
    pub(super) sensitive: bool,
    /// `@jsonName`.
    pub(super) json_name: Option<&'m str>,
    /// `@timestampFormat` applied to this shape or member itself, not to its target.
    pub(super) timestamp_format: Option<TimestampFormat>,
    /// `@xmlName`.
    pub(super) xml_name: Option<&'m str>,
    /// `@xmlAttribute`.
    pub(super) xml_attribute: bool,
    /// `@xmlFlattened`.
    pub(super) xml_flattened: bool,
    /// `@xmlNamespace`: its URI and optional prefix.
    pub(super) xml_namespace: Option<(&'m str, Option<&'m str>)>,
    /// `@mediaType` applied to this shape or member itself, not to its target.
    pub(super) media_type: Option<&'m str>,
    /// Model-borrowed. Interned by [`TraitFacts::apply`], because a header name must be
    /// `'static`; see `with_http_header`.
    pub(super) http_header: Option<&'m str>,
    /// `@httpLabel`.
    pub(super) http_label: bool,
    /// `@httpPayload`.
    pub(super) http_payload: bool,
    /// `@httpPrefixHeaders`: the header name prefix.
    pub(super) http_prefix_headers: Option<&'m str>,
    /// `@httpQuery`: the query parameter name.
    pub(super) http_query: Option<&'m str>,
    /// `@httpQueryParams`.
    pub(super) http_query_params: bool,
    /// `@httpResponseCode`.
    pub(super) http_response_code: bool,
    /// `@streaming` applied to this shape or member itself, not to its target.
    pub(super) streaming: bool,
    /// `@eventHeader`.
    pub(super) event_header: bool,
    /// `@eventPayload`.
    pub(super) event_payload: bool,
    /// `@hostLabel`.
    pub(super) host_label: bool,
}

/// A trait that `Schema` has a dedicated field for, set by [`TraitFacts::apply`] rather than
/// kept in a fallback trait map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DedicatedTrait {
    /// `smithy.api#sensitive`.
    Sensitive,
    /// `smithy.api#jsonName`.
    JsonName,
    /// `smithy.api#timestampFormat`.
    TimestampFormat,
    /// `smithy.api#xmlName`.
    XmlName,
    /// `smithy.api#xmlAttribute`.
    XmlAttribute,
    /// `smithy.api#xmlFlattened`.
    XmlFlattened,
    /// `smithy.api#xmlNamespace`.
    XmlNamespace,
    /// `smithy.api#mediaType`.
    MediaType,
    /// `smithy.api#httpHeader`.
    HttpHeader,
    /// `smithy.api#httpLabel`.
    HttpLabel,
    /// `smithy.api#httpPayload`.
    HttpPayload,
    /// `smithy.api#httpPrefixHeaders`.
    HttpPrefixHeaders,
    /// `smithy.api#httpQuery`.
    HttpQuery,
    /// `smithy.api#httpQueryParams`.
    HttpQueryParams,
    /// `smithy.api#httpResponseCode`.
    HttpResponseCode,
    /// `smithy.api#streaming`.
    Streaming,
    /// `smithy.api#eventHeader`.
    EventHeader,
    /// `smithy.api#eventPayload`.
    EventPayload,
    /// `smithy.api#hostLabel`.
    HostLabel,
}

impl DedicatedTrait {
    /// The dedicated trait with absolute shape ID `fqn`, if it is one. The same IDs as
    /// `knownTraitSetter` in `SchemaGenerator.kt`.
    pub(super) fn from_fqn(fqn: &str) -> Option<Self> {
        Some(match fqn {
            "smithy.api#sensitive" => Self::Sensitive,
            "smithy.api#jsonName" => Self::JsonName,
            "smithy.api#timestampFormat" => Self::TimestampFormat,
            "smithy.api#xmlName" => Self::XmlName,
            "smithy.api#xmlAttribute" => Self::XmlAttribute,
            "smithy.api#xmlFlattened" => Self::XmlFlattened,
            "smithy.api#xmlNamespace" => Self::XmlNamespace,
            "smithy.api#mediaType" => Self::MediaType,
            "smithy.api#httpHeader" => Self::HttpHeader,
            "smithy.api#httpLabel" => Self::HttpLabel,
            "smithy.api#httpPayload" => Self::HttpPayload,
            "smithy.api#httpPrefixHeaders" => Self::HttpPrefixHeaders,
            "smithy.api#httpQuery" => Self::HttpQuery,
            "smithy.api#httpQueryParams" => Self::HttpQueryParams,
            "smithy.api#httpResponseCode" => Self::HttpResponseCode,
            "smithy.api#streaming" => Self::Streaming,
            "smithy.api#eventHeader" => Self::EventHeader,
            "smithy.api#eventPayload" => Self::EventPayload,
            "smithy.api#hostLabel" => Self::HostLabel,
            _ => return None,
        })
    }
}

impl<'m> TraitFacts<'m> {
    /// Decodes the schema-relevant traits of `owner`, reporting malformed values.
    pub(super) fn decode(
        owner: &ShapeId,
        traits: Traits<'m>,
        diagnostics: &mut DiagnosticSet,
    ) -> Self {
        let mut facts = Self::default();
        for applied in traits.iter() {
            let Some(dedicated) = DedicatedTrait::from_fqn(applied.id().as_str()) else {
                continue;
            };
            let mut decoder = Decoder {
                owner,
                id: applied.id(),
                node: applied.value(),
                diagnostics: &mut *diagnostics,
            };
            match dedicated {
                DedicatedTrait::Sensitive => facts.sensitive = decoder.annotation(),
                DedicatedTrait::JsonName => facts.json_name = decoder.string(),
                DedicatedTrait::TimestampFormat => {
                    facts.timestamp_format = decoder.timestamp_format()
                }
                DedicatedTrait::XmlName => facts.xml_name = decoder.string(),
                DedicatedTrait::XmlAttribute => facts.xml_attribute = decoder.annotation(),
                DedicatedTrait::XmlFlattened => facts.xml_flattened = decoder.annotation(),
                DedicatedTrait::XmlNamespace => facts.xml_namespace = decoder.xml_namespace(),
                DedicatedTrait::MediaType => facts.media_type = decoder.string(),
                DedicatedTrait::HttpHeader => facts.http_header = decoder.string(),
                DedicatedTrait::HttpLabel => facts.http_label = decoder.annotation(),
                DedicatedTrait::HttpPayload => facts.http_payload = decoder.annotation(),
                DedicatedTrait::HttpPrefixHeaders => facts.http_prefix_headers = decoder.string(),
                DedicatedTrait::HttpQuery => facts.http_query = decoder.string(),
                DedicatedTrait::HttpQueryParams => facts.http_query_params = decoder.annotation(),
                DedicatedTrait::HttpResponseCode => facts.http_response_code = decoder.annotation(),
                DedicatedTrait::Streaming => facts.streaming = decoder.annotation(),
                DedicatedTrait::EventHeader => facts.event_header = decoder.annotation(),
                DedicatedTrait::EventPayload => facts.event_payload = decoder.annotation(),
                DedicatedTrait::HostLabel => facts.host_label = decoder.annotation(),
            }
        }
        facts
    }

    /// Whether the member is bound to part of an HTTP message other than the body.
    pub(super) fn has_http_binding(&self) -> bool {
        self.http_header.is_some()
            || self.http_query.is_some()
            || self.http_label
            || self.http_prefix_headers.is_some()
            || self.http_query_params
            || self.http_payload
    }

    /// Sets these traits on `schema`.
    pub(super) fn apply<'a>(&self, mut schema: Schema<'a>) -> Schema<'a>
    where
        'm: 'a,
    {
        if self.sensitive {
            schema = schema.with_sensitive();
        }
        if let Some(value) = self.json_name {
            schema = schema.with_json_name(value);
        }
        if let Some(format) = self.timestamp_format {
            schema = schema.with_timestamp_format(format);
        }
        if let Some(value) = self.xml_name {
            schema = schema.with_xml_name(value);
        }
        if self.xml_attribute {
            schema = schema.with_xml_attribute();
        }
        if self.xml_flattened {
            schema = schema.with_xml_flattened();
        }
        if let Some((uri, prefix)) = self.xml_namespace {
            schema = schema.with_xml_namespace(uri, prefix);
        }
        if let Some(value) = self.media_type {
            schema = schema.with_media_type(value);
        }
        if let Some(value) = self.http_header {
            // `with_http_header` requires `&'static str`, so a model-borrowed name cannot be
            // passed here by mistake: it is interned (deduplicated, never freed) instead.
            schema = schema.with_http_header(aws_smithy_schema::intern_header_name(value));
        }
        if self.http_label {
            schema = schema.with_http_label();
        }
        if self.http_payload {
            schema = schema.with_http_payload();
        }
        if let Some(value) = self.http_prefix_headers {
            schema = schema.with_http_prefix_headers(value);
        }
        if let Some(value) = self.http_query {
            schema = schema.with_http_query(value);
        }
        if self.http_query_params {
            schema = schema.with_http_query_params();
        }
        if self.http_response_code {
            schema = schema.with_http_response_code();
        }
        if self.streaming {
            schema = schema.with_streaming();
        }
        if self.event_header {
            schema = schema.with_event_header();
        }
        if self.event_payload {
            schema = schema.with_event_payload();
        }
        if self.host_label {
            schema = schema.with_host_label();
        }
        schema
    }
}

/// The schema-relevant traits applied to an operation.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct OperationFacts<'m> {
    /// `@http` method, URI, and status code (`None` for the default, 200).
    pub(super) http: Option<(&'m str, &'m str, Option<u16>)>,
    /// `aws.customizations#s3UnwrappedXmlOutput`.
    pub(super) xml_unwrapped_output: bool,
}

impl<'m> OperationFacts<'m> {
    /// Decodes the schema-relevant traits of operation `owner`, reporting malformed values.
    pub(super) fn decode(
        owner: &ShapeId,
        traits: Traits<'m>,
        diagnostics: &mut DiagnosticSet,
    ) -> Self {
        let mut facts = Self::default();
        for applied in traits.iter() {
            let mut decoder = Decoder {
                owner,
                id: applied.id(),
                node: applied.value(),
                diagnostics: &mut *diagnostics,
            };
            match applied.id().as_str() {
                "smithy.api#http" => facts.http = decoder.http(),
                "aws.customizations#s3UnwrappedXmlOutput" => {
                    facts.xml_unwrapped_output = decoder.annotation()
                }
                _ => {}
            }
        }
        facts
    }

    /// The `@http` trait as a schema trait.
    pub(super) fn http_trait(&self) -> Option<HttpTrait<'m>> {
        self.http
            .map(|(method, uri, code)| HttpTrait::new(method, uri, code))
    }
}

/// Validates one trait value, reporting a located diagnostic when it is malformed.
struct Decoder<'d, 'm> {
    /// The shape or member the trait is applied to, named in diagnostics.
    owner: &'d ShapeId,
    /// The trait's shape ID.
    id: &'m ShapeId,
    /// The trait's value.
    node: &'m Node,
    /// Where malformed values are reported.
    diagnostics: &'d mut DiagnosticSet,
}

impl<'m> Decoder<'_, 'm> {
    /// Reports that this trait's value `message`, located at `node`.
    fn report(&mut self, node: &Node, message: impl std::fmt::Display) {
        self.diagnostics.push(
            Diagnostic::error(
                DiagnosticCode::InvalidTrait,
                format!("trait `{}` on `{}` {message}", self.id, self.owner),
            )
            .with_source_location(node.source_location().clone())
            .with_shape_id(self.owner.clone()),
        );
    }

    /// An annotation trait is an object (normally empty). `true` is the deprecated Smithy 1.0
    /// form, which Smithy still accepts.
    fn annotation(&mut self) -> bool {
        let node = self.node;
        if node.as_object().is_some() || node.as_bool() == Some(true) {
            true
        } else {
            self.report(
                node,
                format_args!("must be an object, found {}", node.type_name()),
            );
            false
        }
    }

    /// The trait value as a string, reporting any other type.
    fn string(&mut self) -> Option<&'m str> {
        let node = self.node;
        self.string_at(node)
    }

    /// `node` as a string, reporting any other type.
    fn string_at(&mut self, node: &'m Node) -> Option<&'m str> {
        let value = node.as_str();
        if value.is_none() {
            self.report(
                node,
                format_args!("must be a string, found {}", node.type_name()),
            );
        }
        value
    }

    /// The trait value as one of the three timestamp formats, reporting anything else.
    fn timestamp_format(&mut self) -> Option<TimestampFormat> {
        let node = self.node;
        match self.string_at(node)? {
            "epoch-seconds" => Some(TimestampFormat::EpochSeconds),
            "date-time" => Some(TimestampFormat::DateTime),
            "http-date" => Some(TimestampFormat::HttpDate),
            other => {
                self.report(
                    node,
                    format_args!(
                        "must be one of `date-time`, `epoch-seconds`, or `http-date`, found `{other}`"
                    ),
                );
                None
            }
        }
    }

    /// Looks up a property of an object-valued trait, reporting a non-object value or a missing
    /// required property.
    fn property(&mut self, name: &str, required: bool) -> Result<Option<&'m Node>, ()> {
        let node = self.node;
        let Some(object) = node.as_object() else {
            self.report(
                node,
                format_args!("must be an object, found {}", node.type_name()),
            );
            return Err(());
        };
        let value = object.get(name);
        if value.is_none() && required {
            self.report(node, format_args!("is missing required property `{name}`"));
            return Err(());
        }
        Ok(value)
    }

    /// An `@xmlNamespace` value: a required string `uri` and an optional string `prefix`.
    fn xml_namespace(&mut self) -> Option<(&'m str, Option<&'m str>)> {
        let uri = self.property("uri", true).ok()??;
        let prefix = self.property("prefix", false).ok()?;
        let uri = self.string_at(uri);
        let prefix = match prefix {
            Some(prefix) => Some(self.string_at(prefix)?),
            None => None,
        };
        Some((uri?, prefix))
    }

    /// An `@http` value: its method, URI, and status code. The code is `None` when omitted or
    /// 200, the default; codes outside 100 to 999 are reported.
    fn http(&mut self) -> Option<(&'m str, &'m str, Option<u16>)> {
        let method = self.property("method", true).ok()??;
        let uri = self.property("uri", true).ok()??;
        let code = self.property("code", false).ok()?;
        let method = self.string_at(method);
        let uri = self.string_at(uri);
        let code = match code {
            None => None,
            Some(node) => match node.as_number().and_then(|n| n.as_u64()) {
                Some(code @ 100..=999) => Some(code as u16),
                _ => {
                    self.report(
                        node,
                        "property `code` must be an HTTP status code from 100 to 999",
                    );
                    return None;
                }
            },
        };
        // Generated schemas record the default status code as `None`.
        Some((method?, uri?, code.filter(|&code| code != 200)))
    }
}
