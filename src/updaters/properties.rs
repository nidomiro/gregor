//! `key=value` lines of Java properties files.

use std::ops::Range;

use super::{FileUpdater, UpdateError, splice};

/// Replaces the value of the `key=value`, `key = value`, `key: value`, or `key value`
/// line with the given key. Comment lines (`#`, `!`) and continuation lines are skipped.
/// Keys with escapes (`\=`, `\:`, `\ `) cannot be addressed. A key assigned more than
/// once is ambiguous and fails, as does a matched value that continues on the next line.
pub struct PropertiesUpdater {
    pub key: String,
}

impl FileUpdater for PropertiesUpdater {
    fn update(&self, content: &str, version: &str) -> Result<String, UpdateError> {
        // Line number and byte span of the value of the first matching line.
        let mut found: Option<(usize, Range<usize>)> = None;
        let mut line_start = 0;
        let mut continues_previous = false;
        for (index, line) in content.split_inclusive('\n').enumerate() {
            let number = index + 1;
            let (bom, text) = match line.strip_prefix('\u{feff}') {
                Some(rest) if index == 0 => ('\u{feff}'.len_utf8(), rest),
                _ => (0, line),
            };
            let is_continuation = continues_previous;
            let is_comment = !is_continuation && text.trim_start().starts_with(['#', '!']);
            continues_previous = !is_comment && ends_with_unescaped_backslash(text);
            if is_continuation || is_comment {
                line_start += line.len();
                continue;
            }
            if let Some(value) = value_span(text, &self.key) {
                if let Some((first, _)) = found {
                    return Err(UpdateError::Parse {
                        message: format!(
                            "property `{}` is assigned more than once (lines {first} and {number})",
                            self.key
                        ),
                    });
                }
                if continues_previous {
                    return Err(UpdateError::Parse {
                        message: format!(
                            "property `{}` on line {number} continues on the next line, which is not supported",
                            self.key
                        ),
                    });
                }
                let offset = line_start + bom;
                found = Some((number, offset + value.start..offset + value.end));
            }
            line_start += line.len();
        }
        let (_, span) = found.ok_or_else(|| UpdateError::NotFound {
            locator: format!("property `{}`", self.key),
        })?;
        Ok(splice(content, span, version))
    }
}

/// Whether `line` (with its line terminator) ends in an odd number of backslashes,
/// which continues the logical line on the next one.
fn ends_with_unescaped_backslash(line: &str) -> bool {
    let body = line.trim_end_matches(['\n', '\r']);
    let backslashes = body.len() - body.trim_end_matches('\\').len();
    backslashes % 2 == 1
}

/// Byte span of the value within `line` if the line assigns `key`. The span excludes
/// the separator, the whitespace around it, and trailing whitespace.
fn value_span(line: &str, key: &str) -> Option<Range<usize>> {
    let body = line.trim_end();
    let entry = body.trim_start();
    if entry.is_empty() {
        return None;
    }
    let key_end = entry
        .find(|c: char| c == '=' || c == ':' || c.is_whitespace())
        .unwrap_or(entry.len());
    if &entry[..key_end] != key {
        return None;
    }
    let after_key = entry[key_end..].trim_start();
    let after_separator = after_key
        .strip_prefix(['=', ':'])
        .unwrap_or(after_key)
        .trim_start();
    Some(body.len() - after_separator.len()..body.len())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn updater(key: &str) -> PropertiesUpdater {
        PropertiesUpdater { key: key.into() }
    }

    #[test]
    fn replaces_the_value_in_gradle_properties() {
        let content = "\
# Project coordinates
# version=0.0.1 is the first release
!version: 0.0.0
group=com.example

version = 1.2.3   
org.gradle.jvmargs=-Xmx2g -Dfile.encoding=UTF-8
kotlin.version=2.0.0
";
        assert_eq!(
            updater("version").update(content, "1.3.0-rc.1"),
            Ok("\
# Project coordinates
# version=0.0.1 is the first release
!version: 0.0.0
group=com.example

version = 1.3.0-rc.1   
org.gradle.jvmargs=-Xmx2g -Dfile.encoding=UTF-8
kotlin.version=2.0.0
"
            .to_owned())
        );
    }

    #[test]
    fn supports_all_separators_and_line_endings() {
        let cases = [
            ("version=1.0.0\n", "version=2.0.0\n"),
            ("version = 1.0.0\n", "version = 2.0.0\n"),
            ("version: 1.0.0\n", "version: 2.0.0\n"),
            ("  version\t1.0.0", "  version\t2.0.0"),
            ("version=1.0.0\r\nname=x\r\n", "version=2.0.0\r\nname=x\r\n"),
            ("version=\n", "version=2.0.0\n"),
        ];
        let results = cases.map(|(content, _)| updater("version").update(content, "2.0.0"));
        assert_eq!(results, cases.map(|(_, expected)| Ok(expected.to_owned())));
    }

    #[test]
    fn does_not_match_keys_with_the_same_prefix_or_comments() {
        assert_eq!(
            updater("version").update(
                "# version=1.0.0\n! version=1.0.0\nversionCode=3\nkotlin.version=2.0.0\n",
                "2.0.0"
            ),
            Err(UpdateError::NotFound {
                locator: "property `version`".into()
            })
        );
    }

    #[test]
    fn keeps_a_byte_order_mark_on_the_first_line() {
        assert_eq!(
            updater("version").update("\u{feff}version=1.0.0\n", "2.0.0"),
            Ok("\u{feff}version=2.0.0\n".to_owned())
        );
    }

    #[test]
    fn skips_continuation_lines_that_look_like_the_key() {
        assert_eq!(
            updater("version").update(
                "description=Bumps the \\\n  version=0.0.0 \\\n  of things\nversion=1.0.0\n",
                "2.0.0"
            ),
            Ok(
                "description=Bumps the \\\n  version=0.0.0 \\\n  of things\nversion=2.0.0\n"
                    .to_owned()
            )
        );
    }

    #[test]
    fn an_escaped_trailing_backslash_does_not_continue_the_line() {
        assert_eq!(
            updater("version").update("path=C:\\\\\nversion=1.0.0\n", "2.0.0"),
            Ok("path=C:\\\\\nversion=2.0.0\n".to_owned())
        );
    }

    #[test]
    fn rejects_a_key_assigned_twice() {
        assert_eq!(
            updater("version").update("version=1.0.0\ngroup=x\nversion = 1.1.0\n", "2.0.0"),
            Err(UpdateError::Parse {
                message: "property `version` is assigned more than once (lines 1 and 3)".into()
            })
        );
    }

    #[test]
    fn rejects_a_matched_value_that_continues_on_the_next_line() {
        assert_eq!(
            updater("version").update("version=1.0.\\\n  0\n", "2.0.0"),
            Err(UpdateError::Parse {
                message: "property `version` on line 1 continues on the next line, which is not supported".into()
            })
        );
    }
}
