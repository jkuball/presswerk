mod support;

use anyhow::bail;
use git2::Oid;
use presswerk::analysis::GitCliffAnalyzer;
use presswerk::declaration::{
    Analyzer, BadgeOptions, BadgeVersionFile, CargoLockVersionFile, CargoWorkspaceVersionFile,
    Changelog, ConventionalAnalyzer, GitmojiAnalyzer, JsonVersionFile, Publishers,
    ReleaseDeclaration, Spelling, Tag, TomlVersionFile, VersionFile,
};
use presswerk::evaluation::EvaluatedReleaseDeclaration;
use presswerk::preparation::{
    ReleasePlan, build_release_plan, build_release_plan_with_pre, is_worktree_dirty,
    prepare_release, render_plan,
};
use presswerk::prerelease::PreReleaseIdentifier;
use presswerk::publication::{
    PublicationError, Release, RemoteState, TagPublisher, VerifiedPredecessor,
    verify_predecessor_with,
};
use presswerk::publishers::Completeness;
use presswerk::publishers::github_release::{
    DEFAULT_GITHUB_RELEASE_BODY, GithubReleaseDeclaration,
};
use presswerk::publishers::oci::helm::OciHelmDeclaration;
use presswerk::publishers::oci::image::{Compression, OciImageDeclaration};
use presswerk::publishers::shared::secrets::Credential;
use semver::Version;
use std::cell::RefCell;
use std::collections::BTreeMap;
use support::{GitRepo, conventional_catalog, gitmoji_catalog};

fn declaration(version: &str) -> ReleaseDeclaration {
    let version = Version::parse(version).unwrap();
    ReleaseDeclaration {
        schema_version: 0,
        stable: version.major >= 1,
        version,
        version_files: vec![VersionFile::Toml(TomlVersionFile {
            path: "Cargo.toml".into(),
            toml: "package.version".into(),
            spelling: Default::default(),
        })],
        tag: Tag {
            format: "v{version}".into(),
            remote: "origin".into(),
        },
        analyzer: Analyzer::Gitmoji {
            gitmoji: GitmojiAnalyzer {
                catalog: gitmoji_catalog(),
            },
        },
        changelog: Changelog {
            path: "CHANGELOG.md".into(),
            template: presswerk::declaration::DEFAULT_CHANGELOG_TEMPLATE.into(),
            heading: presswerk::changelog::DEFAULT_HEADING.into(),
            unreleased_heading: presswerk::changelog::DEFAULT_UNRELEASED_HEADING.into(),
        },
        publishers: github_release("owner/project", BTreeMap::new()),
        trusted_predecessor: None,
        impure: false,
    }
}

fn github_release(repository: &str, assets: BTreeMap<String, String>) -> Publishers {
    let mut publishers = Publishers::new();
    publishers.insert(
        "github-release",
        "default",
        GithubReleaseDeclaration {
            api_url: "https://api.github.com".into(),
            repository: Some(repository.into()),
            token: Credential::env("GITHUB_TOKEN"),
            body: DEFAULT_GITHUB_RELEASE_BODY.into(),
            assets,
        },
    );
    publishers
}

fn write_version(repository: &GitRepo, version: &str) {
    repository.write(
        "Cargo.toml",
        format!("[package]\nname = \"example\"\nversion = \"{version}\"\n"),
    );
}

fn evaluated(repository: &GitRepo, version: &str) -> EvaluatedReleaseDeclaration {
    EvaluatedReleaseDeclaration {
        commit: Oid::from_str(&repository.head()).unwrap(),
        declaration: declaration(version),
    }
}

fn predecessor(repository: &GitRepo, version: &str) -> VerifiedPredecessor {
    let tag = format!("v{version}");
    let reference = format!("{tag}^{{commit}}");
    VerifiedPredecessor {
        version: Version::parse(version).unwrap(),
        tag,
        commit: Oid::from_str(&repository.git(["rev-parse", &reference])).unwrap(),
        pending: false,
    }
}

struct FakeTagPublisher(RemoteState);

impl TagPublisher for FakeTagPublisher {
    fn state(&self, _release: &Release) -> Result<RemoteState, PublicationError> {
        Ok(self.0.clone())
    }

    fn publish(&self, _release: &Release) -> Result<(), PublicationError> {
        unreachable!("predecessor verification never publishes")
    }
}

#[test]
fn plans_and_prepares_the_full_range_after_a_completed_release() {
    let repository = GitRepo::new();
    write_version(&repository, "0.1.0");
    repository.write(
        "CHANGELOG.md",
        "# Changelog\n\n## [0.1.0] - 2026-10-01\n\nFirst release.\n",
    );
    repository.commit("🔖 Release v0.1.0");
    repository.annotated_tag("v0.1.0");
    repository.write("feature", "implemented\n");
    let feature = repository.commit("✨ Add full-range planning");
    repository.write("README.md", "documented\n");
    let latest = repository.commit("📝 Document the feature");
    let previous = predecessor(&repository, "0.1.0");
    let mut checks = Vec::new();

    let plan = build_release_plan(
        repository.path(),
        evaluated(&repository, "0.1.0"),
        &GitCliffAnalyzer,
        "2026-11-05",
        |candidate, version, declaration| {
            checks.push((candidate, version.clone(), declaration.version.clone()));
            Ok(Some(previous.clone()))
        },
    )
    .unwrap();

    assert_eq!(
        checks,
        [(
            Oid::from_str(&latest).unwrap(),
            Version::new(0, 1, 0),
            Version::new(0, 1, 0)
        )]
    );
    assert_eq!(plan.analysis.commits.len(), 2);
    assert_eq!(plan.analysis.commits[0].id, latest);
    assert_eq!(plan.analysis.commits[1].id, feature);
    assert_eq!(plan.next_version, Some(Version::new(0, 2, 0)));
    assert!(render_plan(&plan).contains("Cargo.toml  0.1.0 -> 0.2.0"));

    let release = prepare_release(&plan).unwrap().unwrap();

    assert_eq!(repository.head(), release.to_string());
    assert_eq!(
        repository.git(["show", &format!("{release}:Cargo.toml")]),
        "[package]\nname = \"example\"\nversion = \"0.2.0\""
    );
    let changelog = repository.git(["show", &format!("{release}:CHANGELOG.md")]);
    assert!(changelog.contains("## [0.2.0] - 2026-11-05"));
    assert!(changelog.contains("\n- Add full-range planning"));
    assert!(changelog.contains("\n- Document the feature"));
}

#[test]
fn a_breaking_change_uses_the_declared_api_stability() {
    for (stable, expected) in [(false, "0.5.0"), (true, "1.0.0")] {
        let repository = GitRepo::new();
        write_version(&repository, "0.4.2");
        repository.write("breaking", "changed\n");
        repository.commit("💥 Change the public API");
        let mut evaluated = evaluated(&repository, "0.4.2");
        evaluated.declaration.stable = stable;

        let plan = build_release_plan(
            repository.path(),
            evaluated,
            &GitCliffAnalyzer,
            "2026-11-05",
            |_, _, _| Ok(None),
        )
        .unwrap();

        assert_eq!(plan.next_version, Some(Version::parse(expected).unwrap()));
        let release = prepare_release(&plan).unwrap().unwrap();
        assert_eq!(
            repository.git(["show", &format!("{release}:Cargo.toml")]),
            format!("[package]\nname = \"example\"\nversion = \"{expected}\"")
        );
    }
}

#[test]
fn prepares_the_declared_changelog_template() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.write("feature", "implemented\n");
    repository.commit("✨ (cli): Add search");
    let mut evaluated = evaluated(&repository, "0.0.0");
    evaluated.declaration.changelog.template = "Version {{ version }}\n{% for group in groups %}{{ group.title }}\n{% for commit in group.commits %}{{ commit.text }}|{{ commit.message }}|{{ commit.scope }}|{{ commit.breaking }}|{{ commit.id }}\n{% endfor %}{% endfor %}".into();

    let plan = build_release_plan(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap();

    assert!(plan.notes.starts_with(
        "Version 0.1.0\n✨ Introduce new features\n(cli): Add search|Add search|cli|False|"
    ));
    let release = prepare_release(&plan).unwrap().unwrap();
    let changelog = repository.git(["show", &format!("{release}:CHANGELOG.md")]);
    assert!(changelog.contains(plan.notes.trim_end()));
}

#[test]
fn moves_unreleased_text_into_the_prepared_section() {
    let repository = GitRepo::new();
    write_version(&repository, "0.1.0");
    repository.write(
        "CHANGELOG.md",
        "# Changelog\n\n## [0.1.0] - 2026-10-01\n\nFirst release.\n",
    );
    repository.commit("🔖 Release v0.1.0");
    repository.annotated_tag("v0.1.0");
    repository.write(
        "CHANGELOG.md",
        "# Changelog\n\n## [Unreleased]\n\nRead the migration notes.\n\n## [0.1.0] - 2026-10-01\n\nFirst release.\n",
    );
    repository.commit("📝 Write migration notes");
    let previous = predecessor(&repository, "0.1.0");

    // The hand-written text alone does not cause a release, but the plan shows it.
    let plan = build_release_plan(
        repository.path(),
        evaluated(&repository, "0.1.0"),
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(Some(previous.clone())),
    )
    .unwrap();
    assert_eq!(plan.next_version, None);
    assert!(render_plan(&plan).contains("notes\n  Read the migration notes.\n"));

    repository.write("feature", "implemented\n");
    repository.commit("✨ Add migration");
    let plan = build_release_plan(
        repository.path(),
        evaluated(&repository, "0.1.0"),
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(Some(previous.clone())),
    )
    .unwrap();
    assert!(
        plan.notes
            .starts_with("Read the migration notes.\n\n### ✨ Introduce new features\n")
    );

    let release = prepare_release(&plan).unwrap().unwrap();
    let changelog = repository.git(["show", &format!("{release}:CHANGELOG.md")]);
    assert!(changelog.starts_with(
        "# Changelog\n\n## [0.2.0] - 2026-11-05\n\nRead the migration notes.\n\n### ✨"
    ));
    assert!(changelog.ends_with("## [0.1.0] - 2026-10-01\n\nFirst release."));
}

#[test]
fn a_template_without_unreleased_leaves_the_unreleased_section_untouched() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.write(
        "CHANGELOG.md",
        "# Changelog\n\n## [Unreleased]\n\nRead the migration notes.\n",
    );
    repository.commit("✨ Add migration");
    let mut evaluated = evaluated(&repository, "0.0.0");
    evaluated.declaration.changelog.template = "Release {{ version }}".into();

    let plan = build_release_plan(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap();
    assert_eq!(plan.notes, "Release 0.1.0");

    let release = prepare_release(&plan).unwrap().unwrap();
    let changelog = repository.git(["show", &format!("{release}:CHANGELOG.md")]);
    assert!(changelog.starts_with("# Changelog\n\n## [0.1.0] - 2026-11-05\n\nRelease 0.1.0\n"));
    assert!(changelog.ends_with("## [Unreleased]\n\nRead the migration notes."));
}

#[test]
fn plans_the_first_release_from_the_implicit_zero_baseline() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.commit("🎉 Begin project");
    repository.write("feature", "implemented\n");
    repository.commit("✨ Add the first feature");

    let plan = build_release_plan(
        repository.path(),
        evaluated(&repository, "0.0.0"),
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap();

    assert_eq!(plan.previous_release, None);
    assert_eq!(plan.analysis.commits.len(), 2);
    assert_eq!(plan.next_version, Some(Version::new(0, 1, 0)));
}

#[test]
fn replans_the_first_release_after_reverting_a_failed_candidate() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.commit("🎉 Begin project");
    repository.write("feature", "implemented\n");
    let feature = repository.commit("✨ Add the first feature");
    write_version(&repository, "0.1.0");
    repository.write("CHANGELOG.md", "## [0.1.0]\n");
    let candidate = repository.commit("🔖 Release v0.1.0");
    repository.git(["revert", "--no-edit", &candidate]);
    repository.write("fix", "fixed\n");
    let fix = repository.commit("🐛 Fix the failed candidate");

    let plan = build_release_plan(
        repository.path(),
        evaluated(&repository, "0.0.0"),
        &GitCliffAnalyzer,
        "2026-11-06",
        |_, _, _| Ok(None),
    )
    .unwrap();

    assert_eq!(plan.previous_release, None);
    assert_eq!(plan.next_version, Some(Version::new(0, 1, 0)));
    assert_eq!(plan.analysis.commits.len(), 3);
    assert_eq!(plan.analysis.commits[0].id, fix);
    assert_eq!(plan.analysis.commits[1].id, feature);
    assert!(!plan.notes.contains("Revert"));
    assert!(!plan.notes.contains("⏪"));
}

#[test]
fn exits_without_a_commit_when_the_full_range_is_not_release_worthy() {
    let repository = GitRepo::new();
    write_version(&repository, "0.1.0");
    repository.commit("🔖 Release v0.1.0");
    repository.annotated_tag("v0.1.0");
    repository.write("README.md", "documented\n");
    let before = repository.commit("📝 Document the release");
    let previous = predecessor(&repository, "0.1.0");

    let plan = build_release_plan(
        repository.path(),
        evaluated(&repository, "0.1.0"),
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(Some(previous.clone())),
    )
    .unwrap();

    assert_eq!(plan.next_version, None);
    assert_eq!(prepare_release(&plan).unwrap(), None);
    assert_eq!(repository.head(), before);
}

#[test]
fn refuses_pending_and_incomplete_previous_releases() {
    let pending = GitRepo::new();
    write_version(&pending, "0.0.0");
    pending.commit("🎉 Begin project");
    write_version(&pending, "0.1.0");
    let release = pending.commit("🔖 Release v0.1.0");
    pending.write("README.md", "later\n");
    pending.commit("📝 Later change");

    let error = build_release_plan(
        pending.path(),
        evaluated(&pending, "0.1.0"),
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| bail!("pending release 0.1.0 at {release} is not published yet"),
    )
    .unwrap_err();
    assert!(error.to_string().contains("pending release 0.1.0"));
    assert!(error.to_string().contains(&release));

    let incomplete = GitRepo::new();
    write_version(&incomplete, "0.1.0");
    incomplete.commit("🔖 Release v0.1.0");
    incomplete.annotated_tag("v0.1.0");
    incomplete.write("feature", "implemented\n");
    incomplete.commit("✨ Add a feature");

    let error = build_release_plan(
        incomplete.path(),
        evaluated(&incomplete, "0.1.0"),
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| bail!("previous release v0.1.0: GitHub Release is a draft"),
    )
    .unwrap_err();
    assert!(error.to_string().contains("previous release v0.1.0"));
    assert!(format!("{error:#}").contains("GitHub Release is a draft"));
}

#[test]
fn uses_the_exact_predecessor_declaration_for_release_state_checks() {
    let repository = GitRepo::new();
    write_version(&repository, "0.1.0");
    repository.commit("🔖 Release v0.1.0");
    repository.annotated_tag("v0.1.0");
    repository.write("feature", "implemented\n");
    let candidate = repository.commit("✨ Add a feature");
    let previous = predecessor(&repository, "0.1.0");
    let mut current = evaluated(&repository, "0.1.0");
    current.declaration.publishers = github_release("new/project", BTreeMap::new());
    let mut previous_declaration = declaration("0.1.0");
    previous_declaration.publishers = github_release("old/project", BTreeMap::new());
    let evaluated_commits = RefCell::new(Vec::new());
    let checked_repositories = RefCell::new(Vec::new());
    let tag = FakeTagPublisher(RemoteState::Matching);

    let plan = build_release_plan(
        repository.path(),
        current,
        &GitCliffAnalyzer,
        "2026-11-05",
        |candidate, version, declaration| {
            verify_predecessor_with(
                repository.path(),
                candidate,
                version,
                declaration,
                &tag,
                None,
                |commit| {
                    evaluated_commits.borrow_mut().push(commit);
                    Ok(previous_declaration.clone())
                },
                |node, release, _| {
                    checked_repositories.borrow_mut().push(
                        node.publisher
                            .describe(&release.version, &release.tag)
                            .unwrap()
                            .target,
                    );
                    Ok(Completeness::Complete)
                },
            )
            .map_err(Into::into)
        },
    )
    .unwrap();

    assert_eq!(plan.commit.to_string(), candidate);
    assert_eq!(plan.previous_release, Some(previous.clone()));
    assert_eq!(*evaluated_commits.borrow(), [previous.commit]);
    assert_eq!(*checked_repositories.borrow(), ["old/project"]);
}

#[test]
fn refuses_deleted_moved_and_lightweight_remote_predecessor_tags() {
    let repository = GitRepo::new();
    write_version(&repository, "0.1.0");
    repository.commit("🔖 Release v0.1.0");
    repository.annotated_tag("v0.1.0");
    repository.write("feature", "implemented\n");
    repository.commit("✨ Add a feature");
    let previous_declaration = declaration("0.1.0");

    for (state, expected) in [
        (RemoteState::Missing, "missing from the remote"),
        (
            RemoteState::Conflicting("remote tag points to another commit".into()),
            "another commit",
        ),
        (
            RemoteState::Conflicting("remote tag is lightweight".into()),
            "lightweight",
        ),
    ] {
        let tag = FakeTagPublisher(state);
        let error = build_release_plan(
            repository.path(),
            evaluated(&repository, "0.1.0"),
            &GitCliffAnalyzer,
            "2026-11-05",
            |candidate, version, declaration| {
                verify_predecessor_with(
                    repository.path(),
                    candidate,
                    version,
                    declaration,
                    &tag,
                    None,
                    |_| Ok(previous_declaration.clone()),
                    |_, _, _| Ok(Completeness::Complete),
                )
                .map_err(Into::into)
            },
        )
        .unwrap_err();

        assert!(error.to_string().contains(expected), "{error:#}");
    }
}

#[test]
fn prepares_a_release_from_a_detached_ci_checkout() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.write("feature", "implemented\n");
    repository.commit("✨ Add the first feature");
    repository.git(["checkout", "--detach", "--quiet"]);

    let plan = build_release_plan(
        repository.path(),
        evaluated(&repository, "0.0.0"),
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap();
    let release = prepare_release(&plan).unwrap().unwrap();

    assert_eq!(repository.head(), release.to_string());
    assert_eq!(
        repository.git(["show", &format!("{release}:Cargo.toml")]),
        "[package]\nname = \"example\"\nversion = \"0.1.0\""
    );
}

#[test]
fn plan_reads_committed_files_but_prepare_refuses_to_overwrite_a_release_file() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.write("feature", "committed\n");
    repository.commit("✨ Add the first feature");
    repository.write("Cargo.toml", "uncommitted and invalid\n");

    let plan = build_release_plan(
        repository.path(),
        evaluated(&repository, "0.0.0"),
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap();

    assert_eq!(plan.current_version, Version::new(0, 0, 0));
    assert!(is_worktree_dirty(repository.path()).unwrap());
    let head = repository.head();
    let error = prepare_release(&plan).unwrap_err().to_string();
    assert!(
        error.contains("local changes in Cargo.toml would be overwritten"),
        "{error}"
    );
    assert_eq!(repository.head(), head);
}

#[test]
fn prepare_keeps_unrelated_local_changes_and_checks_out_the_release_files() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.write("feature", "committed\n");
    repository.commit("✨ Add the first feature");
    repository.write("feature", "uncommitted\n");
    repository.write("scratch", "untracked\n");

    let plan = build_release_plan(
        repository.path(),
        evaluated(&repository, "0.0.0"),
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap();
    let release = prepare_release(&plan).unwrap().unwrap();

    assert_eq!(repository.head(), release.to_string());
    assert_eq!(
        repository.git(["show", &format!("{release}:feature")]),
        "committed"
    );
    assert_eq!(
        repository.git(["status", "--porcelain"]),
        "M feature\n?? scratch"
    );
    assert_eq!(
        std::fs::read_to_string(repository.path().join("Cargo.toml")).unwrap(),
        "[package]\nname = \"example\"\nversion = \"0.1.0\"\n"
    );
}

fn badge() -> VersionFile {
    VersionFile::Badge(BadgeVersionFile {
        path: ".github/presswerk-badge.svg".into(),
        badge: BadgeOptions::default(),
    })
}

#[test]
fn prepare_writes_several_keys_of_one_file() {
    let repository = GitRepo::new();
    write_version(&repository, "0.38.2");
    let lockfile = "{\n  \"version\": \"0.38.2\",\n  \"packages\": {\n    \"\": { \"version\": \"0.38.2\" }\n  }\n}\n";
    repository.write("package-lock.json", lockfile);
    repository.commit("✨ Add the first feature");
    let mut evaluated = evaluated(&repository, "0.38.2");
    for key in ["version", r#"packages."".version"#] {
        evaluated
            .declaration
            .version_files
            .push(VersionFile::Json(JsonVersionFile {
                path: "package-lock.json".into(),
                json: key.into(),
                spelling: Default::default(),
            }));
    }

    let plan = build_release_plan(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap();
    assert!(render_plan(&plan).contains("package-lock.json  0.38.2 -> 0.39.0"));

    let release = prepare_release(&plan).unwrap().unwrap();
    assert_eq!(
        repository.git(["show", &format!("{release}:package-lock.json")]),
        lockfile.replace("0.38.2", "0.39.0").trim_end()
    );
}

#[test]
fn prepare_generates_the_version_badge_without_reading_it() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.commit("✨ Add the first feature");
    let mut evaluated = evaluated(&repository, "0.0.0");
    evaluated.declaration.version_files.push(badge());

    let plan = build_release_plan(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap();
    assert!(render_plan(&plan).contains(".github/presswerk-badge.svg  0.0.0 -> 0.1.0"));

    let release = prepare_release(&plan).unwrap().unwrap();
    let svg = repository.git(["show", &format!("{release}:.github/presswerk-badge.svg")]);
    assert!(svg.starts_with("<svg "));
    assert!(svg.contains("<title>Version 0.1.0, released with Presswerk</title>"));
}

#[test]
fn a_badge_alone_does_not_carry_the_version() {
    let repository = GitRepo::new();
    repository.write(".github/presswerk-badge.svg", "<svg>stale</svg>\n");
    repository.commit("✨ Add the first feature");
    let mut evaluated = evaluated(&repository, "0.0.0");
    evaluated.declaration.version_files = vec![badge()];

    let error = build_release_plan(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap_err();

    assert!(error.to_string().contains("carries the version"));
}

#[test]
fn the_release_commit_names_the_declared_tag() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.commit("✨ Add the first feature");
    let mut evaluated = evaluated(&repository, "0.0.0");
    evaluated.declaration.tag.format = "release-{version}".into();

    let plan = build_release_plan(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap();
    assert_eq!(plan.next_tag.as_deref(), Some("release-0.1.0"));

    let release = prepare_release(&plan).unwrap().unwrap();
    assert_eq!(
        repository.git(["show", "--format=%s", "--no-patch", &release.to_string()]),
        "🔖 Release release-0.1.0"
    );
}

#[test]
fn the_plan_of_a_release_without_publishers_says_so() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.commit("✨ Add the first feature");
    let mut evaluated = evaluated(&repository, "0.0.0");
    evaluated
        .declaration
        .publishers
        .remove_type("github-release");

    let plan = build_release_plan(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap();

    assert!(render_plan(&plan).contains("\npublishers\n  none\n\nnotes\n"));
}

#[test]
fn the_plan_marks_the_bump_of_each_commit_and_stars_those_that_set_the_next_version() {
    let repository = GitRepo::new();
    write_version(&repository, "0.1.0");
    repository.commit("✨ Add the first feature");
    repository.annotated_tag("v0.1.0");
    repository.write("feature", "implemented\n");
    let feature = repository.commit("✨ Add the second feature");
    repository.write("fix", "fixed\n");
    let fix = repository.commit("🐛 Fix the second feature");
    repository.write("README.md", "documented\n");
    let docs = repository.commit("📝 Document the feature");
    let previous = predecessor(&repository, "0.1.0");

    let plan = build_release_plan(
        repository.path(),
        evaluated(&repository, "0.1.0"),
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(Some(previous.clone())),
    )
    .unwrap();

    assert!(render_plan(&plan).contains(&format!(
        concat!(
            "analyzed commits   3\n",
            "  1 minor, 1 patch, 1 none\n",
            "   {}  📝 Document the feature\n",
            " p {}  🐛 Fix the second feature\n",
            "*m {}  ✨ Add the second feature\n",
            "next version       0.2.0\n",
        ),
        &docs[..7],
        &fix[..7],
        &feature[..7],
    )));
}

#[test]
fn the_plan_stars_no_commit_when_none_bumps_the_version() {
    let repository = GitRepo::new();
    write_version(&repository, "0.1.0");
    repository.commit("✨ Add the first feature");
    repository.annotated_tag("v0.1.0");
    repository.write("README.md", "documented\n");
    let docs = repository.commit("📝 Document the feature");
    let previous = predecessor(&repository, "0.1.0");

    let plan = build_release_plan(
        repository.path(),
        evaluated(&repository, "0.1.0"),
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(Some(previous.clone())),
    )
    .unwrap();

    assert!(render_plan(&plan).contains(&format!(
        concat!(
            "analyzed commits   1\n",
            "  1 none\n",
            "   {}  📝 Document the feature\n",
            "next version       none",
        ),
        &docs[..7],
    )));
}

#[test]
fn the_plan_lists_each_publisher_with_its_release_and_assets() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.commit("✨ Add the first feature");
    let mut evaluated = evaluated(&repository, "0.0.0");
    evaluated.declaration.publishers = github_release(
        "owner/project",
        BTreeMap::from([(
            "example-x86_64-linux".into(),
            "/nix/store/abc-example-0.1.0/bin/example".into(),
        )]),
    );

    let plan = build_release_plan(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap();

    assert!(render_plan(&plan).contains(concat!(
        "\npublishers\n",
        "  github-release.default  owner/project\n",
        "    release  v0.1.0\n",
        "    asset    example-x86_64-linux\n",
    )));
}

fn oci_image_publisher(tags: &[&str], aliases: &[&str]) -> OciImageDeclaration {
    OciImageDeclaration {
        repository: "ghcr.io/owner/project".into(),
        platforms: BTreeMap::from([
            ("linux/amd64".into(), "/nix/store/abc-image.tar.gz".into()),
            ("linux/arm64".into(), "/nix/store/def-image.tar.gz".into()),
        ]),
        tags: tags.iter().map(|tag| (*tag).into()).collect(),
        aliases: aliases.iter().map(|alias| (*alias).into()).collect(),
        public: false,
        compression: Compression::default(),
        username: Credential::env("REGISTRY_USERNAME"),
        password: Credential::env("REGISTRY_TOKEN"),
    }
}

#[test]
fn the_plan_rejects_a_tag_that_only_the_next_version_makes_invalid() {
    let repository = GitRepo::new();
    write_version(&repository, "0.9.0");
    repository.commit("✨ Add the first feature");
    let mut evaluated = evaluated(&repository, "0.9.0");
    // 128 characters with the sample version 1.2.3 and with 0.9.0, 129 with the next, 0.10.0.
    let template = format!("{}{{version}}", "a".repeat(123));
    evaluated.declaration.publishers.insert(
        "oci-image",
        "default",
        oci_image_publisher(&[&template], &[]),
    );

    let error = build_release_plan(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap_err()
    .to_string();

    assert!(error.starts_with("oci-image.default: OCI tag"), "{error}");
    assert!(error.contains("at most 128 characters"), "{error}");
}

#[test]
fn the_plan_lists_oci_images_and_rendered_tags_before_the_release() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.commit("✨ Add the first feature");
    let mut evaluated = evaluated(&repository, "0.0.0");
    evaluated.declaration.publishers.insert(
        "oci-image",
        "default",
        oci_image_publisher(&["{version}"], &["latest", "{major}.{minor}"]),
    );

    let plan = build_release_plan(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap();

    assert!(render_plan(&plan).contains(concat!(
        "\npublishers\n",
        "  oci-image.default  ghcr.io/owner/project\n",
        "    image    linux/amd64\n",
        "    image    linux/arm64\n",
        "    tag      0.1.0\n",
        "    alias    latest\n",
        "    alias    0.1\n",
        "  github-release.default  owner/project\n",
        "    release  v0.1.0\n",
    )));
}

#[test]
fn the_plan_lists_an_oci_helm_chart_under_its_release_tag() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.commit("✨ Add the first feature");
    let mut evaluated = evaluated(&repository, "0.0.0");
    evaluated.declaration.publishers.insert(
        "oci-helm",
        "default",
        OciHelmDeclaration {
            repository: "ghcr.io/owner/charts/project".into(),
            chart: "/nix/store/abc-project-0.1.0.tgz".into(),
            public: true,
            username: Credential::env("REGISTRY_USERNAME"),
            password: Credential::env("REGISTRY_TOKEN"),
        },
    );

    let plan = build_release_plan(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap();

    assert!(render_plan(&plan).contains(concat!(
        "  oci-helm.default  ghcr.io/owner/charts/project\n",
        "    tag      ghcr.io/owner/charts/project:0.1.0\n",
        "  github-release.default  owner/project\n",
    )));
}

#[test]
fn the_plan_rejects_an_oci_helm_tag_shared_with_an_oci_image_publisher() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.commit("✨ Add the first feature");
    let mut evaluated = evaluated(&repository, "0.0.0");
    // Only the next version collides: the alias names it, and the chart's tag is the version.
    // Each type's Nix module derives the claims into the declaration, as tag templates.
    let claimed = |declaration: serde_json::Value, keys: &[&str]| {
        let mut declaration = declaration;
        declaration["claims"] = keys
            .iter()
            .map(|key| serde_json::json!({ "destination": "oci://ghcr.io/owner/project", "key": key }))
            .collect();
        declaration
    };
    evaluated.declaration.publishers.insert(
        "oci-image",
        "image",
        claimed(
            serde_json::to_value(oci_image_publisher(&["v{version}"], &["0.1.0"])).unwrap(),
            &["v{version}", "0.1.0"],
        ),
    );
    evaluated.declaration.publishers.insert(
        "oci-helm",
        "chart",
        claimed(
            serde_json::to_value(OciHelmDeclaration {
                repository: "ghcr.io/owner/project".into(),
                chart: "/nix/store/abc-project-0.1.0.tgz".into(),
                public: true,
                username: Credential::env("REGISTRY_USERNAME"),
                password: Credential::env("REGISTRY_TOKEN"),
            })
            .unwrap(),
            &["{version}"],
        ),
    );

    let error = build_release_plan(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap_err()
    .to_string();

    assert!(
        error.contains("publishers.oci-image.image and publishers.oci-helm.chart"),
        "{error}"
    );
    assert!(error.contains("both claim 0.1.0"), "{error}");
}

#[test]
fn conventional_commits_plan_notes_and_a_conventional_release_commit() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.commit("chore: Begin the project");
    repository.write("feature", "implemented\n");
    repository.commit("feat(cli): Add --json");
    repository.write("fix", "fixed\n");
    repository.commit("fix: Keep the tag order stable");
    repository.write("unrelated", "changed\n");
    repository.commit("Update the readme");
    let mut evaluated = evaluated(&repository, "0.0.0");
    evaluated.declaration.analyzer = Analyzer::Conventional {
        conventional: ConventionalAnalyzer {
            catalog: conventional_catalog(),
        },
    };

    let plan = build_release_plan(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-12",
        |_, _, _| Ok(None),
    )
    .unwrap();

    assert_eq!(plan.next_version, Some(Version::new(0, 1, 0)));
    assert_eq!(plan.analysis.commits.len(), 3);
    assert_eq!(
        plan.notes,
        "### Features\n\n- **cli:** Add --json\n\n### Bug fixes\n\n- Keep the tag order stable\n\n### Chores\n\n- Begin the project\n"
    );
    assert_eq!(
        plan.release_subject.as_deref(),
        Some("chore(release): v0.1.0")
    );

    let release = prepare_release(&plan).unwrap().unwrap();
    assert_eq!(
        repository.git(["show", "--format=%s", "--no-patch", &release.to_string()]),
        "chore(release): v0.1.0"
    );
}

#[test]
fn prepares_a_cargo_workspace_release() {
    let repository = GitRepo::new();
    repository.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\nversion = \"0.1.0\"\n",
    );
    repository.write(
        "crates/a/Cargo.toml",
        "[package]\nname = \"a\"\nversion.workspace = true\n",
    );
    repository.write(
        "crates/b/Cargo.toml",
        "[package]\nname = \"b\"\nversion = \"3.0.0\"\n",
    );
    let lock = "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"b\"\nversion = \"3.0.0\"\n";
    repository.write("Cargo.lock", lock);
    repository.commit("✨ Add the first feature");
    let mut evaluated = evaluated(&repository, "0.1.0");
    evaluated.declaration.version_files = vec![
        VersionFile::Toml(TomlVersionFile {
            path: "Cargo.toml".into(),
            toml: "workspace.package.version".into(),
            spelling: Default::default(),
        }),
        VersionFile::CargoWorkspace(CargoWorkspaceVersionFile {
            path: "Cargo.lock".into(),
            cargo_workspace: "Cargo.toml".into(),
        }),
    ];

    let plan = build_release_plan(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap();
    assert!(render_plan(&plan).contains("Cargo.lock  0.1.0 -> 0.2.0"));

    let release = prepare_release(&plan).unwrap().unwrap();
    assert_eq!(
        repository.git(["show", &format!("{release}:Cargo.lock")]),
        lock.replacen("0.1.0", "0.2.0", 1).trim_end()
    );
    assert!(
        repository
            .git(["show", &format!("{release}:Cargo.toml")])
            .contains("version = \"0.2.0\"")
    );
}

#[test]
fn prepares_a_cargo_workspace_and_an_own_version_member_in_one_lock_file() {
    let repository = GitRepo::new();
    repository.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.package]\nversion = \"0.1.0\"\n",
    );
    repository.write(
        "a/Cargo.toml",
        "[package]\nname = \"a\"\nversion.workspace = true\n",
    );
    repository.write(
        "b/Cargo.toml",
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n",
    );
    let lock = "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"b\"\nversion = \"0.1.0\"\n";
    repository.write("Cargo.lock", lock);
    repository.commit("✨ Add the first feature");
    let mut evaluated = evaluated(&repository, "0.1.0");
    evaluated.declaration.version_files = vec![
        VersionFile::Toml(TomlVersionFile {
            path: "Cargo.toml".into(),
            toml: "workspace.package.version".into(),
            spelling: Default::default(),
        }),
        VersionFile::CargoWorkspace(CargoWorkspaceVersionFile {
            path: "Cargo.lock".into(),
            cargo_workspace: "Cargo.toml".into(),
        }),
        VersionFile::Toml(TomlVersionFile {
            path: "b/Cargo.toml".into(),
            toml: "package.version".into(),
            spelling: Default::default(),
        }),
        VersionFile::CargoLock(CargoLockVersionFile {
            path: "Cargo.lock".into(),
            cargo_lock: "b".into(),
        }),
    ];

    let plan = build_release_plan(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-05",
        |_, _, _| Ok(None),
    )
    .unwrap();
    let release = prepare_release(&plan).unwrap().unwrap();

    assert_eq!(
        repository.git(["show", &format!("{release}:Cargo.lock")]),
        lock.replace("0.1.0", "0.2.0").trim_end()
    );
    assert!(
        repository
            .git(["show", &format!("{release}:b/Cargo.toml")])
            .contains("version = \"0.2.0\"")
    );
}

/// Plans the release of `HEAD` with `--pre` as `pre`, with the tag of `current` as the previous
/// release.
fn plan_with_pre(
    repository: &GitRepo,
    current: &str,
    pre: Option<PreReleaseIdentifier>,
) -> anyhow::Result<ReleasePlan> {
    build_release_plan_with_pre(
        repository.path(),
        evaluated(repository, current),
        &GitCliffAnalyzer,
        "2026-11-05",
        pre,
        |_, version, _| Ok(Some(predecessor(repository, &version.to_string()))),
    )
}

/// Prepares the planned release and tags it as `publish` would; returns its version.
fn prepare_and_tag(repository: &GitRepo, plan: &ReleasePlan) -> String {
    prepare_release(plan).unwrap().unwrap();
    let version = plan.next_version.as_ref().unwrap().to_string();
    repository.annotated_tag(&format!("v{version}"));
    version
}

fn final_release_1_3_0() -> GitRepo {
    let repository = GitRepo::new();
    write_version(&repository, "1.3.0");
    repository.write(
        "CHANGELOG.md",
        "# Changelog\n\n## [1.3.0] - 2026-10-01\n\nEarlier release.\n",
    );
    repository.commit("🔖 Release v1.3.0");
    repository.annotated_tag("v1.3.0");
    repository
}

fn subjects(plan: &ReleasePlan) -> Vec<&str> {
    plan.analysis
        .commits
        .iter()
        .map(|commit| commit.subject.as_str())
        .collect()
}

#[test]
fn prepares_a_release_candidate_series_and_promotes_it() {
    let repository = final_release_1_3_0();
    repository.write("export", "implemented\n");
    repository.commit("✨ Add export");

    let plan = plan_with_pre(&repository, "1.3.0", Some(PreReleaseIdentifier::Rc)).unwrap();
    assert_eq!(plan.series_base, None);
    assert!(render_plan(&plan).contains("Run `presswerk prepare --pre rc` to commit 1.4.0-rc.1."));
    assert_eq!(prepare_and_tag(&repository, &plan), "1.4.0-rc.1");

    repository.write("export", "fixed on macOS\n");
    repository.commit("🐛 Fix export on macOS");
    let plan = plan_with_pre(&repository, "1.4.0-rc.1", Some(PreReleaseIdentifier::Rc)).unwrap();
    // The series is analyzed since 1.3.0, the notes list only what came since rc.1.
    assert_eq!(plan.series_base.as_ref().unwrap().tag, "v1.3.0");
    assert!(render_plan(&plan).contains("series base        v1.3.0 ("));
    assert_eq!(subjects(&plan), ["🐛 Fix export on macOS"]);
    assert_eq!(prepare_and_tag(&repository, &plan), "1.4.0-rc.2");

    // Nothing release-worthy since rc.2 makes no rc.3.
    repository.write("README.md", "documented\n");
    repository.commit("📝 Document export");
    let plan = plan_with_pre(&repository, "1.4.0-rc.2", Some(PreReleaseIdentifier::Rc)).unwrap();
    assert_eq!(plan.next_version, None);

    let plan = plan_with_pre(&repository, "1.4.0-rc.2", None).unwrap();
    assert_eq!(
        subjects(&plan),
        [
            "📝 Document export",
            "🔖 Release v1.4.0-rc.2",
            "🐛 Fix export on macOS",
            "🔖 Release v1.4.0-rc.1",
            "✨ Add export"
        ]
    );
    assert!(render_plan(&plan).contains("Run `presswerk prepare` to commit 1.4.0."));
    assert_eq!(prepare_and_tag(&repository, &plan), "1.4.0");

    let changelog = repository.git(["show", "HEAD:CHANGELOG.md"]);
    let section = |version: &str| {
        changelog
            .find(&format!("## [{version}] - 2026-11-05"))
            .unwrap_or_else(|| panic!("no section for {version}:\n{changelog}"))
    };
    // The final section covers the whole series; the pre-release sections stay below it.
    assert!(section("1.4.0") < section("1.4.0-rc.2"));
    assert!(section("1.4.0-rc.2") < section("1.4.0-rc.1"));
    assert!(section("1.4.0-rc.1") < changelog.find("## [1.3.0]").unwrap());
    let final_notes = &changelog[section("1.4.0")..section("1.4.0-rc.2")];
    for line in ["- Add export", "- Fix export on macOS", "- Document export"] {
        assert!(
            final_notes.contains(line),
            "{line} missing in {final_notes}"
        );
    }
    let rc2_notes = &changelog[section("1.4.0-rc.2")..section("1.4.0-rc.1")];
    assert!(rc2_notes.contains("- Fix export on macOS"));
    assert!(!rc2_notes.contains("- Add export"));
    assert_eq!(
        repository.git(["show", "HEAD:Cargo.toml"]),
        "[package]\nname = \"example\"\nversion = \"1.4.0\""
    );
}

/// Plans like [`plan_with_pre`] with a PEP 440 spelled `python/pyproject.toml` beside
/// `Cargo.toml`.
fn plan_with_pyproject(
    repository: &GitRepo,
    current: &str,
    pre: Option<PreReleaseIdentifier>,
) -> ReleasePlan {
    let mut evaluated = evaluated(repository, current);
    evaluated
        .declaration
        .version_files
        .push(VersionFile::Toml(TomlVersionFile {
            path: "python/pyproject.toml".into(),
            toml: "project.version".into(),
            spelling: Spelling::Pep440,
        }));
    build_release_plan_with_pre(
        repository.path(),
        evaluated,
        &GitCliffAnalyzer,
        "2026-11-05",
        pre,
        |_, version, _| Ok(Some(predecessor(repository, &version.to_string()))),
    )
    .unwrap()
}

#[test]
fn the_plan_shows_each_version_file_in_its_spelling() {
    let repository = final_release_1_3_0();
    repository.write(
        "python/pyproject.toml",
        "[project]\nname = \"example\"\nversion = \"1.3.0\"\n",
    );
    repository.write("export", "implemented\n");
    repository.commit("✨ Add export");

    let plan = plan_with_pyproject(&repository, "1.3.0", Some(PreReleaseIdentifier::Rc));
    let rendered = render_plan(&plan);
    assert!(rendered.contains("  Cargo.toml  1.3.0 -> 1.4.0-rc.1\n"));
    assert!(rendered.contains("  python/pyproject.toml  1.3.0 -> 1.4.0rc1\n"));
    assert_eq!(prepare_and_tag(&repository, &plan), "1.4.0-rc.1");

    repository.write("export", "fixed on macOS\n");
    repository.commit("🐛 Fix export on macOS");
    let plan = plan_with_pyproject(&repository, "1.4.0-rc.1", Some(PreReleaseIdentifier::Rc));
    let rendered = render_plan(&plan);
    assert!(rendered.contains("  Cargo.toml  1.4.0-rc.1 -> 1.4.0-rc.2\n"));
    assert!(rendered.contains("  python/pyproject.toml  1.4.0rc1 -> 1.4.0rc2\n"));
    let file = &plan.version_files[1];
    assert_eq!(
        (file.current.to_string(), file.next.to_string()),
        ("1.4.0-rc.1".into(), "1.4.0-rc.2".into())
    );
}

#[test]
fn a_breaking_change_during_a_series_raises_its_target() {
    let repository = final_release_1_3_0();
    repository.write("export", "implemented\n");
    repository.commit("✨ Add export");
    let plan = plan_with_pre(&repository, "1.3.0", Some(PreReleaseIdentifier::Rc)).unwrap();
    assert_eq!(prepare_and_tag(&repository, &plan), "1.4.0-rc.1");

    repository.write("api", "removed\n");
    repository.commit("💥 Remove the old API");
    let plan = plan_with_pre(&repository, "1.4.0-rc.1", Some(PreReleaseIdentifier::Rc)).unwrap();
    assert_eq!(
        plan.next_version,
        Some(Version::parse("2.0.0-rc.1").unwrap())
    );
    let plan = plan_with_pre(&repository, "1.4.0-rc.1", None).unwrap();
    assert_eq!(plan.next_version, Some(Version::new(2, 0, 0)));
}

#[test]
fn switches_pre_release_identifiers_only_forward() {
    let repository = final_release_1_3_0();
    repository.write("export", "implemented\n");
    repository.commit("✨ Add export");
    let plan = plan_with_pre(&repository, "1.3.0", Some(PreReleaseIdentifier::Alpha)).unwrap();
    assert_eq!(prepare_and_tag(&repository, &plan), "1.4.0-alpha.1");

    // Moving on to beta needs no new commit.
    let plan = plan_with_pre(
        &repository,
        "1.4.0-alpha.1",
        Some(PreReleaseIdentifier::Beta),
    )
    .unwrap();
    assert_eq!(prepare_and_tag(&repository, &plan), "1.4.0-beta.1");

    repository.write("export", "fixed\n");
    repository.commit("🐛 Fix export");
    let error = plan_with_pre(
        &repository,
        "1.4.0-beta.1",
        Some(PreReleaseIdentifier::Alpha),
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("--pre alpha would go back from 1.4.0-beta.1"),
        "{error}"
    );
}

#[test]
fn starts_the_first_release_as_a_pre_release() {
    let repository = GitRepo::new();
    write_version(&repository, "0.0.0");
    repository.commit("🎉 Begin project");
    repository.write("feature", "implemented\n");
    repository.commit("✨ Add a feature");
    let plan = build_release_plan_with_pre(
        repository.path(),
        evaluated(&repository, "0.0.0"),
        &GitCliffAnalyzer,
        "2026-11-05",
        Some(PreReleaseIdentifier::Rc),
        |_, _, _| Ok(None),
    )
    .unwrap();
    assert_eq!(prepare_and_tag(&repository, &plan), "0.1.0-rc.1");

    repository.write("feature", "fixed\n");
    repository.commit("🐛 Fix the feature");
    // No final release below the series: it is analyzed from the root.
    let plan = plan_with_pre(&repository, "0.1.0-rc.1", None).unwrap();
    assert_eq!(plan.series_base, None);
    assert_eq!(plan.next_version, Some(Version::new(0, 1, 0)));
    assert_eq!(
        subjects(&plan),
        [
            "🐛 Fix the feature",
            "🔖 Release v0.1.0-rc.1",
            "✨ Add a feature",
            "🎉 Begin project"
        ]
    );
}

#[test]
fn promotes_a_pre_release_that_prepare_did_not_make() {
    let repository = final_release_1_3_0();
    repository.write("export", "implemented\n");
    repository.commit("✨ Add export");
    write_version(&repository, "1.4.0-preview.1");
    repository.commit("🔖 Release v1.4.0-preview.1");
    repository.annotated_tag("v1.4.0-preview.1");

    let plan = plan_with_pre(&repository, "1.4.0-preview.1", None).unwrap();
    assert_eq!(plan.series_base.as_ref().unwrap().tag, "v1.3.0");
    assert_eq!(prepare_and_tag(&repository, &plan), "1.4.0");
}

#[test]
fn continues_only_the_pre_releases_that_pre_prepares() {
    let repository = final_release_1_3_0();
    repository.write("export", "implemented\n");
    repository.commit("✨ Add export");
    write_version(&repository, "1.4.0-preview.1");
    repository.commit("🔖 Release v1.4.0-preview.1");
    repository.annotated_tag("v1.4.0-preview.1");
    repository.write("export", "fixed\n");
    repository.commit("🐛 Fix export");

    let error = plan_with_pre(
        &repository,
        "1.4.0-preview.1",
        Some(PreReleaseIdentifier::Rc),
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("1.4.0-preview.1 is not a pre-release that `--pre` continues"),
        "{error}"
    );
}

/// A repository with `v1.2.0` released, later releases on its main branch, one per entry of
/// `later`, and `release/v1.2.x` started at `v1.2.0` and checked out.
fn release_line_1_2_x(later: &[&str]) -> GitRepo {
    let repository = GitRepo::new();
    write_version(&repository, "1.2.0");
    repository.write(
        "CHANGELOG.md",
        "# Changelog\n\n## [1.2.0] - 2026-10-01\n\nEarlier release.\n",
    );
    repository.commit("🔖 Release v1.2.0");
    repository.annotated_tag("v1.2.0");
    for version in later {
        repository.write("main", format!("towards {version}\n"));
        repository.commit("💥 Change the configuration format");
        write_version(&repository, version);
        repository.commit(&format!("🔖 Release v{version}"));
        repository.annotated_tag(&format!("v{version}"));
    }
    repository.git(["switch", "--quiet", "--create", "release/v1.2.x", "v1.2.0"]);
    repository
}

fn reaches_another_line(error: &anyhow::Error, version: &str, tag: &str) {
    let message = error.to_string();
    assert!(
        message.starts_with(&format!("next version {version} reaches release tag {tag}")),
        "{message}"
    );
}

#[test]
fn prepares_a_maintenance_release_on_a_release_line() {
    let repository = release_line_1_2_x(&["2.0.0"]);
    repository.write("path", "checked\n");
    repository.commit("🐛 Refuse path traversal");

    let plan = plan_with_pre(&repository, "1.2.0", None).unwrap();
    // The previous release is the one the line maintains, not the newer one on main.
    assert_eq!(plan.previous_release.as_ref().unwrap().tag, "v1.2.0");
    assert_eq!(subjects(&plan), ["🐛 Refuse path traversal"]);
    assert_eq!(prepare_and_tag(&repository, &plan), "1.2.1");

    repository.write("path", "checked twice\n");
    repository.commit("🐛 Check symbolic links too");
    let plan = plan_with_pre(&repository, "1.2.1", None).unwrap();
    assert_eq!(plan.previous_release.as_ref().unwrap().tag, "v1.2.1");
    assert_eq!(prepare_and_tag(&repository, &plan), "1.2.2");
}

#[test]
fn a_release_line_refuses_a_version_that_reaches_the_next_line() {
    let repository = release_line_1_2_x(&["1.3.0", "2.0.0"]);
    repository.write("export", "implemented\n");
    repository.commit("✨ Add export");
    let error = plan_with_pre(&repository, "1.2.0", None).unwrap_err();
    reaches_another_line(&error, "1.3.0", "v1.3.0");

    // A pre-release of that version reaches it too.
    let error = plan_with_pre(&repository, "1.2.0", Some(PreReleaseIdentifier::Rc)).unwrap_err();
    reaches_another_line(&error, "1.3.0-rc.1", "v1.3.0");
}

#[test]
fn a_release_line_refuses_a_version_above_a_pre_release_of_the_next_line() {
    let repository = release_line_1_2_x(&["1.3.0-rc.1"]);
    repository.write("export", "implemented\n");
    repository.commit("✨ Add export");
    let error = plan_with_pre(&repository, "1.2.0", None).unwrap_err();
    reaches_another_line(&error, "1.3.0", "v1.3.0-rc.1");
}

#[test]
fn a_release_line_takes_versions_that_no_other_line_has_released() {
    let repository = release_line_1_2_x(&["2.0.0"]);
    repository.write("export", "implemented\n");
    repository.commit("✨ Add export");
    let plan = plan_with_pre(&repository, "1.2.0", None).unwrap();
    assert_eq!(plan.next_version, Some(Version::new(1, 3, 0)));
}

#[test]
fn a_release_line_prepares_pre_releases() {
    let repository = release_line_1_2_x(&["2.0.0"]);
    repository.write("path", "checked\n");
    repository.commit("🐛 Refuse path traversal");
    let plan = plan_with_pre(&repository, "1.2.0", Some(PreReleaseIdentifier::Rc)).unwrap();
    assert_eq!(prepare_and_tag(&repository, &plan), "1.2.1-rc.1");

    let plan = plan_with_pre(&repository, "1.2.1-rc.1", None).unwrap();
    assert_eq!(plan.series_base.as_ref().unwrap().tag, "v1.2.0");
    assert_eq!(prepare_and_tag(&repository, &plan), "1.2.1");
}

#[test]
fn main_refuses_a_version_that_a_release_line_started_too_early_has_taken() {
    let repository = release_line_1_2_x(&[]);
    repository.write("path", "checked\n");
    repository.commit("🐛 Check paths");
    let plan = plan_with_pre(&repository, "1.2.0", None).unwrap();
    assert_eq!(prepare_and_tag(&repository, &plan), "1.2.1");

    repository.git(["switch", "--quiet", "-"]);
    repository.write("cache", "fixed\n");
    repository.commit("🐛 Fix the cache");
    let error = plan_with_pre(&repository, "1.2.0", None).unwrap_err();
    reaches_another_line(&error, "1.2.1", "v1.2.1");

    // Merging the line into main makes its release the previous release of main.
    repository.git([
        "merge",
        "--quiet",
        "--no-ff",
        "--message",
        "🔀 Merge release/v1.2.x",
        "release/v1.2.x",
    ]);
    let plan = plan_with_pre(&repository, "1.2.1", None).unwrap();
    assert_eq!(plan.previous_release.as_ref().unwrap().tag, "v1.2.1");
    assert_eq!(plan.next_version, Some(Version::new(1, 2, 2)));
}
