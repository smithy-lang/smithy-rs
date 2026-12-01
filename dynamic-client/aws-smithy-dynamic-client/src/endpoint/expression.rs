/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// The expressions of the endpoint rules: lowered once from `aws-smithy-lang`'s types, then
// evaluated on each call. Lowering resolves each function name to a `Function` and each name to a
// slot, so evaluation matches no names. Codegen's `rulesgen` generators turn the same expressions
// into Rust code.

use super::functions::Function;
use super::value::{Path, RuleValue};
use aws_smithy_lang::endpoint_rules::{
    Expression, ExpressionKind, Literal, PathSegment, TemplateSegment,
};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;

#[derive(Debug)]
pub(crate) enum Expr {
    RuleValue(RuleValue),
    Template(Box<[Segment]>),
    Record(Box<[(String, Expr)]>),
    Tuple(Box<[Expr]>),
    Reference(usize),
    GetAttr(Box<Expr>, Box<[Path]>),
    Call(Function, Box<[Expr]>),
}

#[derive(Debug)]
pub(crate) enum Segment {
    Text(String),
    Reference { slot: usize, path: Box<[Path]> },
}

// Why rules can't be lowered.
#[derive(Debug)]
pub(crate) enum LowerError {
    // A rule calls a function the client does not implement.
    UnknownFunction(String),
    // A rule is invalid, such as a reference to a name the rules never define.
    Invalid(String),
}

impl fmt::Display for LowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LowerError::UnknownFunction(name) => {
                write!(f, "the endpoint rules call the unknown function `{name}`")
            }
            LowerError::Invalid(message) => write!(f, "invalid endpoint rules: {message}"),
        }
    }
}

impl std::error::Error for LowerError {}

// Turns the model's expressions into a form the resolver runs. Each parameter and assigned
// name becomes its slot number, and each function name becomes a known function.
pub(crate) struct Lower<'a> {
    pub(crate) slots: &'a HashMap<String, usize>,
}

impl Lower<'_> {
    fn slot(&self, name: &str) -> Result<usize, LowerError> {
        self.slots
            .get(name)
            .copied()
            .ok_or_else(|| LowerError::Invalid(format!("`{name}` is never defined")))
    }

    pub(crate) fn expression(&self, expression: &Expression) -> Result<Expr, LowerError> {
        Ok(match expression.kind() {
            ExpressionKind::Literal(literal) => self.literal(literal)?,
            ExpressionKind::Reference(name) => Expr::Reference(self.slot(name)?),
            ExpressionKind::Function { name, arguments } if name == "getAttr" => {
                let invalid = || LowerError::Invalid("`getAttr` takes a value and a path".into());
                let (Some(value), Some(path)) = (arguments.first(), arguments.get(1)) else {
                    return Err(invalid());
                };
                let ExpressionKind::Literal(Literal::String(path)) = path.kind() else {
                    return Err(invalid());
                };
                let path = path.as_static().ok_or_else(invalid)?;
                Expr::GetAttr(Box::new(self.expression(value)?), parse_path(path)?)
            }
            ExpressionKind::Function { name, arguments } => {
                let function = Function::from_name(name)
                    .ok_or_else(|| LowerError::UnknownFunction(name.clone()))?;
                let arguments = arguments
                    .iter()
                    .map(|argument| self.expression(argument))
                    .collect::<Result<_, _>>()?;
                Expr::Call(function, arguments)
            }
            _ => return Err(LowerError::Invalid("unknown expression kind".to_owned())),
        })
    }

    pub(crate) fn literal(&self, literal: &Literal) -> Result<Expr, LowerError> {
        Ok(match literal {
            Literal::Boolean(value) => Expr::RuleValue(RuleValue::Bool(*value)),
            Literal::Integer(value) => Expr::RuleValue(RuleValue::Integer(i64::from(*value))),
            Literal::String(template) => match template.as_static() {
                Some(text) => Expr::RuleValue(RuleValue::String(text.to_owned().into())),
                None => Expr::Template(
                    template
                        .segments()
                        .iter()
                        .map(|segment| self.segment(segment))
                        .collect::<Result<_, _>>()?,
                ),
            },
            Literal::Record(fields) => Expr::Record(
                fields
                    .iter()
                    .map(|(name, value)| Ok((name.clone(), self.literal(value)?)))
                    .collect::<Result<_, LowerError>>()?,
            ),
            Literal::Tuple(items) => Expr::Tuple(
                items
                    .iter()
                    .map(|item| self.literal(item))
                    .collect::<Result<_, _>>()?,
            ),
            _ => return Err(LowerError::Invalid("unknown literal kind".to_owned())),
        })
    }

    fn segment(&self, segment: &TemplateSegment) -> Result<Segment, LowerError> {
        Ok(match segment {
            TemplateSegment::Literal(text) => Segment::Text(text.clone()),
            TemplateSegment::Reference { name, path } => Segment::Reference {
                slot: self.slot(name)?,
                path: path
                    .iter()
                    .map(|step| match step {
                        PathSegment::Key(key) => Ok(Path::Key(key.clone())),
                        PathSegment::Index(index) => Ok(Path::Index(*index)),
                        _ => Err(LowerError::Invalid("unknown path segment".to_owned())),
                    })
                    .collect::<Result<_, _>>()?,
            },
            _ => return Err(LowerError::Invalid("unknown template segment".to_owned())),
        })
    }
}

// Parses a `getAttr` path such as `resourceId[1]` or `a.b`.
// TODO(aws-smithy-lang): Use the crate's path parser, once it is public.
fn parse_path(text: &str) -> Result<Box<[Path]>, LowerError> {
    let invalid = || LowerError::Invalid(format!("invalid `getAttr` path `{text}`"));
    let mut path = Vec::new();
    for part in text.split('.') {
        let (key, mut rest) = match part.find('[') {
            Some(at) => part.split_at(at),
            None => (part, ""),
        };
        if !key.is_empty() {
            path.push(Path::Key(key.to_owned()));
        }
        while let Some(index) = rest.strip_prefix('[') {
            let end = index.find(']').ok_or_else(invalid)?;
            path.push(Path::Index(index[..end].parse().map_err(|_| invalid())?));
            rest = &index[end + 1..];
        }
        if !rest.is_empty() {
            return Err(invalid());
        }
    }
    if path.is_empty() {
        return Err(invalid());
    }
    Ok(path.into())
}

// The slot values of one evaluation: the parameter values first, then the assigned values. The
// parameter values are borrowed from the call's params.
pub(crate) struct Scope<'p> {
    pub(crate) params: &'p [Option<RuleValue>],
    pub(crate) assigned: Vec<Option<RuleValue>>,
}

impl Scope<'_> {
    fn slot(&self, slot: usize) -> Option<&RuleValue> {
        match slot.checked_sub(self.params.len()) {
            Some(assigned) => self.assigned[assigned].as_ref(),
            None => self.params[slot].as_ref(),
        }
    }

    // Stores the value of an assigned slot.
    pub(crate) fn assign(&mut self, slot: usize, value: RuleValue) {
        self.assigned[slot - self.params.len()] = Some(value);
    }

    pub(crate) fn string(&self, expr: &Expr) -> Option<String> {
        match self.eval(expr)?.into_owned() {
            RuleValue::String(value) => Some(value.into_owned()),
            _ => None,
        }
    }

    // Evaluates `expr`. A literal, a reference, and a path into either are borrowed, so a
    // condition that only reads a value copies nothing.
    pub(crate) fn eval<'s>(&'s self, expr: &'s Expr) -> Option<Cow<'s, RuleValue>> {
        match expr {
            Expr::RuleValue(value) => Some(Cow::Borrowed(value)),
            Expr::Reference(slot) => self.slot(*slot).map(Cow::Borrowed),
            Expr::Template(segments) => {
                let mut text = String::new();
                for segment in segments.iter() {
                    match segment {
                        Segment::Text(literal) => text.push_str(literal),
                        Segment::Reference { slot, path } => {
                            let value = self.slot(*slot)?.get(path)?;
                            text.push_str(value.as_str()?);
                        }
                    }
                }
                Some(Cow::Owned(RuleValue::String(text.into())))
            }
            Expr::Record(fields) => Some(Cow::Owned(RuleValue::Record(
                fields
                    .iter()
                    .map(|(name, value)| {
                        Some((Cow::Owned(name.clone()), self.eval(value)?.into_owned()))
                    })
                    .collect::<Option<_>>()?,
            ))),
            Expr::Tuple(items) => Some(Cow::Owned(RuleValue::Array(
                items
                    .iter()
                    .map(|item| Some(self.eval(item)?.into_owned()))
                    .collect::<Option<_>>()?,
            ))),
            Expr::GetAttr(value, path) => match self.eval(value)? {
                Cow::Borrowed(value) => value.get(path).map(Cow::Borrowed),
                Cow::Owned(value) => value.get(path).cloned().map(Cow::Owned),
            },
            Expr::Call(function, arguments) => function.call(arguments.len(), &|index| {
                arguments
                    .get(index)
                    .and_then(|argument| self.eval(argument))
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_path, Path};

    #[test]
    fn paths_parse_keys_and_indexes() {
        let key = |key: &str| Path::Key(key.to_owned());
        assert_eq!(
            vec![key("a"), key("b")],
            parse_path("a.b").unwrap().to_vec()
        );
        assert_eq!(
            vec![key("resourceId"), Path::Index(1)],
            parse_path("resourceId[1]").unwrap().to_vec()
        );
        assert_eq!(vec![Path::Index(-1)], parse_path("[-1]").unwrap().to_vec());
        assert!(parse_path("a[").is_err());
        assert!(parse_path("").is_err());
    }
}
