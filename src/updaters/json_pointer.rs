//! String values in JSON files, located by JSON pointer (RFC 6901).
//!
//! A small scanner walks the document and records the byte span of the target string;
//! nothing is re-serialized, so formatting, key order, and number spelling survive.

use std::ops::Range;

use super::{FileUpdater, UpdateError, escape_quoted, splice};

/// Replaces the content of the string literal a JSON pointer such as `/version`
/// points to. The first occurrence of a duplicated key wins.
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
        };
        let found = scanner.document(&tokens).map_err(|error| match error {
            ScanError::NotAString => UpdateError::Parse {
                message: format!("JSON pointer `{}` does not point to a string", self.pointer),
            },
            ScanError::Invalid { pos, expected } => UpdateError::Parse {
                message: format!("invalid JSON at byte {pos}: expected {expected}"),
            },
        })?;
        let span = found.ok_or_else(|| UpdateError::NotFound {
            locator: format!("JSON pointer `{}`", self.pointer),
        })?;
        Ok(splice(content, span, &escape_quoted(version)))
    }
}

enum ScanError {
    NotAString,
    Invalid { pos: usize, expected: &'static str },
}

struct Scanner<'a> {
    src: &'a str,
    pos: usize,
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
            _ if is_target => Err(ScanError::NotAString),
            Some('{') => self.object(path),
            Some('[') => self.array(path),
            Some('t') => self.literal("true"),
            Some('f') => self.literal("false"),
            Some('n') => self.literal("null"),
            Some('-' | '0'..='9') => self.number(),
            _ => Err(self.invalid("a value")),
        }
    }

    fn object(&mut self, path: Option<&[String]>) -> Result<Option<Range<usize>>, ScanError> {
        self.pos += 1;
        let mut found = None;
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
            let child = path
                .and_then(<[String]>::split_first)
                .filter(|(head, _)| found.is_none() && **head == key)
                .map(|(_, rest)| rest);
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

    /// Decodes the escape sequence after a backslash.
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
                let high = self.hex4()?;
                if (0xD800..0xDC00).contains(&high) {
                    if !self.src[self.pos..].starts_with("\\u") {
                        return Err(self.invalid("a low surrogate"));
                    }
                    self.pos += 2;
                    let low = self.hex4()?;
                    if !(0xDC00..0xE000).contains(&low) {
                        return Err(self.invalid("a low surrogate"));
                    }
                    let code = 0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00);
                    char::from_u32(code).ok_or_else(|| self.invalid("a unicode scalar"))?
                } else {
                    char::from_u32(high).ok_or_else(|| self.invalid("a unicode scalar"))?
                }
            }
            _ => {
                self.pos -= 1;
                return Err(self.invalid("an escape sequence"));
            }
        })
    }

    fn hex4(&mut self) -> Result<u32, ScanError> {
        let digits = self
            .src
            .get(self.pos..self.pos + 4)
            .filter(|digits| digits.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| self.invalid("four hex digits"))?;
        let code = u32::from_str_radix(digits, 16).map_err(|_| self.invalid("four hex digits"))?;
        self.pos += 4;
        Ok(code)
    }

    fn literal(&mut self, word: &'static str) -> Result<Option<Range<usize>>, ScanError> {
        if self.src[self.pos..].starts_with(word) {
            self.pos += word.len();
            Ok(None)
        } else {
            Err(self.invalid(word))
        }
    }

    /// Skips a number. Checks only its character set; the exact grammar does not matter
    /// for locating a string.
    fn number(&mut self) -> Result<Option<Range<usize>>, ScanError> {
        let rest = &self.src[self.pos..];
        let len = rest
            .find(|c: char| !matches!(c, '0'..='9' | '-' | '+' | '.' | 'e' | 'E'))
            .unwrap_or(rest.len());
        self.pos += len;
        Ok(None)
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
    fn reports_missing_pointers_non_strings_and_invalid_json() {
        assert_eq!(
            [
                updater("/missing").update(PACKAGE_JSON, "2.0.0"),
                updater("/files/2").update(PACKAGE_JSON, "2.0.0"),
                updater("/files/01").update(PACKAGE_JSON, "2.0.0"),
                updater("/name/version").update(PACKAGE_JSON, "2.0.0"),
                updater("/engines").update(PACKAGE_JSON, "2.0.0"),
                updater("/version").update(r#"{"version": "1.0.0",}"#, "2.0.0"),
            ],
            [
                Err(UpdateError::NotFound {
                    locator: "JSON pointer `/missing`".into()
                }),
                Err(UpdateError::NotFound {
                    locator: "JSON pointer `/files/2`".into()
                }),
                Err(UpdateError::NotFound {
                    locator: "JSON pointer `/files/01`".into()
                }),
                Err(UpdateError::NotFound {
                    locator: "JSON pointer `/name/version`".into()
                }),
                Err(UpdateError::Parse {
                    message: "JSON pointer `/engines` does not point to a string".into()
                }),
                Err(UpdateError::Parse {
                    message: "invalid JSON at byte 20: expected an object key".into()
                }),
            ]
        );
    }
}
