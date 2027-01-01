/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

#[cfg(test)]
use std::borrow::Cow;

// Byte classes for XML character data escaping:
// 0 = safe byte (never needs escaping, never starts U+0085 or U+2028)
// 1 = ASCII character needing escape (&, ', ", <, >, \r, \n)
// 2 = 0xC2 (UTF-8 lead byte of U+0085 = [0xC2, 0x85])
// 3 = 0xE2 (UTF-8 lead byte of U+2028 = [0xE2, 0x80, 0xA8])
// UTF-8 continuation bytes are 0x80..=0xBF, so 0xC2 and 0xE2 only appear as lead bytes.
const ESCAPE_CLASS: [u8; 256] = {
    let mut table = [0u8; 256];
    table[b'&' as usize] = 1;
    table[b'\'' as usize] = 1;
    table[b'"' as usize] = 1;
    table[b'<' as usize] = 1;
    table[b'>' as usize] = 1;
    table[b'\r' as usize] = 1;
    table[b'\n' as usize] = 1;
    table[0xC2] = 2;
    table[0xE2] = 3;
    table
};

#[inline]
fn next_escape(bytes: &[u8], mut i: usize) -> Option<(usize, usize, &'static str)> {
    let len = bytes.len();
    while i < len {
        let b = bytes[i];
        match ESCAPE_CLASS[b as usize] {
            0 => i += 1,
            1 => {
                let rep = match b {
                    b'>' => "&gt;",
                    b'<' => "&lt;",
                    b'\'' => "&apos;",
                    b'"' => "&quot;",
                    b'&' => "&amp;",
                    b'\r' => "&#xD;",
                    b'\n' => "&#xA;",
                    _ => unreachable!(),
                };
                return Some((i, 1, rep));
            }
            2 => {
                if i + 1 < len && bytes[i + 1] == 0x85 {
                    return Some((i, 2, "&#x85;"));
                }
                i += 2;
            }
            _ => {
                if i + 2 < len && bytes[i + 1] == 0x80 && bytes[i + 2] == 0xA8 {
                    return Some((i, 3, "&#x2028;"));
                }
                i += 3;
            }
        }
    }
    None
}

/// Appends `s` to `out` with XML-special characters escaped, avoiding intermediate allocations.
pub(crate) fn write_escaped(s: &str, out: &mut String) {
    let bytes = s.as_bytes();
    let Some((mut idx, mut esc_len, mut rep)) = next_escape(bytes, 0) else {
        out.push_str(s);
        return;
    };
    let mut last = 0;
    loop {
        out.push_str(&s[last..idx]);
        out.push_str(rep);
        last = idx + esc_len;
        match next_escape(bytes, last) {
            Some((next_idx, next_len, next_rep)) => {
                idx = next_idx;
                esc_len = next_len;
                rep = next_rep;
            }
            None => break,
        }
    }
    out.push_str(&s[last..]);
}

#[cfg(test)]
pub(crate) fn escape(s: &str) -> Cow<'_, str> {
    let bytes = s.as_bytes();
    let Some((idx, esc_len, rep)) = next_escape(bytes, 0) else {
        return Cow::Borrowed(s);
    };
    let mut out = String::with_capacity(s.len() + rep.len());
    out.push_str(&s[..idx]);
    out.push_str(rep);
    write_escaped(&s[idx + esc_len..], &mut out);
    Cow::Owned(out)
}

#[cfg(test)]
mod test {
    use crate::escape::{escape, write_escaped};
    use proptest::proptest;
    use std::borrow::Cow;

    #[test]
    fn escape_basic() {
        let inp = "<helo>&\"'";
        assert_eq!(escape(inp), "&lt;helo&gt;&amp;&quot;&apos;");
    }

    #[test]
    fn escape_plain_borrowed_and_multibyte_near_misses() {
        // 0xC2 0xA3 = '£', 0xE2 0x82 0xAC = '€', 0xE2 0x80 0x94 = '—'
        let plain = "plain/s3/key £100 €200 — ok";
        assert!(matches!(escape(plain), Cow::Borrowed(_)));
        let mut buf = String::new();
        write_escaped(plain, &mut buf);
        assert_eq!(buf, plain);
    }

    #[test]
    fn every_escaped_ascii_byte_has_a_replacement() {
        for b in 0..0x80u8 {
            let s = char::from(b).to_string();
            let found = super::next_escape(s.as_bytes(), 0);
            assert_eq!(
                found.is_some(),
                super::ESCAPE_CLASS[usize::from(b)] == 1,
                "byte {b:#04x}"
            );
        }
    }

    /// A separate, one `char` at a time escaper to check `write_escaped` against.
    fn escape_char_by_char(s: &str) -> String {
        s.chars()
            .map(|c| match c {
                '&' => "&amp;".to_string(),
                '\'' => "&apos;".to_string(),
                '"' => "&quot;".to_string(),
                '<' => "&lt;".to_string(),
                '>' => "&gt;".to_string(),
                '\r' | '\n' | '\u{0085}' | '\u{2028}' => format!("&#x{:X};", u32::from(c)),
                other => other.to_string(),
            })
            .collect()
    }

    #[test]
    fn write_escaped_matches_char_by_char() {
        let cases = [
            "",
            "plain ascii 123",
            "<tag attr=\"v&1\">'a'\r\n\u{0085}\u{2028}€£—</tag>",
            "\u{0085}",
            "\u{2028}",
            "prefix\u{0085}\u{2028}suffix",
        ];
        for c in cases {
            let mut buf = String::new();
            write_escaped(c, &mut buf);
            assert_eq!(buf, escape_char_by_char(c));
        }
    }

    #[test]
    fn escape_eol_encoding_sep() {
        let test_cases = vec![
            ("CiAK", "&#xA; &#xA;"),                                      // '\n \n'
            ("YQ0KIGIKIGMN", "a&#xD;&#xA; b&#xA; c&#xD;"),                // 'a\r\n b\n c\r'
            ("YQ3ChSBiwoU", "a&#xD;&#x85; b&#x85;"),                      // 'a\r\u0085 b\u0085'
            ("YQ3igKggYsKFIGPigKg=", "a&#xD;&#x2028; b&#x85; c&#x2028;"), // 'a\r\u2028 b\u0085 c\u2028'
        ];
        for (base64_encoded, expected_xml_output) in test_cases {
            let bytes = base64::decode(base64_encoded).expect("valid base64");
            let input = String::from_utf8(bytes).expect("valid utf-8");
            assert_eq!(escape(&input), expected_xml_output);
        }
    }

    proptest! {
        /// Test that arbitrary strings round trip after being escaped and unescaped
        #[test]
        fn round_trip(s: String) {
            let encoded = escape(&s);
            let decoded = crate::unescape::unescape(&encoded).expect("encoded should be valid decoded");
            assert_eq!(decoded, s);
            let mut buf = String::new();
            write_escaped(&s, &mut buf);
            assert_eq!(buf, escape_char_by_char(&s));
        }

        /// Strings made of the ASCII escapes and of the characters next to the multi-byte ones.
        #[test]
        fn write_escaped_near_escapes(
            s in "[a<>&'\"\r\n\t\u{80}-\u{bf}\u{2000}-\u{20ff}£€—]{0,64}"
        ) {
            let mut buf = String::new();
            write_escaped(&s, &mut buf);
            assert_eq!(buf, escape_char_by_char(&s));
        }
    }
}
