//! Generic fallback: a regex with a named group `version`.

use regex::Regex;

use super::{FileUpdater, UpdateError, splice};

/// Replaces the `version` group of the first match in which that group takes part.
pub struct RegexUpdater {
    pub pattern: String,
}

impl FileUpdater for RegexUpdater {
    fn update(&self, content: &str, version: &str) -> Result<String, UpdateError> {
        let regex = Regex::new(&self.pattern).map_err(|error| UpdateError::Parse {
            message: format!("invalid regex `{}`: {error}", self.pattern),
        })?;
        let group = regex
            .captures_iter(content)
            .find_map(|captures| captures.name("version"))
            .ok_or_else(|| UpdateError::NotFound {
                locator: format!("match of regex `{}`", self.pattern),
            })?;
        Ok(splice(content, group.range(), version))
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn updater(pattern: &str) -> RegexUpdater {
        RegexUpdater {
            pattern: pattern.into(),
        }
    }

    const BUILD_GRADLE_KTS: &str = r#"plugins {
    kotlin("jvm") version "2.0.0"
    id("org.springframework.boot") version "3.3.2"
}

group = "com.example"
// version = "0.0.0"
version = "1.4.2"

dependencies {
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-core:1.8.1")
}
"#;

    #[test]
    fn replaces_the_version_group_in_build_gradle_kts() {
        assert_eq!(
            updater(r#"(?m)^version = "(?<version>[^"]+)""#).update(BUILD_GRADLE_KTS, "1.5.0"),
            Ok(r#"plugins {
    kotlin("jvm") version "2.0.0"
    id("org.springframework.boot") version "3.3.2"
}

group = "com.example"
// version = "0.0.0"
version = "1.5.0"

dependencies {
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-core:1.8.1")
}
"#
            .to_owned())
        );
    }

    #[test]
    fn uses_the_first_match_where_the_group_takes_part() {
        assert_eq!(
            updater(r"v(?<version>\d+\.\d+\.\d+)?").update("see v, v1.0.0 and v1.0.0", "$2.0.0"),
            Ok("see v, v$2.0.0 and v1.0.0".to_owned())
        );
    }

    #[test]
    fn reports_no_match() {
        assert_eq!(
            updater(r#"(?m)^version = "(?<version>[^"]+)""#).update("version = 1.0.0\n", "2.0.0"),
            Err(UpdateError::NotFound {
                locator: r#"match of regex `(?m)^version = "(?<version>[^"]+)"`"#.into()
            })
        );
    }
}
