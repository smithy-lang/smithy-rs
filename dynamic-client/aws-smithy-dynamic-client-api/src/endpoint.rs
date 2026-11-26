/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Endpoint rule-set parameters set by name.

use crate::config_key::{Applies, ConfigKey};
use aws_smithy_lang::ShapeId;
use aws_smithy_types::config_bag::{Storable, StoreAppend};
use std::borrow::Cow;
use std::fmt::Debug;
use std::marker::PhantomData;

/// An endpoint rule-set parameter, by its name in the rules, with the Rust type of its value.
///
/// Define a parameter once, and every [`EndpointParams::set`] for it takes a value of the same
/// type.
///
/// ```
/// use aws_smithy_dynamic_client_api::endpoint::EndpointParam;
///
/// const FORCE_PATH_STYLE: EndpointParam<bool> = EndpointParam::from_static("ForcePathStyle");
/// ```
#[derive(Clone, Debug)]
pub struct EndpointParam<T: ParamValue> {
    name: Cow<'static, str>,
    value: PhantomData<fn() -> T>,
}

impl<T: ParamValue> EndpointParam<T> {
    /// Creates a parameter with a name known at compile time.
    pub const fn from_static(name: &'static str) -> Self {
        Self {
            name: Cow::Borrowed(name),
            value: PhantomData,
        }
    }

    /// Creates a parameter with a name known only at runtime.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: Cow::Owned(name.into()),
            value: PhantomData,
        }
    }

    /// The parameter's name in the endpoint rules.
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// The Rust type of an endpoint parameter value: `bool`, `String`, or `Vec<String>`.
///
/// The trait is sealed.
pub trait ParamValue: sealed::Sealed + Clone + Debug + Send + Sync + 'static {}

impl ParamValue for bool {}
impl ParamValue for String {}
impl ParamValue for Vec<String> {}

/// An endpoint parameter value, as [`EndpointParams::iter`] reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EndpointParamValue<'a> {
    /// A `string` parameter value.
    String(&'a str),
    /// A `boolean` parameter value.
    Bool(bool),
    /// A `stringArray` parameter value.
    StringArray(&'a [String]),
}

/// Endpoint rule-set parameters set by name, for a `put` on the dynamic client's config.
///
/// The config keeps each `put` of `EndpointParams`, and the client merges the parameters by
/// name. A later value wins, so a per-call `put` wins over the client's.
///
/// ```
/// use aws_smithy_dynamic_client_api::endpoint::{EndpointParam, EndpointParams};
///
/// const FORCE_PATH_STYLE: EndpointParam<bool> = EndpointParam::from_static("ForcePathStyle");
/// const ACCELERATE: EndpointParam<bool> = EndpointParam::from_static("Accelerate");
///
/// let params = EndpointParams::new()
///     .set(&FORCE_PATH_STYLE, true)
///     .unset(&ACCELERATE);
/// ```
#[derive(Clone, Debug, Default)]
pub struct EndpointParams {
    // `None` is a parameter that `unset` cleared.
    entries: Vec<(Cow<'static, str>, Option<sealed::Entry>)>,
}

impl EndpointParams {
    /// Creates an empty set of parameters.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets a parameter. A later call for the same parameter wins.
    pub fn set<T: ParamValue>(self, param: &EndpointParam<T>, value: impl Into<T>) -> Self {
        self.with(param, Some(value.into().into_entry(sealed::Token)))
    }

    /// Clears a parameter that an earlier `put` set, so the parameter takes its value from the
    /// model or the client's other settings.
    pub fn unset<T: ParamValue>(self, param: &EndpointParam<T>) -> Self {
        self.with(param, None)
    }

    fn with<T: ParamValue>(
        mut self,
        param: &EndpointParam<T>,
        entry: Option<sealed::Entry>,
    ) -> Self {
        match self
            .entries
            .iter_mut()
            .find(|(name, _)| *name == param.name)
        {
            Some((_, value)) => *value = entry,
            None => self.entries.push((param.name.clone(), entry)),
        }
        self
    }

    /// Returns the parameters in the order they were first set. `None` is a parameter that
    /// [`unset`](Self::unset) cleared.
    pub fn iter(&self) -> impl Iterator<Item = (&str, Option<EndpointParamValue<'_>>)> + '_ {
        self.entries.iter().map(|(name, entry)| {
            let value = entry.as_ref().map(|entry| match entry {
                sealed::Entry::String(value) => EndpointParamValue::String(value),
                sealed::Entry::Bool(value) => EndpointParamValue::Bool(*value),
                sealed::Entry::StringArray(value) => EndpointParamValue::StringArray(value),
            });
            (name.as_ref(), value)
        })
    }
}

impl Storable for EndpointParams {
    type Storer = StoreAppend<Self>;
}

impl ConfigKey for EndpointParams {
    const APPLIES: &'static [Applies] = &[
        Applies::Trait(ShapeId::from_static("smithy.rules#endpointBdd")),
        Applies::Trait(ShapeId::from_static("smithy.rules#endpointRuleSet")),
    ];
}

mod sealed {
    // Public types in a private module: no other crate can name them, so no other crate can
    // implement `Sealed`.
    pub trait Sealed {
        fn into_entry(self, _token: Token) -> Entry;
    }

    #[derive(Debug)]
    pub struct Token;

    #[derive(Clone, Debug)]
    pub enum Entry {
        String(String),
        Bool(bool),
        StringArray(Vec<String>),
    }

    impl Sealed for bool {
        fn into_entry(self, _token: Token) -> Entry {
            Entry::Bool(self)
        }
    }

    impl Sealed for String {
        fn into_entry(self, _token: Token) -> Entry {
            Entry::String(self)
        }
    }

    impl Sealed for Vec<String> {
        fn into_entry(self, _token: Token) -> Entry {
            Entry::StringArray(self)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{EndpointParam, EndpointParamValue, EndpointParams};

    const FLAG: EndpointParam<bool> = EndpointParam::from_static("Flag");
    const NAME: EndpointParam<String> = EndpointParam::from_static("Name");

    #[test]
    fn a_later_set_of_the_same_parameter_wins() {
        let params = EndpointParams::new()
            .set(&FLAG, true)
            .set(&NAME, "a")
            .set(&FLAG, false);
        let entries: Vec<_> = params.iter().collect();
        assert_eq!(
            vec![
                ("Flag", Some(EndpointParamValue::Bool(false))),
                ("Name", Some(EndpointParamValue::String("a"))),
            ],
            entries
        );
    }

    #[test]
    fn unset_clears_the_parameter() {
        let params = EndpointParams::new().set(&FLAG, true).unset(&FLAG);
        assert_eq!(vec![("Flag", None)], params.iter().collect::<Vec<_>>());
    }

    #[test]
    fn a_parameter_made_at_runtime_matches_one_made_at_compile_time() {
        let params = EndpointParams::new()
            .set(&EndpointParam::<bool>::new("Flag"), true)
            .unset(&FLAG);
        assert_eq!(vec![("Flag", None)], params.iter().collect::<Vec<_>>());
    }
}
