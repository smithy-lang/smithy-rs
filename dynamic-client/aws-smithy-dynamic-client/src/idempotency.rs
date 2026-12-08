/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// Idempotency tokens for input members with `@idempotencyToken`.

use crate::config::{Applies, ConfigKey};
use crate::DynamicInput;
use aws_smithy_lang::ShapeId;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::interceptors::context::BeforeSerializationInterceptorContextMut;
use aws_smithy_runtime_api::client::interceptors::Intercept;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::config_bag::{ConfigBag, Storable, StoreReplace};
use aws_smithy_types::DocumentV2;
use std::sync::{Arc, Mutex, PoisonError};

const IDEMPOTENCY_TOKEN: ShapeId = ShapeId::from_static("smithy.api#idempotencyToken");

/// Makes the token for an input member with `@idempotencyToken` that a call leaves unset.
///
/// Without a provider, each call gets a random UUID. A provider set with
/// [`put`](crate::config::Builder::put) replaces that default, for the client or for one call.
///
/// ```
/// use aws_smithy_dynamic_client::config::{Config, IdempotencyTokenProvider};
///
/// let config = Config::builder()
///     .put(IdempotencyTokenProvider::fixed("00000000-0000-4000-8000-000000000000"));
/// ```
#[derive(Clone, Debug)]
pub struct IdempotencyTokenProvider {
    inner: Inner,
}

// A random provider shares its generator across clones, so a seeded provider makes one sequence
// of tokens across calls.
#[derive(Clone, Debug)]
enum Inner {
    Static(&'static str),
    Random(Arc<Mutex<fastrand::Rng>>),
}

impl IdempotencyTokenProvider {
    /// Creates a provider that makes the same token every time.
    pub fn fixed(token: &'static str) -> Self {
        Self {
            inner: Inner::Static(token),
        }
    }

    /// Creates a provider that makes random UUIDs.
    pub fn random() -> Self {
        Self::from_rng(fastrand::Rng::new())
    }

    /// Creates a provider that makes the same sequence of UUIDs for the same `seed`.
    pub fn with_seed(seed: u64) -> Self {
        Self::from_rng(fastrand::Rng::with_seed(seed))
    }

    fn from_rng(rng: fastrand::Rng) -> Self {
        Self {
            inner: Inner::Random(Arc::new(Mutex::new(rng))),
        }
    }

    fn make_idempotency_token(&self) -> String {
        match &self.inner {
            Inner::Static(token) => (*token).to_owned(),
            Inner::Random(rng) => {
                uuid_v4(rng.lock().unwrap_or_else(PoisonError::into_inner).u128(..))
            }
        }
    }
}

impl From<&'static str> for IdempotencyTokenProvider {
    fn from(token: &'static str) -> Self {
        Self::fixed(token)
    }
}

impl Storable for IdempotencyTokenProvider {
    type Storer = StoreReplace<Self>;
}

impl ConfigKey for IdempotencyTokenProvider {
    const APPLIES: &'static [Applies] = &[Applies::Trait(IDEMPOTENCY_TOKEN)];
}

fn uuid_v4(input: u128) -> String {
    let mut out = String::with_capacity(36);
    let mut rnd_idx: u8 = 0;
    const HEX_CHARS: &[u8; 16] = b"0123456789abcdef";

    for str_idx in 0..36 {
        if str_idx == 8 || str_idx == 13 || str_idx == 18 || str_idx == 23 {
            out.push('-');
        } else if str_idx == 14 {
            out.push('4');
        } else {
            let mut dat: u8 = ((input >> (rnd_idx * 4)) & 0x0F) as u8;
            if str_idx == 19 {
                dat |= 0b00001000;
            }
            rnd_idx += 1;
            out.push(HEX_CHARS[dat as usize] as char);
        }
    }
    out
}

// Returns the name of the input member with `@idempotencyToken`, or `None` when the operation's
// input has none.
pub(crate) fn token_member(
    operation: &aws_smithy_lang::shape::OperationView<'_>,
) -> Option<String> {
    operation
        .input_shape()
        .members()
        .iter()
        .find(|member| member.has_trait(&IDEMPOTENCY_TOKEN))
        .map(|member| member.name().to_owned())
}

// Sets the input member `member` to a new token when the call leaves it unset or null.
#[derive(Debug)]
pub(crate) struct IdempotencyTokenInterceptor {
    member: String,
}

impl IdempotencyTokenInterceptor {
    pub(crate) fn new(member: String) -> Self {
        Self { member }
    }
}

impl Intercept for IdempotencyTokenInterceptor {
    fn name(&self) -> &'static str {
        "IdempotencyTokenInterceptor"
    }

    fn modify_before_serialization(
        &self,
        context: &mut BeforeSerializationInterceptorContextMut<'_>,
        _runtime_components: &RuntimeComponents,
        cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let input = context
            .input_mut()
            .downcast_mut::<DynamicInput>()
            .expect("the input of a call is a `DynamicInput`");
        let DocumentV2::Object(members) = input.members_mut() else {
            return Ok(());
        };
        if !matches!(members.get(&self.member), None | Some(DocumentV2::Null)) {
            return Ok(());
        }
        let token = match cfg.load::<IdempotencyTokenProvider>() {
            Some(provider) => provider.make_idempotency_token(),
            None => uuid_v4(fastrand::u128(..)),
        };
        members.insert(self.member.clone(), DocumentV2::String(token));
        Ok(())
    }
}
