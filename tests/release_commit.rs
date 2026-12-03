mod support;

use git2::Oid;
use presswerk::declaration::{Analyzer, ConventionalAnalyzer, GitmojiAnalyzer};
use presswerk::release_commit::{
    ReleaseCommitError, ReleaseFile, TrustedPredecessor, create_impure_commit,
    create_release_commit, impure_subject, impure_version,
};
use support::GitRepo;

#[test]
fn creates_a_bookmark_commit_from_the_parent_tree_without_using_the_index() {
    let repository = GitRepo::new();
    repository.write(
        "Cargo.toml",
        "[package]\nname = \"example\"\nversion = \"0.0.0\"\n",
    );
    repository.write("README.md", "committed\n");
    let parent = repository.commit("🎉 Begin project");
    let branch = repository.git(["symbolic-ref", "HEAD"]);

    repository.write("README.md", "staged but not released\n");
    repository.write("secret.txt", "must not leak\n");
    repository.git(["add", "README.md", "secret.txt"]);

    let release = create_release_commit(
        repository.path(),
        &branch,
        Oid::from_str(&parent).unwrap(),
        "🔖 Release v0.1.0",
        &[
            ReleaseFile::new(
                "Cargo.toml",
                "[package]\nname = \"example\"\nversion = \"0.1.0\"\n",
            ),
            ReleaseFile::new(
                "docs/CHANGELOG.md",
                "# Changelog\n\n## [0.1.0] - 2026-11-04\n\nFirst release.\n",
            ),
        ],
        None,
    )
    .unwrap();

    assert_eq!(repository.head(), release.to_string());
    assert_eq!(
        repository.git(["show", "--format=", &format!("{release}:README.md")]),
        "committed"
    );
    assert_eq!(
        repository.git(["show", "--format=", &format!("{release}:Cargo.toml")]),
        "[package]\nname = \"example\"\nversion = \"0.1.0\""
    );
    assert_eq!(
        repository.git(["show", "--format=%s", "--no-patch", &release.to_string()]),
        "🔖 Release v0.1.0"
    );
    assert_eq!(
        repository.git(["rev-parse", &format!("{release}^")]),
        parent
    );
    assert!(
        !repository
            .git_output(["cat-file", "-e", &format!("{release}:secret.txt")])
            .status
            .success()
    );
}

#[test]
fn writes_and_parses_the_trusted_predecessor_trailer() {
    let repository = GitRepo::new();
    repository.write("VERSION", "0.0.0\n");
    let parent = repository.commit("🎉 Begin project");
    let branch = repository.git(["symbolic-ref", "HEAD"]);
    let trusted = TrustedPredecessor::from_argument(&format!("v0.0.0={parent}")).unwrap();

    let release = create_release_commit(
        repository.path(),
        &branch,
        parent.parse().unwrap(),
        "🔖 Release v0.1.0",
        &[ReleaseFile::new("VERSION", "0.1.0\n")],
        Some(&trusted),
    )
    .unwrap();
    let message = repository.git(["show", "--format=%B", "--no-patch", &release.to_string()]);

    assert_eq!(
        message,
        format!("🔖 Release v0.1.0\n\nPresswerk-Trusted-Predecessor: v0.0.0 {parent}")
    );
    assert_eq!(
        TrustedPredecessor::from_commit_message(&message).unwrap(),
        Some(trusted)
    );
}

#[test]
fn rejects_malformed_or_duplicate_trusted_predecessor_trailers() {
    let commit = "0123456789012345678901234567890123456789";
    let malformed = format!("Release\n\nPresswerk-Trusted-Predecessor: v0.1.0 {commit} extra");
    assert!(
        TrustedPredecessor::from_commit_message(&malformed)
            .unwrap_err()
            .to_string()
            .contains("exactly")
    );
    let non_final = format!(
        "Release\n\nPresswerk-Trusted-Predecessor: v0.1.0 {commit}\nSigned-off-by: Example <example@example.com>"
    );
    assert!(
        TrustedPredecessor::from_commit_message(&non_final)
            .unwrap_err()
            .to_string()
            .contains("final")
    );
    let duplicate = format!(
        "Release\n\nPresswerk-Trusted-Predecessor: v0.1.0 {commit}\nPresswerk-Trusted-Predecessor: v0.1.0 {commit}"
    );
    assert!(
        TrustedPredecessor::from_commit_message(&duplicate)
            .unwrap_err()
            .to_string()
            .contains("more than one")
    );
}

#[test]
fn keeps_a_branch_that_no_longer_points_to_the_expected_parent() {
    let repository = GitRepo::new();
    repository.write("VERSION", "0.0.0\n");
    let expected = repository.commit("🎉 Begin project");
    let branch = repository.git(["symbolic-ref", "HEAD"]);
    repository.write("README.md", "branch moved\n");
    let actual = repository.commit("📝 Move branch");

    let error = create_release_commit(
        repository.path(),
        &branch,
        Oid::from_str(&expected).unwrap(),
        "🔖 Release v0.1.0",
        &[ReleaseFile::new("VERSION", "0.1.0\n")],
        None,
    )
    .unwrap_err();

    let ReleaseCommitError::BranchMoved {
        expected: found_expected,
        actual: found_actual,
        commit,
        ..
    } = error
    else {
        panic!("expected moved branch error")
    };
    assert_eq!(found_expected.to_string(), expected);
    assert_eq!(found_actual.unwrap().to_string(), actual);
    assert_eq!(repository.head(), actual);
    assert_eq!(
        repository.git(["cat-file", "-t", &commit.to_string()]),
        "commit"
    );
    assert_eq!(
        repository.git(["rev-parse", &format!("{commit}^")]),
        expected
    );
}

#[test]
fn the_impure_subject_follows_the_analyzer() {
    let gitmoji = Analyzer::Gitmoji {
        gitmoji: GitmojiAnalyzer {
            catalog: support::gitmoji_catalog(),
        },
    };
    let conventional = Analyzer::Conventional {
        conventional: ConventionalAnalyzer {
            catalog: support::conventional_catalog(),
        },
    };
    assert_eq!(
        impure_subject(&gitmoji, "1.2.3-pr.1"),
        "🚧 Impure 1.2.3-pr.1"
    );
    assert_eq!(
        impure_subject(&conventional, "1.2.3-pr.1"),
        "chore(impure): 1.2.3-pr.1"
    );
}

#[test]
fn the_impure_version_comes_from_the_trailer_alone() {
    assert_eq!(
        impure_version("🚧 Impure 1.2.3-pr.1\n\nPresswerk-Impure: 1.2.3-pr.1\n").unwrap(),
        Some("1.2.3-pr.1".to_owned())
    );
    // The subject or body does not count, only the trailer.
    assert_eq!(
        impure_version(
            "✨ Mention Presswerk-Impure: 1.2.3-pr.1\n\nPresswerk-Impure: 1.2.3-pr.1\nin the body.\n\nRefs: #193\n"
        )
        .unwrap(),
        None
    );
    assert_eq!(impure_version("🐛 Fix\n").unwrap(), None);
    impure_version("🚧 Impure\n\nPresswerk-Impure: 1.2.3-a.1\nPresswerk-Impure: 1.2.3-b.1\n")
        .unwrap_err();
}

#[test]
fn an_impure_commit_detaches_head_and_moves_no_branch() {
    let repository = GitRepo::new();
    repository.write("VERSION", "0.0.0\n");
    let parent = repository.commit("🎉 Begin project");
    let branch = repository.git(["symbolic-ref", "HEAD"]);

    let commit = create_impure_commit(
        repository.path(),
        Oid::from_str(&parent).unwrap(),
        "🚧 Impure 0.0.1-pr.1",
        "0.0.1-pr.1",
        &[ReleaseFile::new("VERSION", "0.0.1-pr.1\n")],
    )
    .unwrap();

    assert_eq!(repository.head(), commit.to_string());
    assert_eq!(repository.git(["rev-parse", &branch]), parent);
    assert!(
        !repository
            .git_output(["symbolic-ref", "-q", "HEAD"])
            .status
            .success()
    );
    assert_eq!(repository.version_at("HEAD"), "0.0.1-pr.1");

    // HEAD must still be where the commit was built.
    let error = create_impure_commit(
        repository.path(),
        Oid::from_str(&parent).unwrap(),
        "🚧 Impure 0.0.1-pr.2",
        "0.0.1-pr.2",
        &[ReleaseFile::new("VERSION", "0.0.1-pr.2\n")],
    )
    .unwrap_err();
    assert!(
        matches!(error, ReleaseCommitError::HeadMoved { .. }),
        "{error}"
    );
    assert_eq!(repository.head(), commit.to_string());
}
