/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! System OpenSSL crypto backend for SigV4.
//!
//! SigV4 needs SHA-256 and HMAC-SHA256 only. SigV4a's ECDSA and KDF are absent, and `crypto.rs`
//! rejects that combination at compile time rather than letting it reach here.

use super::SHA256_OUTPUT_SIZE;
use openssl::{
    hash::{hash, MessageDigest},
    pkey::{PKey, Private},
    sign::Signer,
};

/// HMAC-SHA256, computed in one or more `update` steps.
pub(crate) struct HmacSha256 {
    key: PKey<Private>,
    data: Vec<u8>,
}

impl HmacSha256 {
    pub(crate) fn new(key: &[u8]) -> Self {
        // Defensive: no SigV4 key is empty -- they are `AWS4` + the secret, or a 32-byte tag from
        // the step before -- but OpenSSL's key import rejects an empty key where RustCrypto
        // accepts one, and a single zero byte is the same thing after RFC 2104 block padding.
        let key = if key.is_empty() { &[0u8][..] } else { key };
        let key = PKey::hmac(key).expect("OpenSSL must accept a SigV4 HMAC key");
        Self {
            key,
            data: Vec::new(),
        }
    }

    /// Buffers rather than feeding a `Signer` as it goes: a `Signer` borrows its key, so holding
    /// one alongside the key in this struct would make it self-referential. What SigV4 HMACs is
    /// bounded and small -- the string-to-sign and the four key derivation steps -- so the buffer
    /// is too. Request payloads go through [`sha256`], which does not buffer.
    pub(crate) fn update(&mut self, data: &[u8]) {
        self.data.extend_from_slice(data);
    }

    pub(crate) fn finalize(self) -> [u8; SHA256_OUTPUT_SIZE] {
        let mut signer = Signer::new(MessageDigest::sha256(), &self.key)
            .expect("OpenSSL must construct an HMAC-SHA256 signer");
        signer
            .update(&self.data)
            .expect("OpenSSL must accept HMAC-SHA256 input");
        let digest = signer
            .sign_to_vec()
            .expect("OpenSSL must finalize HMAC-SHA256");
        fixed_size(&digest)
    }
}

pub(crate) fn sha256(data: &[u8]) -> [u8; SHA256_OUTPUT_SIZE] {
    let digest = hash(MessageDigest::sha256(), data).expect("OpenSSL must compute SHA-256");
    fixed_size(&digest)
}

/// Copies a fixed-output OpenSSL digest into the crate's SHA-256 array type.
fn fixed_size(bytes: &[u8]) -> [u8; SHA256_OUTPUT_SIZE] {
    bytes
        .try_into()
        .expect("SHA-256 digests and HMAC-SHA256 tags are always 32 bytes")
}
