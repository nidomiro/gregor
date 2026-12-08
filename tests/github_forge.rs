//! `GitHub` forge against a mocked REST API, and `RepoSlug` parsing.

use gregor::forge::github::{GitHub, RepoSlug};
use gregor::forge::{Forge, NewRelease, PublishedRelease};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn slug() -> RepoSlug {
    RepoSlug {
        owner: "nidomiro".to_owned(),
        name: "gregor".to_owned(),
    }
}

fn forge(server: &MockServer) -> GitHub {
    GitHub::with_base_uri("secret-token".to_owned(), slug(), &server.uri()).expect("client")
}

/// A release object as GitHub returns it (abridged).
fn release_json(tag: &str) -> Value {
    json!({
        "id": 1,
        "tag_name": tag,
        "name": tag,
        "body": "notes",
        "draft": false,
        "prerelease": false,
        "html_url": format!("https://github.com/nidomiro/gregor/releases/tag/{tag}"),
        "url": "https://api.github.com/repos/nidomiro/gregor/releases/1",
    })
}

#[tokio::test]
async fn find_release_returns_the_existing_release() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/nidomiro/gregor/releases/tags/v1.0.0"))
        .and(header("authorization", "Bearer secret-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(release_json("v1.0.0")))
        .expect(1)
        .mount(&server)
        .await;

    let release = forge(&server).find_release("v1.0.0").await.expect("find");

    assert_eq!(
        release,
        Some(PublishedRelease {
            tag: "v1.0.0".to_owned(),
            url: "https://github.com/nidomiro/gregor/releases/tag/v1.0.0".to_owned(),
        })
    );
}

#[tokio::test]
async fn find_release_encodes_slashes_in_the_tag() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/nidomiro/gregor/releases/tags/app%2Fv1.0.0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(release_json("app/v1.0.0")))
        .expect(1)
        .mount(&server)
        .await;

    let release = forge(&server)
        .find_release("app/v1.0.0")
        .await
        .expect("find");

    assert_eq!(
        release,
        Some(PublishedRelease {
            tag: "app/v1.0.0".to_owned(),
            url: "https://github.com/nidomiro/gregor/releases/tag/app/v1.0.0".to_owned(),
        })
    );
}

#[tokio::test]
async fn find_release_returns_none_on_404() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/nidomiro/gregor/releases/tags/v2.0.0"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "message": "Not Found",
            "documentation_url": "https://docs.github.com/rest/releases/releases#get-a-release-by-tag-name",
        })))
        .expect(1)
        .mount(&server)
        .await;

    let release = forge(&server).find_release("v2.0.0").await.expect("find");

    assert_eq!(release, None);
}

#[tokio::test]
async fn find_release_reports_other_api_errors() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/nidomiro/gregor/releases/tags/v1.0.0"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "message": "Bad credentials",
        })))
        .expect(1)
        .mount(&server)
        .await;

    let error = forge(&server)
        .find_release("v1.0.0")
        .await
        .expect_err("unauthorized");

    assert_eq!(
        error.to_string(),
        "API request failed: cannot look up release `v1.0.0`: HTTP 401 Unauthorized: Bad credentials"
    );
}

#[tokio::test]
async fn create_release_posts_the_exact_body() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/nidomiro/gregor/releases"))
        .respond_with(ResponseTemplate::new(201).set_body_json(release_json("v1.1.0-rc.1")))
        .expect(1)
        .mount(&server)
        .await;

    let release = forge(&server)
        .create_release(&NewRelease {
            tag: "v1.1.0-rc.1".to_owned(),
            name: "v1.1.0-rc.1".to_owned(),
            body: "## Features\n\n- parse things".to_owned(),
            prerelease: true,
            make_latest: false,
        })
        .await
        .expect("create");

    let requests = server.received_requests().await.expect("recording");
    let bodies: Vec<Value> = requests
        .iter()
        .map(|request| serde_json::from_slice(&request.body).expect("JSON body"))
        .collect();
    assert_eq!(
        (release, bodies),
        (
            PublishedRelease {
                tag: "v1.1.0-rc.1".to_owned(),
                url: "https://github.com/nidomiro/gregor/releases/tag/v1.1.0-rc.1".to_owned(),
            },
            vec![json!({
                "tag_name": "v1.1.0-rc.1",
                "name": "v1.1.0-rc.1",
                "body": "## Features\n\n- parse things",
                "draft": false,
                "prerelease": true,
                "make_latest": "false",
            })],
        )
    );
}

#[tokio::test]
async fn create_release_marks_latest_as_string() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/nidomiro/gregor/releases"))
        .respond_with(ResponseTemplate::new(201).set_body_json(release_json("v1.0.0")))
        .expect(1)
        .mount(&server)
        .await;

    forge(&server)
        .create_release(&NewRelease {
            tag: "v1.0.0".to_owned(),
            name: "v1.0.0".to_owned(),
            body: String::new(),
            prerelease: false,
            make_latest: true,
        })
        .await
        .expect("create");

    let requests = server.received_requests().await.expect("recording");
    let bodies: Vec<Value> = requests
        .iter()
        .map(|request| serde_json::from_slice(&request.body).expect("JSON body"))
        .collect();
    assert_eq!(
        bodies,
        vec![json!({
            "tag_name": "v1.0.0",
            "name": "v1.0.0",
            "body": "",
            "draft": false,
            "prerelease": false,
            "make_latest": "true",
        })]
    );
}

#[tokio::test]
async fn create_release_reports_api_errors() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/nidomiro/gregor/releases"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({
            "message": "Validation Failed",
            "errors": [{ "resource": "Release", "code": "already_exists", "field": "tag_name" }],
        })))
        .expect(1)
        .mount(&server)
        .await;

    let error = forge(&server)
        .create_release(&NewRelease {
            tag: "v1.0.0".to_owned(),
            name: "v1.0.0".to_owned(),
            body: String::new(),
            prerelease: false,
            make_latest: true,
        })
        .await
        .expect_err("validation failed");

    assert_eq!(
        error.to_string(),
        "API request failed: cannot create release `v1.0.0`: HTTP 422 Unprocessable Entity: Validation Failed\nErrors:\n- {\"code\":\"already_exists\",\"field\":\"tag_name\",\"resource\":\"Release\"}"
    );
}

#[test]
fn repo_slug_from_remote_url() {
    let cases = [
        (
            "https://github.com/nidomiro/gregor",
            Ok(("nidomiro", "gregor")),
        ),
        (
            "https://github.com/nidomiro/gregor.git",
            Ok(("nidomiro", "gregor")),
        ),
        (
            "https://github.com/nidomiro/gregor/",
            Ok(("nidomiro", "gregor")),
        ),
        (
            "https://x-access-token:abc@github.com/nidomiro/gregor.git",
            Ok(("nidomiro", "gregor")),
        ),
        (
            "http://github.com/nidomiro/gregor.git",
            Ok(("nidomiro", "gregor")),
        ),
        (
            "git@github.com:nidomiro/gregor.git",
            Ok(("nidomiro", "gregor")),
        ),
        ("git@github.com:nidomiro/gregor", Ok(("nidomiro", "gregor"))),
        (
            "ssh://git@github.com/nidomiro/gregor.git",
            Ok(("nidomiro", "gregor")),
        ),
        (
            "ssh://git@github.com:22/nidomiro/gregor",
            Ok(("nidomiro", "gregor")),
        ),
        (
            "https://GitHub.com/nidomiro/my.repo.git",
            Ok(("nidomiro", "my.repo")),
        ),
        (
            "ssh://git@ssh.github.com:443/nidomiro/gregor.git",
            Ok(("nidomiro", "gregor")),
        ),
        (
            "git+ssh://git@github.com/nidomiro/gregor.git",
            Ok(("nidomiro", "gregor")),
        ),
        (
            "git://github.com/nidomiro/gregor.git",
            Ok(("nidomiro", "gregor")),
        ),
        (
            "git@github.com:/nidomiro/gregor.git",
            Ok(("nidomiro", "gregor")),
        ),
        (
            "git@ssh.github.com:nidomiro/gregor.git",
            Ok(("nidomiro", "gregor")),
        ),
        (
            "https://github.com/some_org-1/repo_name-2",
            Ok(("some_org-1", "repo_name-2")),
        ),
        ("https://ssh.github.com/nidomiro/gregor.git", Err(())),
        ("https://github.com/nidomiro/gregor.git?ref=main", Err(())),
        ("https://github.com/nidomiro/gregor#readme", Err(())),
        ("https://github.com/nidomiro/gre gor", Err(())),
        ("https://github.com/nidomiro/..", Err(())),
        ("ftp://github.com/nidomiro/gregor.git", Err(())),
        ("https://gitlab.com/nidomiro/gregor.git", Err(())),
        ("git@example.com:nidomiro/gregor.git", Err(())),
        ("https://github.com/nidomiro", Err(())),
        ("https://github.com/nidomiro/gregor/tree/main", Err(())),
        ("https://github.com//gregor", Err(())),
        ("github.com/nidomiro/gregor", Err(())),
        ("/srv/git/gregor.git", Err(())),
        ("", Err(())),
    ];

    let parsed: Vec<(&str, Result<RepoSlug, String>)> = cases
        .iter()
        .map(|(url, _)| {
            (
                *url,
                RepoSlug::from_remote_url(url).map_err(|error| error.to_string()),
            )
        })
        .collect();

    let expected: Vec<(&str, Result<RepoSlug, String>)> = cases
        .iter()
        .map(|(url, expected)| {
            (
                *url,
                expected
                    .map(|(owner, name)| RepoSlug {
                        owner: owner.to_owned(),
                        name: name.to_owned(),
                    })
                    .map_err(|()| format!("unsupported remote URL `{url}`")),
            )
        })
        .collect();
    assert_eq!(parsed, expected);
}

#[test]
fn repo_slug_web_url() {
    assert_eq!(slug().web_url(), "https://github.com/nidomiro/gregor");
}
