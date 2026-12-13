//! Redis console lines: splitting one line into the arguments of a command
//! the way redis-cli does (`sdssplitargs`).

use crate::error::{NcError, NcResult, codes};

/// Splits `line` into the arguments of one command, as redis-cli does
/// (`sdssplitargs`):
/// - whitespace (space, `\t`, `\n`, `\v`, `\f`, `\r`) separates arguments;
/// - `"…"` decodes `\n \r \t \b \a`, `\xHH` (two hex digits, any byte) and
///   `\c` for any other `c` (so `\\` and `\"`);
/// - `'…'` decodes only `\'`;
/// - quoted and bare parts run together into one argument (`a"b c"` is
///   `ab c`), but a closing quote must be followed by whitespace or the end.
///
/// An empty or blank line gives no arguments. An unbalanced quote fails with
/// `redis.parse_error`, `params.position` holding the UTF-16 offset of the
/// opening quote; a closing quote followed by more text fails the same way
/// with the offset of that text.
pub fn parse_command_line(line: &str) -> NcResult<Vec<Vec<u8>>> {
    let bytes = line.as_bytes();
    let error = |at: usize| {
        // `at` is the index of an ASCII quote or a char start: a boundary.
        NcError::new(codes::REDIS_PARSE_ERROR)
            .with_param("position", line[..at].encode_utf16().count())
    };
    let mut args = Vec::new();
    let mut i = 0;
    loop {
        while bytes.get(i).is_some_and(|&c| is_space(c)) {
            i += 1;
        }
        if i == bytes.len() {
            return Ok(args);
        }
        let mut arg = Vec::new();
        while let Some(&c) = bytes.get(i).filter(|&&c| !is_space(c)) {
            let open = i;
            i += 1;
            match c {
                b'"' => loop {
                    match *bytes.get(i).ok_or_else(|| error(open))? {
                        b'"' => {
                            i += 1;
                            break;
                        }
                        b'\\' => {
                            let escaped = *bytes.get(i + 1).ok_or_else(|| error(open))?;
                            let hex = bytes
                                .get(i + 2..i + 4)
                                .and_then(|h| Some(hex_digit(h[0])? << 4 | hex_digit(h[1])?));
                            match (escaped, hex) {
                                (b'x', Some(byte)) => {
                                    arg.push(byte);
                                    i += 4;
                                }
                                _ => {
                                    arg.push(unescape(escaped));
                                    i += 2;
                                }
                            }
                        }
                        other => {
                            arg.push(other);
                            i += 1;
                        }
                    }
                },
                b'\'' => loop {
                    match *bytes.get(i).ok_or_else(|| error(open))? {
                        b'\'' => {
                            i += 1;
                            break;
                        }
                        b'\\' if bytes.get(i + 1) == Some(&b'\'') => {
                            arg.push(b'\'');
                            i += 2;
                        }
                        other => {
                            arg.push(other);
                            i += 1;
                        }
                    }
                },
                other => {
                    arg.push(other);
                    continue;
                }
            }
            // A closing quote ends the argument.
            if bytes.get(i).is_some_and(|&c| !is_space(c)) {
                return Err(error(i));
            }
            break;
        }
        args.push(arg);
    }
}

/// C `isspace`.
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r')
}

fn hex_digit(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

/// The byte `\c` stands for inside double quotes.
fn unescape(c: u8) -> u8 {
    match c {
        b'n' => b'\n',
        b'r' => b'\r',
        b't' => b'\t',
        b'b' => 0x08,
        b'a' => 0x07,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn args(line: &str) -> Vec<Vec<u8>> {
        parse_command_line(line).unwrap()
    }

    fn v(parts: &[&[u8]]) -> Vec<Vec<u8>> {
        parts.iter().map(|p| p.to_vec()).collect()
    }

    /// The `params.position` of the parse error of `line`.
    fn error_position(line: &str) -> String {
        let err = parse_command_line(line).unwrap_err();
        assert_eq!(err.code, codes::REDIS_PARSE_ERROR, "{line}");
        err.params["position"].clone()
    }

    #[test]
    fn parse_quotes_and_escapes() {
        assert_eq!(
            parse_command_line(r#"SET "a b" "\xff\x00\n" 'it\'s'"#).unwrap(),
            vec![
                b"SET".to_vec(),
                b"a b".to_vec(),
                b"\xff\x00\n".to_vec(),
                b"it's".to_vec()
            ]
        );
        assert_eq!(
            parse_command_line(r#"GET "abc"#).unwrap_err().code,
            "redis.parse_error"
        );
        assert_eq!(
            parse_command_line(r#"GET "a"b"#).unwrap_err().code,
            "redis.parse_error"
        );
    }

    #[test]
    fn parse_empty_and_blank_lines() {
        assert!(args("").is_empty());
        assert!(args(" \t\r\n\x0b\x0c ").is_empty());
        assert_eq!(args("  get \t k  "), v(&[b"get", b"k"]));
        assert_eq!(args("PING"), v(&[b"PING"]));
    }

    #[test]
    fn parse_double_quote_escapes() {
        assert_eq!(args(r#""\n\r\t\b\a\\\"""#), v(&[b"\n\r\t\x08\x07\\\""]));
        // `\c` is `c`; `\x` without two hex digits is `x`.
        assert_eq!(args(r#""\q\xZZ\x4""#), v(&[b"qxZZx4"]));
        assert_eq!(args(r#""\x41\x6a\xFF""#), v(&[b"Aj\xff"]));
        // Text is kept as UTF-8 bytes, also after a backslash.
        assert_eq!(args(r#""é\😀""#), v(&["é😀".as_bytes()]));
        assert_eq!(args("é 😀"), v(&["é".as_bytes(), "😀".as_bytes()]));
    }

    #[test]
    fn parse_single_quotes_keep_backslashes() {
        assert_eq!(args(r"'a\nb'"), v(&[br"a\nb"]));
        assert_eq!(args(r"'a\\b'"), v(&[br"a\\b"]));
        assert_eq!(args(r"'\'' "), v(&[b"'"]));
        assert_eq!(args(r#"'say "hi"'"#), v(&[br#"say "hi""#]));
        assert_eq!(args(r#""it's""#), v(&[b"it's"]));
    }

    #[test]
    fn parse_quoted_parts_join_bare_text() {
        assert_eq!(args(r#"a"b c""#), v(&[b"ab c"]));
        assert_eq!(args(r#"x'y z' w"#), v(&[b"xy z", b"w"]));
        assert_eq!(args(r#""" '' x"#), v(&[b"", b"", b"x"]));
        assert_eq!(args("\"a\"\t'b'\n"), v(&[b"a", b"b"]));
    }

    #[test]
    fn parse_error_positions_are_utf16_offsets() {
        // Unbalanced: the opening quote.
        assert_eq!(error_position(r#"GET "abc"#), "4");
        assert_eq!(error_position("GET 'abc"), "4");
        assert_eq!(error_position(r#"SET é😀 "x"#), "8");
        // A trailing backslash leaves the quote open.
        assert_eq!(error_position(r#"GET "a\"#), "4");
        assert_eq!(error_position(r"GET 'a\'"), "4");
        // Text right after a closing quote: that text.
        assert_eq!(error_position(r#"GET "a"b"#), "7");
        assert_eq!(error_position(r#"GET 'a'"b""#), "7");
        assert_eq!(error_position(r#"😀 "a"😀"#), "6");
    }

    /// `arg` as one double-quoted redis-cli argument.
    fn quote(arg: &[u8]) -> String {
        let mut out = String::from("\"");
        for &b in arg {
            match b {
                b'"' | b'\\' => {
                    out.push('\\');
                    out.push(b as char);
                }
                0x20..=0x7e => out.push(b as char),
                _ => out.push_str(&format!("\\x{b:02x}")),
            }
        }
        out.push('"');
        out
    }

    proptest! {
        #[test]
        fn proptest_parse_never_panics(line in r#"[ a-z"'\\xfF0-9\t\n\r😀é]{0,40}"#) {
            match parse_command_line(&line) {
                Ok(parsed) => prop_assert!(parsed.len() <= line.len()),
                Err(e) => {
                    prop_assert_eq!(e.code.as_str(), codes::REDIS_PARSE_ERROR);
                    let position: usize = e.params["position"].parse().unwrap();
                    prop_assert!(position < line.encode_utf16().count());
                }
            }
        }

        #[test]
        fn proptest_parse_any_text_never_panics(line in "\\PC{0,60}") {
            let _ = parse_command_line(&line);
        }

        #[test]
        fn proptest_quoted_args_roundtrip(
            parts in prop::collection::vec(prop::collection::vec(any::<u8>(), 0..12), 0..6)
        ) {
            let line = parts.iter().map(|p| quote(p)).collect::<Vec<_>>().join(" ");
            prop_assert_eq!(parse_command_line(&line).unwrap(), parts);
        }
    }
}
