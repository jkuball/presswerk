mod support;

use git2::Oid;
use presswerk::analysis::GitCliffAnalyzer;
use presswerk::declaration::{
    Analyzer, Changelog, GitmojiAnalyzer, Publishers, ReleaseDeclaration, Tag,
};
use presswerk::describe::{DescribeOptions, Description, Format, describe_evaluated};
use presswerk::evaluation::EvaluatedReleaseDeclaration;
use semver::Version;
use std::process::Command;
use support::{GitRepo, gitmoji_catalog};

fn evaluated(repository: &GitRepo, version: &str) -> EvaluatedReleaseDeclaration {
    let version = Version::parse(version).unwrap();
    EvaluatedReleaseDeclaration {
        commit: Oid::from_str(&repository.head()).unwrap(),
        declaration: ReleaseDeclaration {
            schema_version: 0,
            stable: version.major >= 1,
            version,
            version_files: Vec::new(),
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
            publishers: Publishers::new(),
            trusted_predecessor: None,
            impure: false,
        },
    }
}

fn options(format: Format) -> DescribeOptions {
    DescribeOptions {
        label: None,
        format,
        analyze: true,
    }
}

fn run(repository: &GitRepo, version: &str, options: &DescribeOptions) -> Description {
    describe_evaluated(
        repository.path(),
        &evaluated(repository, version),
        options,
        &GitCliffAnalyzer,
    )
    .unwrap()
}

fn error(repository: &GitRepo, version: &str, options: &DescribeOptions) -> String {
    format!(
        "{:#}",
        describe_evaluated(
            repository.path(),
            &evaluated(repository, version),
            options,
            &GitCliffAnalyzer,
        )
        .unwrap_err()
    )
}

fn committer_seconds(repository: &GitRepo) -> u64 {
    repository
        .git(["log", "-1", "--format=%ct"])
        .parse()
        .unwrap()
}

/// A repository with release v`version` tagged, followed by a commit with `subject`.
fn released(version: &str, subject: &str) -> GitRepo {
    let repository = GitRepo::new();
    repository.commit_version(version, &format!("🔖 Release v{version}"));
    repository.annotated_tag(&format!("v{version}"));
    repository.write("change", subject);
    repository.commit(subject);
    repository
}

#[test]
fn describes_a_feature_after_a_release_as_the_next_minor_version() {
    let repository = released("1.2.3", "✨ Add a feature");
    let (seconds, sha) = (committer_seconds(&repository), repository.head());

    let description = run(&repository, "1.2.3", &options(Format::Semver));

    assert_eq!(description.version, format!("1.3.0-dev.{seconds}.g{sha}"));
    assert_eq!(description.notice, None);
    assert!(Version::parse(&description.version).unwrap() > Version::new(1, 2, 3));
}

#[test]
fn describes_the_same_revision_as_the_same_version() {
    let repository = released("1.2.3", "🐛 Fix a bug");
    for format in [Format::Semver, Format::Pep440] {
        let first = run(&repository, "1.2.3", &options(format));
        let second = run(&repository, "1.2.3", &options(format));
        assert_eq!(first, second);
    }
}

#[test]
fn spells_pep440_from_the_commit_time_and_sha() {
    let repository = released("1.2.3", "✨ Add a feature");
    let (seconds, sha) = (committer_seconds(&repository), repository.head());
    let dev = seconds * 1_000_000_000 + u64::from_str_radix(&sha[..7], 16).unwrap();

    let description = run(&repository, "1.2.3", &options(Format::Pep440));

    assert_eq!(description.version, format!("1.3.0.dev{dev}"));
}

#[test]
fn uses_the_patch_bump_with_a_notice_when_no_commit_requires_a_release() {
    let repository = released("1.2.3", "📝 Document the project");

    let description = run(&repository, "1.2.3", &options(Format::Semver));

    assert!(description.version.starts_with("1.2.4-dev."));
    assert_eq!(
        description.notice.as_deref(),
        Some("no commit since v1.2.3 requires a release; using the minimum patch bump")
    );
}

#[test]
fn describes_the_release_commit_itself_with_the_patch_bump() {
    let repository = GitRepo::new();
    repository.commit_version("1.2.3", "🔖 Release v1.2.3");
    repository.annotated_tag("v1.2.3");

    let description = run(&repository, "1.2.3", &options(Format::Semver));

    assert!(description.version.starts_with("1.2.4-dev."));
    assert!(description.notice.is_some());
}

#[test]
fn counts_every_commit_before_the_first_release() {
    let repository = GitRepo::new();
    repository.write("feature", "implemented\n");
    repository.commit("✨ Add the first feature");

    let description = run(&repository, "0.0.0", &options(Format::Semver));

    assert!(
        description.version.starts_with("0.1.0-dev."),
        "{description:?}"
    );
    assert_eq!(description.notice, None);
}

#[test]
fn names_the_commit_when_nothing_before_the_first_release_requires_one() {
    let repository = GitRepo::new();
    repository.write("README.md", "documented\n");
    repository.commit("📝 Document the project");
    let short = &repository.head()[..7];

    let description = run(&repository, "0.0.0", &options(Format::Semver));

    assert!(description.version.starts_with("0.0.1-dev."));
    assert_eq!(
        description.notice,
        Some(format!(
            "no commit up to {short} requires a release; using the minimum patch bump"
        ))
    );
}

#[test]
fn describes_above_the_core_of_a_committed_pre_release() {
    let repository = released("1.4.0-rc.2", "📝 Document the candidate");
    let patch = run(&repository, "1.4.0-rc.2", &options(Format::Semver));
    assert!(patch.version.starts_with("1.4.1-dev."), "{patch:?}");
    assert!(Version::parse(&patch.version).unwrap() > Version::parse("1.4.0").unwrap());

    let repository = released("1.4.0-rc.2", "✨ Add a feature");
    let minor = run(&repository, "1.4.0-rc.2", &options(Format::Pep440));
    assert!(minor.version.starts_with("1.5.0.dev"), "{minor:?}");
}

#[test]
fn takes_the_label_into_the_semver_version() {
    let repository = released("1.2.3", "🐛 Fix a bug");
    let options = DescribeOptions {
        label: Some("pr123".into()),
        ..options(Format::Semver)
    };

    let description = run(&repository, "1.2.3", &options);

    assert!(description.version.starts_with("1.2.4-pr123."));
}

#[test]
fn refuses_a_label_that_is_no_semver_identifier() {
    let repository = released("1.2.3", "🐛 Fix a bug");
    for label in ["pr.1", "pr_1", "", "007"] {
        let options = DescribeOptions {
            label: Some(label.into()),
            ..options(Format::Semver)
        };
        assert!(
            error(&repository, "1.2.3", &options).contains("no SemVer pre-release identifier"),
            "{label}"
        );
    }
}

#[test]
fn fails_without_the_release_tag_and_points_to_no_analyze() {
    let repository = released("1.2.3", "✨ Add a feature");
    repository.git(["tag", "--delete", "v1.2.3"]);

    let message = error(&repository, "1.2.3", &options(Format::Semver));
    assert!(message.contains("release tag v1.2.3"), "{message}");
    assert!(message.contains("--no-analyze"), "{message}");

    let description = run(
        &repository,
        "1.2.3",
        &DescribeOptions {
            analyze: false,
            ..options(Format::Semver)
        },
    );
    assert!(description.version.starts_with("1.2.4-dev."));
    assert_eq!(description.notice, None);
}

#[test]
fn fails_in_a_shallow_clone_and_points_to_no_analyze() {
    let origin = released("1.2.3", "✨ Add a feature");
    let clone = GitRepo::new();
    let output = Command::new("git")
        .args(["fetch", "--quiet", "--depth=1", "--tags"])
        .arg(format!("file://{}", origin.path().display()))
        .arg("HEAD")
        .current_dir(clone.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    clone.git(["checkout", "--quiet", "FETCH_HEAD"]);

    let message = error(&clone, "1.2.3", &options(Format::Semver));
    assert!(message.contains("shallow"), "{message}");
    assert!(message.contains("--no-analyze"), "{message}");

    let description = run(
        &clone,
        "1.2.3",
        &DescribeOptions {
            analyze: false,
            ..options(Format::Pep440)
        },
    );
    assert!(description.version.starts_with("1.2.4.dev"));
}

#[test]
fn fails_when_the_release_tag_is_no_ancestor() {
    let repository = released("1.2.3", "✨ Add a feature");
    repository.git(["checkout", "--quiet", "--orphan", "other"]);
    repository.commit("🎉 Begin elsewhere");

    let message = error(&repository, "1.2.3", &options(Format::Semver));
    assert!(message.contains("no ancestor"), "{message}");
}

#[test]
fn describes_a_commit_at_the_epoch() {
    let repository = GitRepo::new();
    repository.write("README.md", "reproducible\n");
    repository.git(["add", "--all"]);
    let git = git2::Repository::open(repository.path()).unwrap();
    let signature =
        git2::Signature::new("Fixture", "fixture@example.invalid", &git2::Time::new(0, 0)).unwrap();
    let tree = git
        .find_tree(git.index().unwrap().write_tree().unwrap())
        .unwrap();
    git.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "✨ Add a feature",
        &tree,
        &[],
    )
    .unwrap();
    assert_eq!(committer_seconds(&repository), 0);
    let sha = repository.head();
    let dev = u64::from_str_radix(&sha[..7], 16).unwrap();

    let semver = run(&repository, "0.0.0", &options(Format::Semver));
    let pep440 = run(&repository, "0.0.0", &options(Format::Pep440));

    assert_eq!(semver.version, format!("0.1.0-dev.0.g{sha}"));
    assert_eq!(pep440.version, format!("0.1.0.dev{dev}"));
}
