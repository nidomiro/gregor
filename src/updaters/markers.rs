//! `gregor:version` line markers and `gregor:start`/`gregor:end` blocks in any text file.

use std::sync::LazyLock;

use regex::Regex;

use super::{FileUpdater, UpdateError};

const LINE_MARKER: &str = "gregor:version";
const BLOCK_START: &str = "gregor:start";
const BLOCK_END: &str = "gregor:end";

/// `major.minor[.patch]`, optionally followed by gregor's `-<channel>.<counter>`
/// pre-release. `major.minor` alone matches so that `{major}.{minor}` formats can be
/// found again on the next release. The pre-release must end in a number so that
/// suffixes such as `-x86_64` or `-linux-gnu.tar.gz` in file names are not taken for one.
/// [`is_standalone`] rejects matches that are only part of a longer dotted number.
static VERSION_LIKE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\d+\.\d+(?:\.\d+)?(?:-[0-9A-Za-z-]+\.\d+)?").expect("valid regex")
});

/// Replaces every version-like token on lines containing `gregor:version` and on the
/// lines strictly between a `gregor:start` line and the next `gregor:end` line.
pub struct MarkersUpdater;

impl FileUpdater for MarkersUpdater {
    fn update(&self, content: &str, version: &str) -> Result<String, UpdateError> {
        let mut updated = String::with_capacity(content.len());
        let mut any_marker = false;
        let mut replaced = 0;
        // Line number of the open `gregor:start`, if inside a block.
        let mut open_block: Option<usize> = None;
        for (index, line) in content.split_inclusive('\n').enumerate() {
            let number = index + 1;
            let starts = line.contains(BLOCK_START);
            let ends = line.contains(BLOCK_END);
            if starts && ends {
                return Err(UpdateError::Parse {
                    message: format!(
                        "`{BLOCK_START}` and `{BLOCK_END}` on line {number} must be on separate lines"
                    ),
                });
            }
            if starts {
                if let Some(open) = open_block {
                    return Err(UpdateError::Parse {
                        message: format!(
                            "`{BLOCK_START}` on line {number} inside the block opened on line {open}"
                        ),
                    });
                }
                open_block = Some(number);
            }
            let inside_block = open_block.is_some() && !starts && !ends;
            if ends && open_block.take().is_none() {
                return Err(UpdateError::Parse {
                    message: format!("`{BLOCK_END}` on line {number} without `{BLOCK_START}`"),
                });
            }
            let line_marker = line.contains(LINE_MARKER);
            any_marker |= starts || line_marker;
            if line_marker || inside_block {
                replaced += replace_versions(line, version, &mut updated);
            } else {
                updated.push_str(line);
            }
        }
        if let Some(open) = open_block {
            return Err(UpdateError::Parse {
                message: format!("`{BLOCK_START}` on line {open} has no `{BLOCK_END}`"),
            });
        }
        if !any_marker || replaced == 0 {
            return Err(UpdateError::NotFound {
                locator: if any_marker {
                    "version at gregor markers".into()
                } else {
                    format!("`{LINE_MARKER}` or `{BLOCK_START}` marker")
                },
            });
        }
        Ok(updated)
    }
}

/// Appends `line` to `out` with every version-like token replaced; returns the number
/// of replaced tokens.
fn replace_versions(line: &str, version: &str, out: &mut String) -> usize {
    let mut last = 0;
    let mut count = 0;
    let mut search_from = 0;
    while let Some(token) = VERSION_LIKE.find_at(line, search_from) {
        if is_standalone(line, token.range()) {
            out.push_str(&line[last..token.start()]);
            out.push_str(version);
            last = token.end();
            count += 1;
            search_from = token.end();
        } else {
            // Matches inside the rejected number start after a digit or dot and are
            // rejected as well.
            search_from = token.start() + 1;
        }
    }
    out.push_str(&line[last..]);
    count
}

/// Whether `span` of `line` is a whole version rather than part of a longer number such
/// as `1.0.0.1` or `1.0.0+build.5`: not preceded by a digit or `.`, and not followed by a
/// digit, `.<digit>`, or `+`.
fn is_standalone(line: &str, span: std::ops::Range<usize>) -> bool {
    let before = line[..span.start].chars().next_back();
    let after = &line[span.end..];
    let continues = after.starts_with(|c: char| c.is_ascii_digit() || c == '+')
        || after
            .strip_prefix('.')
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
    !matches!(before, Some('0'..='9' | '.')) && !continues
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const README: &str = r#"# demo

Current release: 1.4.2 <!-- gregor:version -->
Released 2024-05-01. Requires Java 21.0.2.

<!-- gregor:start -->
```kotlin
dependencies {
    implementation("com.example:demo:1.4.2")
}
```

Download `demo-1.4.2-x86_64-unknown-linux-gnu.tar.gz` or `demo-1.4.2-rc.1-aarch64.zip`.
<!-- gregor:end -->

Changelog for 1.4.2 lives on GitHub.
"#;

    #[test]
    fn replaces_versions_on_marker_lines_and_in_blocks() {
        assert_eq!(
            MarkersUpdater.update(README, "1.5.0-rc.1"),
            Ok(r#"# demo

Current release: 1.5.0-rc.1 <!-- gregor:version -->
Released 2024-05-01. Requires Java 21.0.2.

<!-- gregor:start -->
```kotlin
dependencies {
    implementation("com.example:demo:1.5.0-rc.1")
}
```

Download `demo-1.5.0-rc.1-x86_64-unknown-linux-gnu.tar.gz` or `demo-1.5.0-rc.1-aarch64.zip`.
<!-- gregor:end -->

Changelog for 1.4.2 lives on GitHub.
"#
            .to_owned())
        );
    }

    #[test]
    fn finds_major_minor_versions_again() {
        let content = "\
<!-- gregor:start -->
```toml
gregor = \"1.4\"
```
<!-- gregor:end -->
";
        assert_eq!(
            MarkersUpdater.update(content, "1.5"),
            Ok("\
<!-- gregor:start -->
```toml
gregor = \"1.5\"
```
<!-- gregor:end -->
"
            .to_owned())
        );
    }

    #[test]
    fn replaces_only_whole_versions() {
        let cases = [
            (
                "1.4.2 (build 1.0.0.1) <!-- gregor:version -->\n",
                "2.0.0 (build 1.0.0.1) <!-- gregor:version -->\n",
            ),
            (
                "1.4.2+build.5 or 1.4.2 <!-- gregor:version -->\n",
                "1.4.2+build.5 or 2.0.0 <!-- gregor:version -->\n",
            ),
            (
                "10.1.4.2 or 1.4.2 <!-- gregor:version -->\n",
                "10.1.4.2 or 2.0.0 <!-- gregor:version -->\n",
            ),
            (
                "1.4.2-rc.1.5 or 1.4.2-rc.1 <!-- gregor:version -->\n",
                "1.4.2-rc.1.5 or 2.0.0 <!-- gregor:version -->\n",
            ),
            (
                "demo-1.4.2-x86_64.tar.gz, v1.4 <!-- gregor:version -->\n",
                "demo-2.0.0-x86_64.tar.gz, v2.0.0 <!-- gregor:version -->\n",
            ),
        ];
        let results = cases.map(|(content, _)| MarkersUpdater.update(content, "2.0.0"));
        assert_eq!(results, cases.map(|(_, expected)| Ok(expected.to_owned())));
    }

    #[test]
    fn reports_a_file_without_markers() {
        assert_eq!(
            MarkersUpdater.update("Version 1.0.0, no markers.\n", "2.0.0"),
            Err(UpdateError::NotFound {
                locator: "`gregor:version` or `gregor:start` marker".into()
            })
        );
    }

    #[test]
    fn reports_markers_without_a_version() {
        assert_eq!(
            MarkersUpdater.update(
                "<!-- gregor:start -->\nno version here\n<!-- gregor:end -->\n",
                "2.0.0"
            ),
            Err(UpdateError::NotFound {
                locator: "version at gregor markers".into()
            })
        );
    }

    #[test]
    fn rejects_an_unclosed_block() {
        assert_eq!(
            MarkersUpdater.update("<!-- gregor:start -->\n1.0.0\n", "2.0.0"),
            Err(UpdateError::Parse {
                message: "`gregor:start` on line 1 has no `gregor:end`".into()
            })
        );
    }

    #[test]
    fn rejects_an_end_without_start() {
        assert_eq!(
            MarkersUpdater.update("1.0.0\n<!-- gregor:end -->\n", "2.0.0"),
            Err(UpdateError::Parse {
                message: "`gregor:end` on line 2 without `gregor:start`".into()
            })
        );
    }

    #[test]
    fn rejects_nested_blocks() {
        assert_eq!(
            MarkersUpdater.update(
                "<!-- gregor:start -->\n<!-- gregor:start -->\n1.0.0\n<!-- gregor:end -->\n",
                "2.0.0"
            ),
            Err(UpdateError::Parse {
                message: "`gregor:start` on line 2 inside the block opened on line 1".into()
            })
        );
    }

    #[test]
    fn rejects_start_and_end_on_one_line() {
        assert_eq!(
            MarkersUpdater.update("<!-- gregor:start --> 1.0.0 <!-- gregor:end -->\n", "2.0.0"),
            Err(UpdateError::Parse {
                message: "`gregor:start` and `gregor:end` on line 1 must be on separate lines"
                    .into()
            })
        );
    }
}
