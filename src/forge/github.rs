//! GitHub Releases via the REST API (octocrab).

use std::fmt::Write as _;
use std::time::Duration;

use octocrab::Octocrab;
use serde::{Deserialize, Serialize};

use super::{Forge, ForgeError, NewRelease, PublishedRelease};

const HOST: &str = "github.com";
/// GitHub's SSH-over-HTTPS-port endpoint (`ssh://git@ssh.github.com:443/…`).
const SSH_HOST: &str = "ssh.github.com";
const TIMEOUT: Duration = Duration::from_secs(30);

/// `owner/name` of a GitHub repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoSlug {
    pub owner: String,
    pub name: String,
}

impl RepoSlug {
    /// Parses a github.com remote URL:
    /// `https://github.com/o/r(.git)`, `git@github.com:o/r(.git)` (also with `:/o/r`),
    /// `ssh://git@github.com/o/r(.git)`, `git+ssh://…`, `git://…`, and
    /// `ssh://git@ssh.github.com:443/o/r(.git)`. Owner and name may only contain
    /// `[A-Za-z0-9._-]`.
    pub fn from_remote_url(url: &str) -> Result<Self, ForgeError> {
        let unsupported = || ForgeError::UnsupportedRemote(url.to_owned());

        let schemes = [
            ("https://", false),
            ("http://", false),
            ("git://", false),
            ("ssh://", true),
            ("git+ssh://", true),
        ];
        let with_scheme = schemes
            .iter()
            .find_map(|(scheme, ssh)| url.strip_prefix(scheme).map(|rest| (rest, *ssh)));
        let (authority, path, ssh) = match with_scheme {
            Some((rest, ssh)) => {
                let (authority, path) = rest.split_once('/').ok_or_else(unsupported)?;
                (authority, path, ssh)
            }
            // scp-like syntax: `[user@]host:path`
            None => {
                let (authority, path) = url
                    .split_once(':')
                    .filter(|(authority, _)| !authority.contains('/'))
                    .ok_or_else(unsupported)?;
                (authority, path.strip_prefix('/').unwrap_or(path), true)
            }
        };
        let host_and_port = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        let host = host_and_port
            .split_once(':')
            .map_or(host_and_port, |(host, _)| host);
        let known_host =
            host.eq_ignore_ascii_case(HOST) || (ssh && host.eq_ignore_ascii_case(SSH_HOST));
        if !known_host {
            return Err(unsupported());
        }

        let path = path.trim_end_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        let valid = |segment: &str| {
            !segment.is_empty()
                && !segment.chars().all(|c| c == '.')
                && segment
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        };
        match path.split('/').collect::<Vec<_>>()[..] {
            [owner, name] if valid(owner) && valid(name) => Ok(Self {
                owner: owner.to_owned(),
                name: name.to_owned(),
            }),
            _ => Err(unsupported()),
        }
    }

    /// `https://github.com/<owner>/<name>`
    pub fn web_url(&self) -> String {
        format!("https://{HOST}/{}/{}", self.owner, self.name)
    }
}

/// [`Forge`] for GitHub.
#[derive(Debug, Clone)]
pub struct GitHub {
    client: Octocrab,
    slug: RepoSlug,
}

impl GitHub {
    /// Client for api.github.com. Must be called within a Tokio runtime.
    pub fn new(token: String, slug: RepoSlug) -> Result<Self, ForgeError> {
        let client = build_client(token, None)
            .map_err(|error| api_error("cannot create GitHub client", error))?;
        Ok(Self { client, slug })
    }

    /// Client for another API endpoint, e.g. a test server. Must be called within a Tokio
    /// runtime.
    pub fn with_base_uri(
        token: String,
        slug: RepoSlug,
        base_uri: &str,
    ) -> Result<Self, ForgeError> {
        let client = build_client(token, Some(base_uri))
            .map_err(|error| api_error("cannot create GitHub client", error))?;
        Ok(Self { client, slug })
    }

    fn releases_route(&self) -> String {
        format!(
            "/repos/{}/{}/releases",
            encode_path_segment(&self.slug.owner),
            encode_path_segment(&self.slug.name)
        )
    }
}

fn build_client(token: String, base_uri: Option<&str>) -> Result<Octocrab, octocrab::Error> {
    let builder = Octocrab::builder()
        .personal_token(token)
        .set_connect_timeout(Some(TIMEOUT))
        .set_read_timeout(Some(TIMEOUT))
        .set_write_timeout(Some(TIMEOUT));
    match base_uri {
        Some(base_uri) => builder.base_uri(base_uri)?.build(),
        None => builder.build(),
    }
}

/// The fields gregor needs from GitHub's release object.
#[derive(Debug, Deserialize)]
struct ReleaseResponse {
    tag_name: String,
    html_url: String,
}

impl From<ReleaseResponse> for PublishedRelease {
    fn from(release: ReleaseResponse) -> Self {
        Self {
            tag: release.tag_name,
            url: release.html_url,
        }
    }
}

#[derive(Debug, Serialize)]
struct CreateReleaseRequest<'a> {
    tag_name: &'a str,
    name: &'a str,
    body: &'a str,
    draft: bool,
    prerelease: bool,
    /// GitHub expects the strings `"true"`, `"false"`, or `"legacy"`.
    make_latest: &'static str,
}

impl Forge for GitHub {
    async fn find_release(&self, tag: &str) -> Result<Option<PublishedRelease>, ForgeError> {
        let route = format!(
            "{}/tags/{}",
            self.releases_route(),
            encode_path_segment(tag)
        );
        match self.client.get::<ReleaseResponse, _, ()>(route, None).await {
            Ok(release) => Ok(Some(release.into())),
            Err(octocrab::Error::GitHub { source, .. }) if source.status_code.as_u16() == 404 => {
                Ok(None)
            }
            Err(error) => Err(api_error(&format!("cannot look up release `{tag}`"), error)),
        }
    }

    async fn create_release(&self, release: &NewRelease) -> Result<PublishedRelease, ForgeError> {
        let request = CreateReleaseRequest {
            tag_name: &release.tag,
            name: &release.name,
            body: &release.body,
            draft: false,
            prerelease: release.prerelease,
            make_latest: if release.make_latest { "true" } else { "false" },
        };
        let created: ReleaseResponse = self
            .client
            .post(self.releases_route(), Some(&request))
            .await
            .map_err(|error| {
                api_error(&format!("cannot create release `{}`", release.tag), error)
            })?;
        Ok(created.into())
    }
}

fn api_error(action: &str, error: octocrab::Error) -> ForgeError {
    let message = match &error {
        octocrab::Error::GitHub { source, .. } => {
            format!("{action}: HTTP {}: {source}", source.status_code)
        }
        _ => {
            let mut message = format!("{action}: {error}");
            let mut cause = std::error::Error::source(&error);
            while let Some(current) = cause {
                let _ = write!(message, ": {current}");
                cause = current.source();
            }
            message
        }
    };
    ForgeError::Api { message }
}

/// Percent-encodes everything except RFC 3986 unreserved characters, so tags like
/// `app/v1.0.0` stay one path segment.
fn encode_path_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn encodes_path_segments() {
        let cases = [
            ("v1.0.0", "v1.0.0"),
            ("app/v1.0.0-rc.1", "app%2Fv1.0.0-rc.1"),
            ("v1.0.0+build", "v1.0.0%2Bbuild"),
            ("ü", "%C3%BC"),
        ];

        let encoded: Vec<(&str, String)> = cases
            .iter()
            .map(|(input, _)| (*input, encode_path_segment(input)))
            .collect();

        let expected: Vec<(&str, String)> = cases
            .iter()
            .map(|(input, output)| (*input, (*output).to_owned()))
            .collect();
        assert_eq!(encoded, expected);
    }
}
