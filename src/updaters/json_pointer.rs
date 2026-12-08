//! String values in JSON files, located by JSON pointer (RFC 6901).
//!
//! A small scanner walks the document and records the byte span of the target string;
//! nothing is re-serialized, so formatting, key order, and number spelling survive.

use std::ops::Range;

use super::{FileUpdater, UpdateError, escape_quoted, splice};

/// Replaces the content of the string literal a JSON pointer such as `/version`
/// points to. When an object repeats a key, only its first occurrence is followed.
pub struct JsonUpdater {
    pub pointer: String,
}

impl FileUpdater for JsonUpdater {
    fn update(&self, content: &str, version: &str) -> Result<String, UpdateError> {
        let tokens: Vec<String> = self
            .pointer
            .split('/')
            .skip(1)
            .map(|token| token.replace("~1", "/").replace("~0", "~"))
            .collect();
        let mut scanner = Scanner {
            src: content,
            pos: 0,
            depth: 0,
        };
        let found = scanner.document(&tokens).map_err(|error| match error {
            ScanError::NotAString => UpdateError::Parse {
                message: format!("JSON pointer `{}` does not point to a string", self.pointer),
            },
            ScanError::Invalid { pos, expected } => UpdateError::Parse {
                message: format!("invalid JSON at byte {pos}: expected {expected}"),
            },
            ScanError::TooDeep { pos } => UpdateError::Parse {
                message: format!("JSON at byte {pos} is nested deeper than {MAX_DEPTH} levels"),
            },
        })?;
        let span = found.ok_or_else(|| UpdateError::NotFound {
            locator: format!("JSON pointer `{}`", self.pointer),
        })?;
        Ok(splice(content, span, &escape_quoted(version)))
    }
}

/// Deepest nesting of objects and arrays the scanner accepts.
const MAX_DEPTH: usize = 128;

enum ScanError {
    NotAString,
    Invalid { pos: usize, expected: &'static str },
    TooDeep { pos: usize },
}

struct Scanner<'a> {
    src: &'a str,
    pos: usize,
    /// Number of objects and arrays the cursor is inside.
    depth: usize,
}

impl Scanner<'_> {
    /// Scans the whole document and returns the content span of the string at `path`.
    fn document(&mut self, path: &[String]) -> Result<Option<Range<usize>>, ScanError> {
        if self.src.starts_with('\u{feff}') {
            self.pos = '\u{feff}'.len_utf8();
        }
        let found = self.value(Some(path))?;
        self.skip_whitespace();
        if self.pos != self.src.len() {
            return Err(self.invalid("end of input"));
        }
        Ok(found)
    }

    /// Scans one value. `path` is `None` off the target path, `Some([])` for the target
    /// itself, and the remaining pointer tokens otherwise.
    fn value(&mut self, path: Option<&[String]>) -> Result<Option<Range<usize>>, ScanError> {
        self.skip_whitespace();
        let is_target = path.is_some_and(<[String]>::is_empty);
        match self.peek() {
            Some('"') => {
                let (_, span) = self.string()?;
                Ok(is_target.then_some(span))
            }
            _ if is_target => {
                // A syntax error in the target is the more useful report.
                self.value(None)?;
                Err(ScanError::NotAString)
            }
            Some('{') => self.nested(|scanner| scanner.object(path)),
            Some('[') => self.nested(|scanner| scanner.array(path)),
            Some('t') => self.literal("true"),
            Some('f') => self.literal("false"),
            Some('n') => self.literal("null"),
            Some('-' | '0'..='9') => self.number(),
            _ => Err(self.invalid("a value")),
        }
    }

    /// Runs `scan` one nesting level deeper, failing beyond [`MAX_DEPTH`].
    fn nested(
        &mut self,
        scan: impl FnOnce(&mut Self) -> Result<Option<Range<usize>>, ScanError>,
    ) -> Result<Option<Range<usize>>, ScanError> {
        if self.depth == MAX_DEPTH {
            return Err(ScanError::TooDeep { pos: self.pos });
        }
        self.depth += 1;
        let result = scan(self);
        self.depth -= 1;
        result
    }

    fn object(&mut self, path: Option<&[String]>) -> Result<Option<Range<usize>>, ScanError> {
        self.pos += 1;
        let mut found = None;
        let mut followed_key = false;
        self.skip_whitespace();
        if self.eat('}') {
            return Ok(None);
        }
        loop {
            self.skip_whitespace();
            if self.peek() != Some('"') {
                return Err(self.invalid("an object key"));
            }
            let (key, _) = self.string()?;
            self.skip_whitespace();
            if !self.eat(':') {
                return Err(self.invalid("`:`"));
            }
            let child = match path.and_then(<[String]>::split_first) {
                Some((head, rest)) if !followed_key && *head == key => {
                    followed_key = true;
                    Some(rest)
                }
                _ => None,
            };
            let result = self.value(child)?;
            found = found.or(result);
            if !self.separator('}')? {
                return Ok(found);
            }
        }
    }

    fn array(&mut self, path: Option<&[String]>) -> Result<Option<Range<usize>>, ScanError> {
        self.pos += 1;
        let mut found = None;
        self.skip_whitespace();
        if self.eat(']') {
            return Ok(None);
        }
        let target = path
            .and_then(<[String]>::split_first)
            .and_then(|(head, rest)| {
                let canonical = head == "0" || !head.starts_with('0');
                let index = head
                    .parse::<usize>()
                    .ok()
                    .filter(|_| canonical && head.bytes().all(|b| b.is_ascii_digit()))?;
                Some((index, rest))
            });
        let mut index = 0;
        loop {
            let child = target
                .filter(|(wanted, _)| *wanted == index)
                .map(|(_, rest)| rest);
            let result = self.value(child)?;
            found = found.or(result);
            index += 1;
            if !self.separator(']')? {
                return Ok(found);
            }
        }
    }

    /// After a member or element: `true` on `,`, `false` on the closing bracket.
    fn separator(&mut self, close: char) -> Result<bool, ScanError> {
        self.skip_whitespace();
        if self.eat(',') {
            Ok(true)
        } else if self.eat(close) {
            Ok(false)
        } else {
            Err(self.invalid(if close == '}' {
                "`,` or `}`"
            } else {
                "`,` or `]`"
            }))
        }
    }

    /// Scans a string literal at the cursor. Returns its decoded value and the byte span
    /// of its content between the quotes.
    fn string(&mut self) -> Result<(String, Range<usize>), ScanError> {
        self.pos += 1;
        let start = self.pos;
        let mut decoded = String::new();
        loop {
            let c = self.peek().ok_or_else(|| self.invalid("`\"`"))?;
            match c {
                '"' => {
                    let span = start..self.pos;
                    self.pos += 1;
                    return Ok((decoded, span));
                }
                '\\' => {
                    self.pos += 1;
                    decoded.push(self.escape()?);
                }
                c if c < ' ' => return Err(self.invalid("an escaped control character")),
                c => {
                    self.pos += c.len_utf8();
                    decoded.push(c);
                }
            }
        }
    }

    /// Decodes the escape sequence after a backslash. Lone surrogates, which JSON
    /// allows, decode to U+FFFD.
    fn escape(&mut self) -> Result<char, ScanError> {
        let c = self
            .peek()
            .ok_or_else(|| self.invalid("an escape sequence"))?;
        self.pos += 1;
        Ok(match c {
            '"' => '"',
            '\\' => '\\',
            '/' => '/',
            'b' => '\u{8}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'u' => {
                let code = self.hex4(self.pos)?;
                self.pos += 4;
                let low = self.src[self.pos..]
                    .strip_prefix("\\u")
                    .and_then(|_| self.hex4(self.pos + 2).ok())
                    .filter(|low| (0xDC00..0xE000).contains(low));
                match low {
                    Some(low) if (0xD800..0xDC00).contains(&code) => {
                        self.pos += 6;
                        let pair = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                        char::from_u32(pair).unwrap_or(char::REPLACEMENT_CHARACTER)
                    }
                    _ => char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER),
                }
            }
            _ => {
                self.pos -= 1;
                return Err(self.invalid("an escape sequence"));
            }
        })
    }

    /// The four hex digits at `pos`.
    fn hex4(&self, pos: usize) -> Result<u32, ScanError> {
        self.src
            .get(pos..pos + 4)
            .filter(|digits| digits.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|digits| u32::from_str_radix(digits, 16).ok())
            .ok_or(ScanError::Invalid {
                pos,
                expected: "four hex digits",
            })
    }

    fn literal(&mut self, word: &'static str) -> Result<Option<Range<usize>>, ScanError> {
        if self.src[self.pos..].starts_with(word) {
            self.pos += word.len();
            Ok(None)
        } else {
            Err(self.invalid(word))
        }
    }

    /// Skips a number: `-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?`.
    fn number(&mut self) -> Result<Option<Range<usize>>, ScanError> {
        self.eat('-');
        if !self.eat('0') && !self.digits() {
            return Err(self.invalid("a digit"));
        }
        if self.eat('.') && !self.digits() {
            return Err(self.invalid("a digit"));
        }
        if self.eat('e') || self.eat('E') {
            if !self.eat('+') {
                self.eat('-');
            }
            if !self.digits() {
                return Err(self.invalid("a digit"));
            }
        }
        Ok(None)
    }

    /// Skips ASCII digits; `false` if there were none.
    fn digits(&mut self) -> bool {
        let rest = &self.src[self.pos..];
        let len = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        self.pos += len;
        len > 0
    }

    fn skip_whitespace(&mut self) {
        let rest = &self.src[self.pos..];
        self.pos += rest.len() - rest.trim_start_matches([' ', '\t', '\n', '\r']).len();
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn eat(&mut self, c: char) -> bool {
        let matches = self.peek() == Some(c);
        if matches {
            self.pos += c.len_utf8();
        }
        matches
    }

    fn invalid(&self, expected: &'static str) -> ScanError {
        ScanError::Invalid {
            pos: self.pos,
            expected,
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn updater(pointer: &str) -> JsonUpdater {
        JsonUpdater {
            pointer: pointer.into(),
        }
    }

    const PACKAGE_JSON: &str = r#"{
  "name": "@example/web",
  "private": true,
  "scripts": { "build": "vite build", "version": "echo \"version\" > /dev/null" },
  "engines": {"node":">=20"},
  "dependencies": {
    "react": "^18.3.1",
    "version": "1.0.0"
  },
  "files": ["dist", {"version": "0.0.1"}],
  "size": -1.5e+3,
  "version"  :  "1.4.2",
  "description": "Ünïcödé \ud83d\ude80 and \"quotes\"",
  "nested": {"a/b": {"m~n": ["x", "0.0.0"]}},
  "version": "9.9.9"
}
"#;

    #[test]
    fn replaces_the_top_level_version_in_package_json() {
        assert_eq!(
            updater("/version").update(PACKAGE_JSON, "1.5.0-rc.1"),
            Ok(r#"{
  "name": "@example/web",
  "private": true,
  "scripts": { "build": "vite build", "version": "echo \"version\" > /dev/null" },
  "engines": {"node":">=20"},
  "dependencies": {
    "react": "^18.3.1",
    "version": "1.0.0"
  },
  "files": ["dist", {"version": "0.0.1"}],
  "size": -1.5e+3,
  "version"  :  "1.5.0-rc.1",
  "description": "Ünïcödé \ud83d\ude80 and \"quotes\"",
  "nested": {"a/b": {"m~n": ["x", "0.0.0"]}},
  "version": "9.9.9"
}
"#
            .to_owned())
        );
    }

    #[test]
    fn follows_nested_pointers_with_escaped_tokens_and_array_indices() {
        let cases = [
            (
                "/dependencies/version",
                r#"{"version": "1.0.0", "dependencies": {"version": "1.0.0"}}"#,
                r#"{"version": "1.0.0", "dependencies": {"version": "2.0.0"}}"#,
            ),
            (
                "/files/1/version",
                r#"{"files": [{"version": "1.0.0"}, {"version": "1.0.0"}]}"#,
                r#"{"files": [{"version": "1.0.0"}, {"version": "2.0.0"}]}"#,
            ),
            (
                "/a~1b/m~0n/0",
                r#"{"a": {"m~n": ["1.0.0"]}, "a/b": {"m~n": ["1.0.0"]}}"#,
                r#"{"a": {"m~n": ["1.0.0"]}, "a/b": {"m~n": ["2.0.0"]}}"#,
            ),
            (
                "/version",
                "\u{feff}{\"version\" : \"1.0.0\", \"version\": \"1.0.0\"}",
                "\u{feff}{\"version\" : \"2.0.0\", \"version\": \"1.0.0\"}",
            ),
        ];
        let results = cases.map(|(pointer, content, _)| updater(pointer).update(content, "2.0.0"));
        assert_eq!(
            results,
            cases.map(|(_, _, expected)| Ok(expected.to_owned()))
        );
    }

    #[test]
    fn keeps_crlf_line_endings() {
        assert_eq!(
            updater("/version").update("{\r\n  \"version\": \"1.0.0\"\r\n}\r\n", "2.0.0"),
            Ok("{\r\n  \"version\": \"2.0.0\"\r\n}\r\n".to_owned())
        );
    }

    #[test]
    fn reports_a_missing_key() {
        assert_eq!(
            updater("/version").update(r#"{"name": "x"}"#, "2.0.0"),
            Err(UpdateError::NotFound {
                locator: "JSON pointer `/version`".into()
            })
        );
    }

    #[test]
    fn reports_an_array_index_out_of_range() {
        assert_eq!(
            updater("/files/1").update(r#"{"files": ["a"]}"#, "2.0.0"),
            Err(UpdateError::NotFound {
                locator: "JSON pointer `/files/1`".into()
            })
        );
    }

    #[test]
    fn does_not_read_an_index_with_a_leading_zero() {
        assert_eq!(
            updater("/files/01").update(r#"{"files": ["a", "b"]}"#, "2.0.0"),
            Err(UpdateError::NotFound {
                locator: "JSON pointer `/files/01`".into()
            })
        );
    }

    #[test]
    fn reports_a_pointer_through_a_string() {
        assert_eq!(
            updater("/name/version").update(r#"{"name": "x"}"#, "2.0.0"),
            Err(UpdateError::NotFound {
                locator: "JSON pointer `/name/version`".into()
            })
        );
    }

    #[test]
    fn follows_only_the_first_occurrence_of_a_repeated_key() {
        assert_eq!(
            updater("/a/version")
                .update(r#"{"a": {"x": "1"}, "a": {"version": "1.0.0"}}"#, "2.0.0"),
            Err(UpdateError::NotFound {
                locator: "JSON pointer `/a/version`".into()
            })
        );
    }

    #[test]
    fn rejects_a_target_that_is_not_a_string() {
        assert_eq!(
            updater("/version").update(r#"{"version": {"major": 1}}"#, "2.0.0"),
            Err(UpdateError::Parse {
                message: "JSON pointer `/version` does not point to a string".into()
            })
        );
    }

    #[test]
    fn reports_a_syntax_error_in_the_target_before_its_type() {
        assert_eq!(
            updater("/version").update(r#"{"version": {"major": 01}}"#, "2.0.0"),
            Err(UpdateError::Parse {
                message: "invalid JSON at byte 23: expected `,` or `}`".into()
            })
        );
    }

    #[test]
    fn rejects_a_trailing_comma() {
        assert_eq!(
            updater("/version").update(r#"{"version": "1.0.0",}"#, "2.0.0"),
            Err(UpdateError::Parse {
                message: "invalid JSON at byte 20: expected an object key".into()
            })
        );
    }

    #[test]
    fn accepts_only_numbers_of_the_json_grammar() {
        let cases = [
            (
                r#"{"a": 1.5e-3, "version": "1"}"#,
                Ok(r#"{"a": 1.5e-3, "version": "2.0.0"}"#.to_owned()),
            ),
            (
                r#"{"a": -0, "version": "1"}"#,
                Ok(r#"{"a": -0, "version": "2.0.0"}"#.to_owned()),
            ),
            (
                r#"{"a": 01, "version": "1"}"#,
                Err(UpdateError::Parse {
                    message: "invalid JSON at byte 7: expected `,` or `}`".into(),
                }),
            ),
            (
                r#"{"a": 1., "version": "1"}"#,
                Err(UpdateError::Parse {
                    message: "invalid JSON at byte 8: expected a digit".into(),
                }),
            ),
            (
                r#"{"a": .5, "version": "1"}"#,
                Err(UpdateError::Parse {
                    message: "invalid JSON at byte 6: expected a value".into(),
                }),
            ),
            (
                r#"{"a": 1e, "version": "1"}"#,
                Err(UpdateError::Parse {
                    message: "invalid JSON at byte 8: expected a digit".into(),
                }),
            ),
            (
                r#"{"a": +1, "version": "1"}"#,
                Err(UpdateError::Parse {
                    message: "invalid JSON at byte 6: expected a value".into(),
                }),
            ),
            (
                r#"{"a": -, "version": "1"}"#,
                Err(UpdateError::Parse {
                    message: "invalid JSON at byte 7: expected a digit".into(),
                }),
            ),
        ];
        let results = cases
            .clone()
            .map(|(content, _)| updater("/version").update(content, "2.0.0"));
        assert_eq!(results, cases.map(|(_, expected)| expected));
    }

    #[test]
    fn matches_keys_with_lone_surrogates_as_replacement_characters() {
        let cases = [
            (
                "/\u{fffd}A",
                r#"{"\ud800\u0041": "1.0.0"}"#,
                r#"{"\ud800\u0041": "2.0.0"}"#,
            ),
            (
                "/\u{fffd}",
                r#"{"\udc00": "1.0.0"}"#,
                r#"{"\udc00": "2.0.0"}"#,
            ),
        ];
        let results = cases.map(|(pointer, content, _)| updater(pointer).update(content, "2.0.0"));
        assert_eq!(
            results,
            cases.map(|(_, _, expected)| Ok(expected.to_owned()))
        );
    }

    #[test]
    fn accepts_128_levels_of_nesting() {
        let content = format!(
            r#"{{"version": "1.0.0", "deep": {}{}}}"#,
            "[".repeat(127),
            "]".repeat(127)
        );
        let expected = format!(
            r#"{{"version": "2.0.0", "deep": {}{}}}"#,
            "[".repeat(127),
            "]".repeat(127)
        );
        assert_eq!(updater("/version").update(&content, "2.0.0"), Ok(expected));
    }

    #[test]
    fn rejects_nesting_deeper_than_128_levels() {
        let content = format!("{}{}", "[".repeat(129), "]".repeat(129));
        assert_eq!(
            updater("/0").update(&content, "2.0.0"),
            Err(UpdateError::Parse {
                message: "JSON at byte 128 is nested deeper than 128 levels".into()
            })
        );
    }
}
