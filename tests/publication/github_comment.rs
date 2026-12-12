use super::*;
use presswerk::publication::{Upstream, publish_in_session};
use presswerk::publishers::github_comment::GithubComment;
use presswerk::publishers::shared::secrets::{SecretSource, Secrets};
use presswerk::publishers::{PublisherType, Session};
use serde_json::{Value, json};

const ISSUE: &str = "/repos/owner/project/issues/42";
const COMMENTS: &str = "/repos/owner/project/issues/42/comments";
const LIST: &str = "/repos/owner/project/issues/42/comments?per_page=100&page=1";
const MARKER: &str = "<!-- presswerk:github-comment cHJldmlldw== ";

fn request(method: &'static str, path: &'static str, response: &str) -> ExpectedRequest {
    ExpectedRequest {
        method,
        path,
        status: 200,
        response: leak(response.to_owned()),
        body_contains: None,
    }
}
fn preflight() -> Vec<ExpectedRequest> {
    vec![
        request("GET", ISSUE, r#"{"locked":false,"state":"closed"}"#),
        ExpectedRequest {
            body_contains: Some("viewer { id }"),
            ..request("POST", "/graphql", r#"{"data":{"viewer":{"id":"bot"}}}"#)
        },
    ]
}
fn config(url: &str, mode: &str, body: &str) -> Value {
    json!({"apiUrl":url,"repository":"owner/project","number":42,"token":{"env":"GITHUB_TOKEN"},"mode":mode,"marker":"preview","body":body,"files":{}})
}
fn comment(id: u64, user: &str, body: &str, version: &str) -> Value {
    json!({"id":id,"user":{"node_id":user},"body":format!("{body}\n\n{MARKER}{version} -->")})
}
fn session() -> Session {
    Session {
        secrets: Secrets::resolve_with(
            vec![("token".into(), SecretSource::Env("GITHUB_TOKEN".into()))],
            |_| Some("test-token".into()),
        ),
        ..Default::default()
    }
}

#[test]
fn replaces_only_own_comments_in_order_and_keeps_a_newer_version() {
    let foreign = comment(1, "stranger", "fake", "100.0.0");
    let stale = json!([
        foreign,
        comment(2, "bot", "old", "malformed"),
        comment(3, "bot", "also old", "0.1.0")
    ]);
    let empty = json!([foreign]);
    let new = json!([comment(2, "bot", "new", "0.1.0")]);
    let future = json!([comment(2, "bot", "future", "0.1.1-alpha.1")]);
    let post = ExpectedRequest {
        body_contains: Some("new\\n\\n<!-- presswerk:github-comment cHJldmlldw== 0.1.0 -->"),
        ..request("POST", COMMENTS, "{}")
    };
    let patch = ExpectedRequest {
        body_contains: post.body_contains,
        ..request("PATCH", "/repos/owner/project/issues/comments/2", "{}")
    };
    let del2 = request("DELETE", "/repos/owner/project/issues/comments/2", "{}");
    let del3 = request("DELETE", "/repos/owner/project/issues/comments/3", "{}");
    for (mode, body, before, writes) in [
        (
            "repost",
            "new",
            &stale,
            vec![post.clone(), del2.clone(), del3.clone()],
        ),
        ("edit", "new", &stale, vec![patch, del3.clone()]),
        ("edit", "new", &empty, vec![post]),
        ("edit", " \n", &stale, vec![del2, del3]),
        ("repost", "new", &new, vec![]),
        ("edit", "", &future, vec![]),
    ] {
        let mut requests = preflight();
        requests.push(request("GET", LIST, &before.to_string()));
        requests.extend(writes);
        let (url, server) = mock_github_api(requests);
        let publisher = GithubComment::from_declaration(&config(&url, mode, body)).unwrap();
        let session = session();
        let mut ctx = Context::new(&session, "github-comment.preview");
        let upstream = Upstream::new();
        ctx.upstream = Some(&upstream);
        let steps = publisher.publish(&release("abcdef".into()), &ctx).unwrap();
        let expected = if before == &new || before == &future {
            Some(AssetStep::AlreadyUploaded)
        } else if body.trim().is_empty() {
            None
        } else {
            Some(AssetStep::Uploaded)
        };
        assert_eq!(
            steps
                .first()
                .map(|s| (&*s.kind.label, s.name.as_str(), &s.step)),
            expected.as_ref().map(|s| ("comment", "preview", s))
        );
        server.join().unwrap();
    }
}

#[test]
fn enterprise_preflight_resolves_the_viewer_without_listing_comments() {
    let mut requests = preflight();
    requests[0].path = "/api/v3/repos/owner/project/issues/42";
    requests[1].path = "/api/graphql";
    let (url, server) = mock_github_api(requests);
    let publisher =
        GithubComment::from_declaration(&config(&format!("{url}/api/v3/"), "edit", "{{ report }}"))
            .unwrap();
    assert_eq!(
        publisher
            .state(
                &release("abc".into()),
                &Context::new(&session(), "github-comment.preview")
            )
            .unwrap(),
        PublisherState::Missing
    );
    server.join().unwrap();
}

#[test]
fn a_newer_version_on_a_later_page_prevents_every_write() {
    let mut requests = preflight();
    let first = (0..100)
        .map(|id| comment(id, "bot", "old", "0.0.1"))
        .collect::<Vec<_>>();
    requests.push(request("GET", LIST, &json!(first).to_string()));
    requests.push(request(
        "GET",
        "/repos/owner/project/issues/42/comments?per_page=100&page=2",
        &json!([comment(101, "bot", "newer", "0.1.1")]).to_string(),
    ));
    let (url, server) = mock_github_api(requests);
    let publisher = GithubComment::from_declaration(&config(&url, "repost", "")).unwrap();
    let session = session();
    let mut ctx = Context::new(&session, "github-comment.preview");
    let upstream = Upstream::new();
    ctx.upstream = Some(&upstream);
    publisher.publish(&release("abcdef".into()), &ctx).unwrap();
    server.join().unwrap();
}

#[test]
fn refuses_locked_target_unresolved_viewer_and_missing_slot_before_writing_the_tag() {
    for (requests, files, expected) in [
        (
            vec![request("GET", ISSUE, r#"{"locked":true}"#)],
            json!({}),
            "is locked",
        ),
        (
            vec![
                preflight()[0].clone(),
                request("POST", "/graphql", r#"{"errors":[{"message":"denied"}]}"#),
            ],
            json!({}),
            "viewer not resolvable with this token",
        ),
        (
            vec![],
            json!({"scan":{}}),
            "declare a file in a flake output, or use --artifact github-comment.preview=scan=<path> with --impure",
        ),
    ] {
        let (url, server) = mock_github_api(requests);
        let mut config = config(&url, "edit", "hello");
        config["files"] = files;
        let publisher = GithubComment::from_declaration(&config).unwrap();
        let tag = fake_tag(RemoteState::Missing);
        let release = release("abcdef".into());
        assert_eq!(
            publisher
                .completeness(&release, &Context::detached())
                .unwrap(),
            Completeness::Complete
        );
        let err = publish_in_session(
            &tag,
            &release,
            &[PublisherNode::new(
                "github-comment.preview",
                Box::new(publisher),
                vec![],
            )],
            &session(),
            1.try_into().unwrap(),
            false,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
        assert!(tag.writes.lock().unwrap().is_empty());
        server.join().unwrap();
    }
}

#[test]
fn renders_files_release_and_transitive_results_after_they_finish() {
    let mut requests = preflight();
    let deferred = request("GET", LIST, "[]");
    requests.extend([deferred.clone(), deferred]);
    let expected = "0.1.0 abcdef v0.1.0 Frozen notes. findings created\n| Publisher | Target | Status | Artifacts |\n| --- | --- | --- | --- |\n| first |  | published | asset package (created) |\n| second |  | complete |  |";
    requests.push(ExpectedRequest {
        body_contains: Some(leak(expected.replace('\n', "\\n"))),
        ..request("POST", COMMENTS, "{}")
    });
    requests.push(request(
        "GET",
        LIST,
        &json!([comment(4, "bot", expected, "0.1.0")]).to_string(),
    ));
    let (url, server) = mock_github_api(requests);
    let mut config = config(
        &url,
        "repost",
        "{{ version }} {{ commit }} {{ tag }} {{ notes|trim }} {{ files.scan }} {{ publishers.first.artifacts[0].step }}\n{{ report }}",
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scan.md");
    std::fs::write(&path, "findings").unwrap();
    config["files"] = json!({"scan":path});
    let publisher = GithubComment::from_declaration(&config).unwrap();
    let fake = |state| {
        Box::new(FakePublisher {
            state: Arc::new(Mutex::new(state)),
            writes: Default::default(),
        })
    };
    let nodes = [
        PublisherNode::new(
            "first",
            Box::new(CompletionPublisher {
                name: "package",
                published: Default::default(),
                wait_for: None,
                completed: Default::default(),
                delay: Duration::ZERO,
            }),
            vec![],
        ),
        PublisherNode::new(
            "second",
            fake(PublisherState::Published),
            vec!["first".into()],
        ),
        PublisherNode::new("unrelated", fake(PublisherState::Missing), vec![]),
        PublisherNode::new(
            "github-comment.preview",
            Box::new(publisher),
            vec!["second".into()],
        ),
    ];
    let (_, outcomes) = publish_in_session(
        &fake_tag(RemoteState::Matching),
        &release("abcdef".into()),
        &nodes,
        &session(),
        2.try_into().unwrap(),
        false,
        &mut |_| {},
    )
    .unwrap();
    assert!(
        matches!(outcomes.last(), Some(PublisherOutcome::Published { .. })),
        "{outcomes:?}"
    );
    server.join().unwrap();
}

#[test]
fn impure_body_has_variables_but_no_tag_or_notes_and_counts_unicode_scalars() {
    let marker_len = format!("\n\n{MARKER}0.1.0 -->").chars().count();
    for extra in [0, 1] {
        let mut requests = preflight();
        if extra == 0 {
            requests.push(request("GET", LIST, "[]"));
        }
        let (url, server) = mock_github_api(requests);
        let text = "🍞".repeat(65_536 - marker_len + extra);
        let publisher = GithubComment::from_declaration(&config(
            &url,
            "edit",
            "{% if tag is none and notes is none %}{{ var.input }}{% endif %}",
        ))
        .unwrap();
        let session = Session {
            impure: true,
            variables: [("input".into(), text)].into(),
            ..session()
        };
        let mut ctx = Context::new(&session, "github-comment.preview");
        let upstream = Upstream::new();
        ctx.upstream = Some(&upstream);
        let state = publisher.state(&release("abcdef".into()), &ctx);
        if extra == 0 {
            assert_eq!(state.unwrap(), PublisherState::Missing);
        } else {
            assert!(state.unwrap_err().to_string().contains("65537"));
        }
        server.join().unwrap();
    }
}
