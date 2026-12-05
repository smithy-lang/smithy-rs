/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use aws_smithy_types::byte_stream::ByteStream;
use aws_smithy_types::DocumentV2;
use std::fmt;

/// The output of one successful call.
pub struct DynamicOutput {
    members: DocumentV2,
    payload: Option<ByteStream>,
}

impl DynamicOutput {
    pub(crate) fn new(members: DocumentV2, payload: Option<ByteStream>) -> Self {
        Self { members, payload }
    }

    /// Returns the output members, as a document object keyed by the Smithy member names of the
    /// output.
    pub fn members(&self) -> &DocumentV2 {
        &self.members
    }

    /// Returns the output members, consuming the output.
    pub fn into_members(self) -> DocumentV2 {
        self.members
    }

    /// Takes the payload of an operation with a `@streaming` blob output member, such as the
    /// body of a download.
    ///
    /// The payload streams the response body, so `send()` returns before the caller reads the
    /// body.
    /// Taking the payload leaves the members readable. Returns `None` for an operation without a
    /// `@streaming` blob output member, and after the first take.
    pub fn take_payload(&mut self) -> Option<ByteStream> {
        self.payload.take()
    }
}

// The debug output has no output values, because a value can be `@sensitive`.
// TODO(dynamic-client): Print the output values and redact the `@sensitive` ones, as a generated
// output does, by walking the output schema.
impl fmt::Debug for DynamicOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DynamicOutput").finish_non_exhaustive()
    }
}
