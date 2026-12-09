/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Byte scanner for the XML fast path in `tokenizer.rs`.
//!
//! [`scan`] reads one token of element content from a byte position and reports it as positions
//! into the input. It never allocates and never panics.
//!
//! # Style
//!
//! The scanner is written as plain `while` loops over indices, without closures, iterators,
//! `Option`-returning std helpers (`get`, `find`, `windows`, ...) or arithmetic that could
//! overflow, so that it can be extracted and formally verified. It has been verified against a
//! Lean specification of the fast path (itself checked against `xmlparser`), out of tree. Keep it
//! in this style.

// Extraction tools cannot handle range `contains` or `is_empty`-style helpers from std, so these
// lints would push the code out of the plain-loop subset.
#![allow(clippy::manual_range_contains, clippy::len_zero)]

/// One token of element content, as positions into the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// Character data from the scan position up to `end`.
    Text { end: usize },
    /// `</name>`. The token ends before `next`.
    Close {
        name_start: usize,
        name_end: usize,
        next: usize,
    },
    /// `<name>`.
    Open {
        name_start: usize,
        name_end: usize,
        next: usize,
    },
    /// `<name/>`.
    Empty {
        name_start: usize,
        name_end: usize,
        next: usize,
    },
    /// Nothing but whitespace (possibly nothing) remains after the root element.
    End,
    /// Outside the fast path's subset.
    Unsupported,
}

pub(crate) fn is_name_start(b: u8) -> bool {
    (b >= b'A' && b <= b'Z') || (b >= b'a' && b <= b'z') || b == b'_'
}

/// ASCII XML name bytes, without `:`.
pub(crate) fn is_name_byte(b: u8) -> bool {
    is_name_start(b) || (b >= b'0' && b <= b'9') || b == b'-' || b == b'.'
}

pub(crate) fn is_xml_space(b: u8) -> bool {
    b == b' ' || b == b'\t' || b == b'\n' || b == b'\r'
}

/// The first index at or after `i` that does not hold a name byte (or `b.len()`).
pub(crate) fn skip_name_bytes(b: &[u8], i: usize) -> usize {
    let mut j = i;
    while j < b.len() && is_name_byte(b[j]) {
        j += 1;
    }
    j
}

/// The first index at or after `i` that does not hold whitespace (or `b.len()`).
pub(crate) fn skip_spaces(b: &[u8], i: usize) -> usize {
    let mut j = i;
    while j < b.len() && is_xml_space(b[j]) {
        j += 1;
    }
    j
}

/// The first index at or after `i` that holds `<` (or `b.len()`).
pub(crate) fn find_lt(b: &[u8], i: usize) -> usize {
    let mut j = i;
    while j < b.len() && b[j] != b'<' {
        j += 1;
    }
    j
}

/// Whether character data `b[..end]` has, at `i`, a character `xmlparser` rejects (a control
/// character other than whitespace, U+FFFE or U+FFFF) or the start of `]]>`. Needs `i < end`
/// and `end <= b.len()`.
pub(crate) fn bad_at(b: &[u8], i: usize, end: usize) -> bool {
    let c = b[i];
    if c < 0x20 && !is_xml_space(c) {
        return true;
    }
    // `end - i > 2` is `i + 2 < end` without the overflow.
    if c == 0xEF && end - i > 2 && b[i + 1] == 0xBF && b[i + 2] >= 0xBE {
        return true;
    }
    if c == b']' && end - i > 2 && b[i + 1] == b']' && b[i + 2] == b'>' {
        return true;
    }
    false
}

/// Whether `b[start..end]` is character data the fast path accepts. Needs `end <= b.len()`.
pub(crate) fn text_ok(b: &[u8], start: usize, end: usize) -> bool {
    let mut i = start;
    while i < end {
        if bad_at(b, i, end) {
            return false;
        }
        i += 1;
    }
    true
}

/// Reads the token at `pos`, with `depth` elements open. `pos` must be at most `b.len()`.
pub(crate) fn scan(b: &[u8], pos: usize, depth: usize) -> Step {
    let n = b.len();
    if depth == 0 {
        // After the root element only whitespace is accepted.
        if skip_spaces(b, pos) >= n {
            return Step::End;
        }
        return Step::Unsupported;
    }
    if pos >= n {
        return Step::End;
    }
    if b[pos] != b'<' {
        let end = find_lt(b, pos);
        if text_ok(b, pos, end) {
            return Step::Text { end };
        }
        return Step::Unsupported;
    }
    // `n - pos < 2` is `pos + 1 >= n` without the overflow.
    if n - pos < 2 {
        return Step::Unsupported;
    }
    if b[pos + 1] == b'/' {
        let name_start = pos + 2;
        if name_start >= n || !is_name_start(b[name_start]) {
            return Step::Unsupported;
        }
        let name_end = skip_name_bytes(b, name_start + 1);
        if name_end >= n || b[name_end] != b'>' {
            return Step::Unsupported;
        }
        return Step::Close {
            name_start,
            name_end,
            next: name_end + 1,
        };
    }
    let name_start = pos + 1;
    if !is_name_start(b[name_start]) {
        return Step::Unsupported;
    }
    let name_end = skip_name_bytes(b, name_start + 1);
    if name_end < n && b[name_end] == b'>' {
        return Step::Open {
            name_start,
            name_end,
            next: name_end + 1,
        };
    }
    if name_end < n && b[name_end] == b'/' && n - name_end > 1 && b[name_end + 1] == b'>' {
        return Step::Empty {
            name_start,
            name_end,
            next: name_end + 2,
        };
    }
    Step::Unsupported
}
