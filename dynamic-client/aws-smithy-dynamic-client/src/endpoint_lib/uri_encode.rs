/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

// Copied from `rust-runtime/inlineable/src/endpoint_lib/uri_encode.rs`.

use crate::endpoint_lib::diagnostic::DiagnosticCollector;

use percent_encoding::{utf8_percent_encode, AsciiSet, CONTROLS};

pub(crate) const BASE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'/')
    .add(b':')
    .add(b',')
    .add(b'?')
    .add(b'#')
    .add(b'[')
    .add(b']')
    .add(b'{')
    .add(b'}')
    .add(b'|')
    .add(b'@')
    .add(b'!')
    .add(b'$')
    .add(b'&')
    .add(b'\'')
    .add(b'(')
    .add(b')')
    .add(b'*')
    .add(b'+')
    .add(b';')
    .add(b'=')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'"')
    .add(b'^')
    .add(b'`')
    .add(b'\\');

// Returns `Option` for forwards compatibility
pub(crate) fn uri_encode<'a>(
    s: &'a str,
    _e: &mut DiagnosticCollector,
) -> std::borrow::Cow<'a, str> {
    utf8_percent_encode(s, BASE_SET).into()
}
