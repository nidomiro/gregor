//! `key=value` lines of Java properties files.

use super::{FileUpdater, UpdateError, splice};

/// Replaces the value of the first `key=value`, `key = value`, `key: value`, or
/// `key value` line with the given key. Comment lines (`#`, `!`) are skipped; escapes
/// and continuation lines are not interpreted.
pub struct PropertiesUpdater {
    pub key: String,
}

impl FileUpdater for PropertiesUpdater {
    fn update(&self, content: &str, version: &str) -> Result<String, UpdateError> {
        let mut line_start = 0;
        for line in content.split_inclusive('\n') {
            if let Some(value) = value_span(line, &self.key) {
                let span = line_start + value.start..line_start + value.end;
                return Ok(splice(content, span, version));
            }
            line_start += line.len();
        }
        Err(UpdateError::NotFound {
            locator: format!("property `{}`", self.key),
        })
    }
}

/// Byte span of the value within `line` if the line assigns `key`. The span excludes
/// the separator, the whitespace around it, and trailing whitespace.
fn value_span(line: &str, key: &str) -> Option<std::ops::Range<usize>> {
    let body = line.trim_end();
    let entry = body.trim_start();
    if entry.is_empty() || entry.starts_with(['#', '!']) {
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
}
