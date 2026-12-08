//! String values in TOML files, located by dotted key path.

use super::{FileUpdater, UpdateError, escape_quoted, splice};

/// Replaces the content of the string at a dotted key path such as `package.version`.
/// Keys containing dots cannot be addressed. The document is parsed with spans and only
/// the bytes between the string's quotes are replaced.
pub struct TomlUpdater {
    pub key: String,
}

impl FileUpdater for TomlUpdater {
    fn update(&self, content: &str, version: &str) -> Result<String, UpdateError> {
        let document = toml_edit::Document::parse(content).map_err(|error| UpdateError::Parse {
            message: error.to_string(),
        })?;
        let mut item = document.as_item();
        let mut walked = Vec::new();
        for segment in self.key.split('.') {
            if item.is_array_of_tables() {
                return Err(UpdateError::Parse {
                    message: format!(
                        "TOML key `{}` goes through the array of tables `[[{}]]`, which is not supported",
                        self.key,
                        walked.join(".")
                    ),
                });
            }
            item = item
                .as_table_like()
                .and_then(|table| table.get(segment))
                .ok_or_else(|| UpdateError::NotFound {
                    locator: format!("TOML key `{}`", self.key),
                })?;
            walked.push(segment);
        }
        let not_a_string = || UpdateError::Parse {
            message: format!("TOML key `{}` is not a string", self.key),
        };
        let value = item
            .as_value()
            .filter(|value| value.is_str())
            .ok_or_else(not_a_string)?;
        let literal = value.span().ok_or_else(|| UpdateError::Parse {
            message: format!("no position for TOML key `{}`", self.key),
        })?;
        let raw = &content[literal.clone()];
        let delimiter = ["\"\"\"", "'''", "\"", "'"]
            .into_iter()
            .find(|delimiter| raw.starts_with(delimiter))
            .ok_or_else(not_a_string)?;
        let replacement = if delimiter.starts_with('"') {
            escape_quoted(version)
        } else if version.contains(|c: char| c == '\'' || c.is_control()) {
            return Err(UpdateError::Parse {
                message: format!(
                    "`{version}` cannot be written into the literal string at TOML key `{}`",
                    self.key
                ),
            });
        } else {
            version.to_owned()
        };
        let span = literal.start + delimiter.len()..literal.end - delimiter.len();
        Ok(splice(content, span, &replacement))
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn updater(key: &str) -> TomlUpdater {
        TomlUpdater { key: key.into() }
    }

    #[test]
    fn replaces_the_package_version_in_cargo_toml() {
        let content = r#"# Cargo manifest
[package]
name    =   "gregor"   # aligned
version =   "0.1.0"    # managed by gregor
edition = "2024"

[dependencies]
serde = { version = "1.0.229", features = ["derive"] }

[workspace.package]
version = "9.9.9"
"#;
        assert_eq!(
            updater("package.version").update(content, "0.2.0-beta.1"),
            Ok(r#"# Cargo manifest
[package]
name    =   "gregor"   # aligned
version =   "0.2.0-beta.1"    # managed by gregor
edition = "2024"

[dependencies]
serde = { version = "1.0.229", features = ["derive"] }

[workspace.package]
version = "9.9.9"
"#
            .to_owned())
        );
    }

    #[test]
    fn finds_dotted_and_inline_keys_and_keeps_the_quote_style() {
        let cases = [
            (
                "package.version = '1.0.0' # literal\n",
                "package.version = '2.0.0' # literal\n",
            ),
            (
                "package = { version = \"1.0.0\" }\n",
                "package = { version = \"2.0.0\" }\n",
            ),
            (
                "[package]\nversion = \"\"\"1.0.0\"\"\"\n",
                "[package]\nversion = \"\"\"2.0.0\"\"\"\n",
            ),
        ];
        let results = cases.map(|(content, _)| updater("package.version").update(content, "2.0.0"));
        assert_eq!(results, cases.map(|(_, expected)| Ok(expected.to_owned())));
    }

    #[test]
    fn escapes_the_replacement_in_basic_strings() {
        assert_eq!(
            updater("version").update("version = \"1\"\n", r#"a"b\c"#),
            Ok("version = \"a\\\"b\\\\c\"\n".to_owned())
        );
    }

    #[test]
    fn keeps_crlf_line_endings() {
        assert_eq!(
            updater("package.version").update(
                "[package]\r\nname = \"x\"\r\nversion = \"1.0.0\"\r\n",
                "2.0.0"
            ),
            Ok("[package]\r\nname = \"x\"\r\nversion = \"2.0.0\"\r\n".to_owned())
        );
    }

    #[test]
    fn reports_a_missing_key() {
        assert_eq!(
            updater("package.edition").update("[package]\nversion = \"1.0.0\"\n", "2.0.0"),
            Err(UpdateError::NotFound {
                locator: "TOML key `package.edition`".into()
            })
        );
    }

    #[test]
    fn reports_a_missing_table() {
        assert_eq!(
            updater("workspace.package.version")
                .update("[package]\nversion = \"1.0.0\"\n", "2.0.0"),
            Err(UpdateError::NotFound {
                locator: "TOML key `workspace.package.version`".into()
            })
        );
    }

    #[test]
    fn rejects_a_value_that_is_not_a_string() {
        assert_eq!(
            updater("package.version").update("[package]\nversion = 1\n", "2.0.0"),
            Err(UpdateError::Parse {
                message: "TOML key `package.version` is not a string".into()
            })
        );
    }

    #[test]
    fn rejects_a_path_through_an_array_of_tables() {
        assert_eq!(
            updater("bin.version").update("[[bin]]\nname = \"a\"\nversion = \"1.0.0\"\n", "2.0.0"),
            Err(UpdateError::Parse {
                message: "TOML key `bin.version` goes through the array of tables `[[bin]]`, which is not supported".into()
            })
        );
    }
}
