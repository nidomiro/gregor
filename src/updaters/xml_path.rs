//! Element text in XML files, located by absolute element path.

use quick_xml::Reader;
use quick_xml::events::Event;

use super::{FileUpdater, UpdateError, splice};

/// Replaces the text of the first element at an absolute path such as
/// `/project/version`. Element names are compared including their namespace prefix.
/// Whitespace around the text is kept.
pub struct XmlUpdater {
    pub path: String,
}

impl FileUpdater for XmlUpdater {
    fn update(&self, content: &str, version: &str) -> Result<String, UpdateError> {
        let segments: Vec<&str> = self.path.trim_start_matches('/').split('/').collect();
        let mut reader = Reader::from_str(content);
        // Number of open elements, and how many of them match the leading segments.
        let mut depth = 0;
        let mut matched = 0;
        loop {
            let event = reader
                .read_event()
                .map_err(|error| self.invalid(&reader, error))?;
            match event {
                Event::Start(start) => {
                    if matched == depth && segments[depth] == start.name().into_inner() {
                        matched += 1;
                    }
                    depth += 1;
                    if matched == segments.len() {
                        let span = self.text_span(&mut reader)?;
                        let text = &content[span.clone()];
                        let leading = text.len() - text.trim_start().len();
                        let trimmed = text.trim();
                        let start = span.start + leading;
                        return Ok(splice(
                            content,
                            start..start + trimmed.len(),
                            &quick_xml::escape::escape(version),
                        ));
                    }
                }
                Event::Empty(empty)
                    if matched == depth
                        && depth + 1 == segments.len()
                        && segments[depth] == empty.name().into_inner() =>
                {
                    return Err(UpdateError::Parse {
                        message: format!("XML element `{}` is empty (`<…/>`)", self.path),
                    });
                }
                Event::End(_) => {
                    if matched == depth {
                        matched -= 1;
                    }
                    depth -= 1;
                }
                Event::Eof => {
                    return Err(UpdateError::NotFound {
                        locator: format!("XML element `{}`", self.path),
                    });
                }
                _ => {}
            }
        }
    }
}

impl XmlUpdater {
    /// Span between the end of the just-read start tag and its end tag. Fails if the
    /// element contains anything but text.
    fn text_span(&self, reader: &mut Reader<&[u8]>) -> Result<std::ops::Range<usize>, UpdateError> {
        let start = position(reader);
        loop {
            let before = position(reader);
            match reader
                .read_event()
                .map_err(|error| self.invalid(reader, error))?
            {
                Event::Text(_) | Event::CData(_) | Event::GeneralRef(_) => {}
                Event::End(_) => return Ok(start..before),
                _ => {
                    return Err(UpdateError::Parse {
                        message: format!("XML element `{}` contains more than text", self.path),
                    });
                }
            }
        }
    }

    fn invalid(&self, reader: &Reader<&[u8]>, error: quick_xml::Error) -> UpdateError {
        UpdateError::Parse {
            message: format!("invalid XML at byte {}: {error}", reader.error_position()),
        }
    }
}

fn position(reader: &Reader<&[u8]>) -> usize {
    usize::try_from(reader.buffer_position()).expect("positions within a &str fit in usize")
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn updater(path: &str) -> XmlUpdater {
        XmlUpdater { path: path.into() }
    }

    const POM: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- <project><version>0.0.0</version></project> -->
<project xmlns="http://maven.apache.org/POM/4.0.0"
         xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"
         xsi:schemaLocation="http://maven.apache.org/POM/4.0.0 https://maven.apache.org/xsd/maven-4.0.0.xsd">
    <modelVersion>4.0.0</modelVersion>

    <parent>
        <groupId>org.springframework.boot</groupId>
        <artifactId>spring-boot-starter-parent</artifactId>
        <version>3.3.2</version>
        <relativePath/>
    </parent>

    <groupId>com.example</groupId>
    <artifactId>demo</artifactId>
    <version>
        1.4.2
    </version>
    <name>demo &amp; friends</name>

    <dependencies>
        <dependency>
            <groupId>org.projectlombok</groupId>
            <artifactId>lombok</artifactId>
            <version>1.18.34</version>
        </dependency>
    </dependencies>
</project>
"#;

    #[test]
    fn replaces_the_project_version_and_not_the_parent_version() {
        assert_eq!(
            updater("/project/version").update(POM, "1.5.0-rc.1"),
            Ok(r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- <project><version>0.0.0</version></project> -->
<project xmlns="http://maven.apache.org/POM/4.0.0"
         xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"
         xsi:schemaLocation="http://maven.apache.org/POM/4.0.0 https://maven.apache.org/xsd/maven-4.0.0.xsd">
    <modelVersion>4.0.0</modelVersion>

    <parent>
        <groupId>org.springframework.boot</groupId>
        <artifactId>spring-boot-starter-parent</artifactId>
        <version>3.3.2</version>
        <relativePath/>
    </parent>

    <groupId>com.example</groupId>
    <artifactId>demo</artifactId>
    <version>
        1.5.0-rc.1
    </version>
    <name>demo &amp; friends</name>

    <dependencies>
        <dependency>
            <groupId>org.projectlombok</groupId>
            <artifactId>lombok</artifactId>
            <version>1.18.34</version>
        </dependency>
    </dependencies>
</project>
"#
            .to_owned())
        );
    }

    #[test]
    fn replaces_nested_and_empty_text() {
        let cases = [
            (
                "/project/parent/version",
                "<project><version>1</version><parent><version>1</version></parent></project>",
                "<project><version>1</version><parent><version>2.0.0</version></parent></project>",
            ),
            (
                "/project/version",
                "<project><parent><version>1</version></parent><version></version></project>",
                "<project><parent><version>1</version></parent><version>2.0.0</version></project>",
            ),
        ];
        let results = cases.map(|(path, content, _)| updater(path).update(content, "2.0.0"));
        assert_eq!(
            results,
            cases.map(|(_, _, expected)| Ok(expected.to_owned()))
        );
    }

    #[test]
    fn reports_missing_elements_and_unsupported_content() {
        assert_eq!(
            [
                updater("/project/revision").update(POM, "2.0.0"),
                updater("/version").update(POM, "2.0.0"),
                updater("/project/parent/relativePath").update(POM, "2.0.0"),
                updater("/project/dependencies").update(POM, "2.0.0"),
                updater("/project/version").update("<project><version>1</project>", "2.0.0"),
            ],
            [
                Err(UpdateError::NotFound {
                    locator: "XML element `/project/revision`".into()
                }),
                Err(UpdateError::NotFound {
                    locator: "XML element `/version`".into()
                }),
                Err(UpdateError::Parse {
                    message: "XML element `/project/parent/relativePath` is empty (`<…/>`)".into()
                }),
                Err(UpdateError::Parse {
                    message: "XML element `/project/dependencies` contains more than text".into()
                }),
                Err(UpdateError::Parse {
                    message: "invalid XML at byte 19: ill-formed document: expected `</version>`, but `</project>` was found".into()
                }),
            ]
        );
    }
}
