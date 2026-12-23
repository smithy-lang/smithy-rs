/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! `runtime_schema::to_document_v2`.

use aws_smithy_lang::runtime_schema::{to_document_v2, NodeToDocumentError};
use aws_smithy_lang::shape::{MemberView, ShapeView};
use aws_smithy_lang::{Model, Node, ShapeId};
use aws_smithy_types::document::DocumentObject;
use aws_smithy_types::{BigDecimal, BigInteger, DateTime, DocumentV2, Number};

const MODEL: &str = r#"
$version: "2"
namespace ex

service Service {}

structure Values {
    boolean: Boolean
    string: String
    color: Color
    byte: Byte
    short: Short
    integer: Integer
    code: Code
    long: Long
    float: Float
    double: Double
    bigInteger: BigInteger
    bigDecimal: BigDecimal
    blob: Blob
    timestamp: Timestamp
    epoch: EpochSeconds
    httpDate: HttpDate

    @timestampFormat("date-time")
    overridden: HttpDate

    @timestampFormat("iso")
    invalidFormat: Timestamp

    document: Document
    strings: Strings
    times: Times
    map: TimeMap
    nested: Nested
    choice: Choice
}

structure Nested {
    time: Timestamp
    strings: Strings
}

union Choice {
    a: String
    b: Integer
}

enum Color {
    RED
}

intEnum Code {
    ONE = 1
}

@timestampFormat("epoch-seconds")
timestamp EpochSeconds

@timestampFormat("http-date")
timestamp HttpDate

list Strings {
    member: String
}

list Times {
    member: HttpDate
}

map TimeMap {
    key: String
    value: Timestamp
}
"#;

fn model() -> Model {
    Model::from_idl_str("values.smithy", MODEL).unwrap()
}

fn shape<'m>(model: &'m Model, id: &str) -> ShapeView<'m> {
    model
        .expect_shape(&ShapeId::new(id).unwrap())
        .unwrap()
        .expect_shape()
        .unwrap()
}

fn member<'m>(model: &'m Model, name: &str) -> MemberView<'m> {
    shape(model, "ex#Values").member(name).unwrap()
}

/// A node loaded from JSON, so that it has source locations.
fn node(json: &str) -> Node {
    let document =
        format!(r#"{{"smithy": "2.0", "metadata": {{"value": {json}}}, "shapes": {{}}}}"#);
    Model::from_json_str("value.json", &document)
        .unwrap()
        .metadata_value("value")
        .unwrap()
        .clone()
}

fn convert(model: &Model, name: &str, json: &str) -> Result<DocumentV2, NodeToDocumentError> {
    to_document_v2(&node(json), member(model, name))
}

fn ok(model: &Model, name: &str, json: &str) -> DocumentV2 {
    convert(model, name, json).unwrap_or_else(|err| panic!("{name}: {json}: {err}"))
}

/// Asserts that conversion fails at `pointer`, reporting `target`.
fn fails(model: &Model, name: &str, json: &str, target: &str, pointer: &str) {
    let err = convert(model, name, json).expect_err(json);
    assert_eq!(err.target().as_str(), target, "{name}: {json}: {err}");
    assert_eq!(
        err.source_location().pointer(),
        Some(pointer),
        "{name}: {json}: {err}"
    );
}

fn object<const N: usize>(entries: [(&str, DocumentV2); N]) -> DocumentV2 {
    let mut object = DocumentObject::new();
    for (key, value) in entries {
        object.insert(key.to_owned(), value);
    }
    DocumentV2::Object(object)
}

#[test]
fn scalars() {
    let model = model();
    assert_eq!(ok(&model, "boolean", "false"), DocumentV2::Bool(false));
    assert_eq!(
        ok(&model, "string", r#""a""#),
        DocumentV2::String("a".into())
    );
    assert_eq!(
        ok(&model, "color", r#""RED""#),
        DocumentV2::String("RED".into())
    );
    assert_eq!(
        ok(&model, "byte", "-128"),
        DocumentV2::Number(Number::NegInt(-128))
    );
    assert_eq!(
        ok(&model, "short", "32767"),
        DocumentV2::Number(Number::PosInt(32767))
    );
    assert_eq!(
        ok(&model, "integer", "0"),
        DocumentV2::Number(Number::PosInt(0))
    );
    assert_eq!(
        ok(&model, "code", "1"),
        DocumentV2::Number(Number::PosInt(1))
    );
    assert_eq!(
        ok(&model, "long", "-9223372036854775808"),
        DocumentV2::Number(Number::NegInt(i64::MIN))
    );
    // Floating-point targets always produce a float.
    assert_eq!(
        ok(&model, "float", "0"),
        DocumentV2::Number(Number::Float(0.0))
    );
    assert_eq!(
        ok(&model, "double", "1.5"),
        DocumentV2::Number(Number::Float(1.5))
    );
    assert_eq!(
        ok(&model, "double", r#""-Infinity""#),
        DocumentV2::Number(Number::Float(f64::NEG_INFINITY))
    );
    let nan = ok(&model, "float", r#""NaN""#);
    assert!(matches!(nan, DocumentV2::Number(Number::Float(v)) if v.is_nan()));

    for (name, json) in [
        ("boolean", "0"),
        ("string", "1"),
        ("color", "true"),
        ("integer", "1.5"),
        ("integer", r#""1""#),
        ("byte", "128"),
        ("short", "-32769"),
        ("integer", "2147483648"),
        ("long", "9223372036854775808"),
        ("code", "4294967296"),
        ("double", r#""infinity""#),
        ("double", "true"),
    ] {
        fails(
            &model,
            name,
            json,
            &format!("ex#Values${name}"),
            "/metadata/value",
        );
    }
}

#[test]
fn big_numbers() {
    let model = model();
    let big_integer = |text: &str| DocumentV2::BigInteger(text.parse::<BigInteger>().unwrap());
    let big_decimal = |text: &str| DocumentV2::BigDecimal(text.parse::<BigDecimal>().unwrap());
    assert_eq!(ok(&model, "bigInteger", "-12"), big_integer("-12"));
    assert_eq!(ok(&model, "bigInteger", "0"), big_integer("0"));
    // Too large for 64 bits, so loaded as the nearest `f64`.
    assert_eq!(
        ok(&model, "bigInteger", "100000000000000000000"),
        big_integer("100000000000000000000")
    );
    assert_eq!(ok(&model, "bigDecimal", "1.5"), big_decimal("1.5"));
    assert_eq!(ok(&model, "bigDecimal", "7"), big_decimal("7"));
    assert_eq!(ok(&model, "bigDecimal", "1e300"), big_decimal("1e300"));
    fails(
        &model,
        "bigInteger",
        "1.5",
        "ex#Values$bigInteger",
        "/metadata/value",
    );
    fails(
        &model,
        "bigInteger",
        r#""1""#,
        "ex#Values$bigInteger",
        "/metadata/value",
    );
    fails(
        &model,
        "bigDecimal",
        r#""1""#,
        "ex#Values$bigDecimal",
        "/metadata/value",
    );
}

#[test]
fn blobs() {
    let model = model();
    assert_eq!(ok(&model, "blob", r#""""#), DocumentV2::Blob(vec![]));
    assert_eq!(
        ok(&model, "blob", r#""aGk=""#),
        DocumentV2::Blob(b"hi".to_vec())
    );
    for json in [r#""not base64!""#, r#""aGk""#, "[104, 105]"] {
        fails(&model, "blob", json, "ex#Values$blob", "/metadata/value");
    }
}

#[test]
fn timestamps() {
    let model = model();
    let at = |secs| DocumentV2::Timestamp(DateTime::from_secs(secs));
    // Without a format: epoch seconds or a `date-time` string.
    assert_eq!(ok(&model, "timestamp", "0"), at(0));
    assert_eq!(
        ok(&model, "timestamp", "1.5"),
        DocumentV2::Timestamp(DateTime::from_secs_f64(1.5))
    );
    assert_eq!(ok(&model, "timestamp", r#""1970-01-01T00:00:02Z""#), at(2));
    // The target's format.
    assert_eq!(ok(&model, "epoch", "3"), at(3));
    assert_eq!(
        ok(&model, "httpDate", r#""Thu, 01 Jan 1970 00:00:04 GMT""#),
        at(4)
    );
    // The member's format replaces the target's.
    assert_eq!(ok(&model, "overridden", r#""1970-01-01T00:00:05Z""#), at(5));

    for (name, json) in [
        ("timestamp", "true"),
        ("timestamp", r#""Thu, 01 Jan 1970 00:00:04 GMT""#),
        // `date-time` has no UTC offset.
        ("timestamp", r#""1970-01-01T00:00:02+01:00""#),
        ("epoch", r#""1970-01-01T00:00:02Z""#),
        ("httpDate", "4"),
        ("httpDate", r#""1970-01-01T00:00:02Z""#),
        ("overridden", r#""Thu, 01 Jan 1970 00:00:04 GMT""#),
    ] {
        fails(
            &model,
            name,
            json,
            &format!("ex#Values${name}"),
            "/metadata/value",
        );
    }

    // An invalid format is reported at the trait.
    let err = convert(&model, "invalidFormat", "0").unwrap_err();
    assert_eq!(err.target().as_str(), "ex#Values$invalidFormat");
    let format = member(&model, "invalidFormat")
        .get_trait(&aws_smithy_lang::traits::TIMESTAMP_FORMAT)
        .unwrap()
        .source_location();
    assert_eq!(err.source_location().line(), format.line());
    assert!(format.line().is_some());
    assert!(
        err.to_string()
            .contains("`ex#Values$invalidFormat` has an invalid `@timestampFormat` trait"),
        "{err}"
    );
}

#[test]
fn documents_convert_as_written() {
    let model = model();
    let value = ok(
        &model,
        "document",
        r#"{"z": 1, "a": [true, null, "aGk=", -2, 0.5], "m": {}}"#,
    );
    let expected = object([
        ("z", DocumentV2::Number(Number::PosInt(1))),
        (
            "a",
            DocumentV2::Array(vec![
                DocumentV2::Bool(true),
                DocumentV2::Null,
                DocumentV2::String("aGk=".into()),
                DocumentV2::Number(Number::NegInt(-2)),
                DocumentV2::Number(Number::Float(0.5)),
            ]),
        ),
        ("m", object([])),
    ]);
    assert_eq!(value, expected);
    // Objects keep their order.
    let keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["z", "a", "m"]);
}

#[test]
fn aggregates_convert_member_by_member() {
    let model = model();
    assert_eq!(ok(&model, "strings", "[]"), DocumentV2::Array(vec![]));
    assert_eq!(
        ok(&model, "times", r#"["Thu, 01 Jan 1970 00:00:01 GMT"]"#),
        DocumentV2::Array(vec![DocumentV2::Timestamp(DateTime::from_secs(1))])
    );
    assert_eq!(
        ok(&model, "map", r#"{"b": 1, "a": null}"#),
        object([
            ("b", DocumentV2::Timestamp(DateTime::from_secs(1))),
            ("a", DocumentV2::Null),
        ])
    );
    assert_eq!(
        ok(&model, "nested", r#"{"strings": ["x"], "time": 2}"#),
        object([
            (
                "strings",
                DocumentV2::Array(vec![DocumentV2::String("x".into())])
            ),
            ("time", DocumentV2::Timestamp(DateTime::from_secs(2))),
        ])
    );
    assert_eq!(
        ok(&model, "choice", r#"{"b": 3}"#),
        object([("b", DocumentV2::Number(Number::PosInt(3)))])
    );

    // Errors name the innermost member and point at the innermost value.
    fails(
        &model,
        "times",
        r#"["a", 1]"#,
        "ex#Times$member",
        "/metadata/value/0",
    );
    fails(
        &model,
        "map",
        r#"{"k": "x"}"#,
        "ex#TimeMap$value",
        "/metadata/value/k",
    );
    fails(
        &model,
        "nested",
        r#"{"strings": [1]}"#,
        "ex#Strings$member",
        "/metadata/value/strings/0",
    );
    fails(
        &model,
        "nested",
        r#"{"other": 1}"#,
        "ex#Nested",
        "/metadata/value/other",
    );
    fails(
        &model,
        "choice",
        r#"{}"#,
        "ex#Values$choice",
        "/metadata/value",
    );
    fails(
        &model,
        "choice",
        r#"{"a": "x", "b": 1}"#,
        "ex#Values$choice",
        "/metadata/value",
    );
    fails(
        &model,
        "choice",
        r#"{"c": 1}"#,
        "ex#Choice",
        "/metadata/value/c",
    );
    for name in ["strings", "map", "nested"] {
        fails(
            &model,
            name,
            r#""x""#,
            &format!("ex#Values${name}"),
            "/metadata/value",
        );
    }
}

#[test]
fn null_converts_for_every_target() {
    let model = model();
    for member in shape(&model, "ex#Values").members().iter() {
        assert_eq!(
            to_document_v2(&node("null"), member).unwrap(),
            DocumentV2::Null,
            "{}",
            member.id()
        );
    }
}

#[test]
fn root_shapes_are_targets_too() {
    let model = model();
    // A root shape's own format applies.
    assert_eq!(
        to_document_v2(&node("1"), shape(&model, "ex#EpochSeconds")).unwrap(),
        DocumentV2::Timestamp(DateTime::from_secs(1))
    );
    let err = to_document_v2(&node("{}"), shape(&model, "ex#Service")).unwrap_err();
    assert_eq!(err.target().as_str(), "ex#Service");
}

#[test]
fn errors_are_send_sync_and_small() {
    fn assert<E: std::error::Error + Send + Sync + Clone + 'static>(_: &E) {}
    let model = model();
    assert(&convert(&model, "string", "1").unwrap_err());
    assert_eq!(
        std::mem::size_of::<Result<DocumentV2, NodeToDocumentError>>(),
        std::mem::size_of::<DocumentV2>()
    );
}
