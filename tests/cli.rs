mod support;

use std::path::Path;
use std::process::{Command, Output};
use support::GitRepo;

const LOCK_FILE: &str = r#"{
  "nodes": {
    "root": {}
  },
  "root": "root",
  "version": 7
}
"#;

fn presswerk(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_presswerk"))
        .args(args)
        .output()
        .expect("failed to run presswerk")
}

fn presswerk_in(repository: &Path, args: &[&str]) -> Output {
    presswerk_in_with(repository, args, &[])
}

fn presswerk_in_with(repository: &Path, args: &[&str], envs: &[(&str, &Path)]) -> Output {
    // Give each CLI test a writable store without touching the host's global Nix state.
    let store = tempfile::tempdir().expect("create temporary Nix store");
    Command::new(env!("CARGO_BIN_EXE_presswerk"))
        .args(args)
        .current_dir(repository)
        .envs(envs.iter().copied())
        .env(
            "NIX_REMOTE",
            format!(
                "local?root={}",
                store.path().canonicalize().unwrap().display()
            ),
        )
        .output()
        .expect("failed to run presswerk")
}

fn ordinary_repository() -> GitRepo {
    let repository = GitRepo::new();
    repository.write(
        "flake.nix",
        r#"{
  outputs = { self }: {
    presswerk.default = {
      schemaVersion = 0;
      version = "0.0.0";
      stable = false;
      versionFiles = [];
      tag.format = "v{version}";
      analyzer = {
        convention = "gitmoji";
        gitmoji.catalog = {};
      };
      changelog.path = "CHANGELOG.md";
      publishers."github-release".default = {
        apiUrl = "https://api.github.com";
        repository = "owner/project";
        token.env = "GITHUB_TOKEN";
      };
    };
  };
}
"#,
    );
    repository.write("flake.lock", LOCK_FILE);
    repository.commit("🎉 Begin project");
    repository
}

const RELEASE_FLAKE: &str = r#"{
  outputs = { self }: {
    presswerk.default = {
      schemaVersion = 0;
      version = (builtins.fromTOML (builtins.readFile (self + "/Cargo.toml"))).package.version;
      stable = false;
      versionFiles = [
        { path = "Cargo.toml"; toml = "package.version"; }
        { path = "Cargo.lock"; cargoLock = "example"; }
      ];
      tag.format = "v{version}";
      analyzer = {
        convention = "gitmoji";
        gitmoji.catalog.sparkles = {
          emoji = "✨";
          description = "Introduce new features.";
          semver = "minor";
        };
      };
      changelog.path = "CHANGELOG.md";
      publishers."github-release".default = {
        apiUrl = "https://api.github.com";
        repository = "owner/project";
        token.env = "GITHUB_TOKEN";
      };
    };
  };
}
"#;

fn write_cargo_version(repository: &GitRepo, version: &str) {
    repository.write(
        "Cargo.toml",
        format!("[package]\nname = \"example\"\nversion = \"{version}\"\n"),
    );
    repository.write(
        "Cargo.lock",
        format!("version = 4\n\n[[package]]\nname = \"example\"\nversion = \"{version}\"\n"),
    );
}

fn release_repository() -> GitRepo {
    release_repository_with(RELEASE_FLAKE)
}

fn release_repository_with(flake: &str) -> GitRepo {
    let repository = GitRepo::new();
    write_cargo_version(&repository, "0.0.0");
    repository.write("flake.nix", flake);
    repository.write("flake.lock", LOCK_FILE);
    repository.write("feature", "implemented\n");
    repository.commit("✨ Add the first feature");
    repository
}

#[test]
fn plan_infers_the_repository_from_the_first_fetch_url_before_transport_rewrites() {
    let flake = RELEASE_FLAKE.replace(r#"repository = "owner/project";"#, "");
    let repository = release_repository_with(&flake);
    repository.git([
        "remote",
        "add",
        "origin",
        "git@github.com:Owner/Project.git",
    ]);
    repository.git([
        "config",
        "--add",
        "remote.origin.url",
        "git@github.com:other/mirror.git",
    ]);
    repository.git([
        "config",
        "remote.origin.pushurl",
        "git@github.com:fork/Project.git",
    ]);
    repository.git([
        "config",
        "url.ssh://git@mirror.example/.insteadOf",
        "git@github.com:",
    ]);
    let plan = presswerk_in(repository.path(), &["plan"]);
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    assert!(
        String::from_utf8_lossy(&plan.stdout).contains("  github-release.default  Owner/Project\n")
    );
}

#[test]
fn an_inferred_github_target_must_match_the_api_host_before_prepare_writes() {
    let flake = RELEASE_FLAKE.replace(r#"repository = "owner/project";"#, "");
    let repository = release_repository_with(&flake);
    repository.git([
        "remote",
        "add",
        "origin",
        "git@gitlab.com:Owner/Project.git",
    ]);
    let head = repository.head();
    let error = failure(&presswerk_in(repository.path(), &["prepare"]));
    assert!(error.contains("cannot infer the GitHub repository from tag.remote: host gitlab.com does not match apiUrl host api.github.com (expected github.com); set publishers.github-release.default.repository explicitly"), "{error}");
    assert_eq!(repository.head(), head);
    assert_eq!(repository.git(["status", "--short"]), "");
}

#[test]
fn resolved_github_claims_cannot_collide_with_an_explicit_repository() {
    let flake = RELEASE_FLAKE.replace(
        r#"repository = "owner/project";"#,
        r#"claims = [{ destination = "https://api.github.com/repos/<tag.remote>"; key = "v{version}"; }];"#,
    ).replace(r#"publishers."github-release".default ="#, r#"publishers."github-release".explicit = {
        apiUrl = "https://API.GITHUB.COM:443";
        repository = "OWNER/PROJECT";
        token.env = "GITHUB_TOKEN";
      };
      publishers."github-release".default ="#);
    let flake = flake.replace(
        "tag.format =",
        r#"tag.remote = "https://github.com/owner/project.git"; tag.format ="#,
    );
    let repository = release_repository_with(&flake);
    // The literal URL identifies the repository even when the transport is rewritten locally.
    repository.git([
        "config",
        "url.file:///unused/.insteadOf",
        "https://github.com/",
    ]);
    let error = failure(&presswerk_in(repository.path(), &["prepare"]));
    assert!(
        error.contains("both claim v0.1.0 in https://api.github.com/repos/owner/project"),
        "{error}"
    );
    assert_eq!(repository.git(["status", "--short"]), "");
    write_cargo_version(&repository, "0.1.0");
    repository.write("CHANGELOG.md", "## [0.1.0] - 2026-12-09\n");
    repository.commit("🔖 Release v0.1.0");
    let error = failure(&presswerk_in(repository.path(), &["publish"]));
    assert!(
        error.contains("both claim v0.1.0 in https://api.github.com/repos/owner/project"),
        "{error}"
    );
    assert_eq!(repository.git(["tag", "--list"]), "");
}

#[test]
fn no_arguments_prints_help() {
    let output = presswerk(&[]);

    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Usage: presswerk"));
}

#[test]
fn help_flag_prints_the_publish_command() {
    let output = presswerk(&["--help"]);
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(output.status.success());
    assert!(stdout.contains("Usage: presswerk"));
    assert!(stdout.contains("publish"));
}

#[test]
fn publish_help_documents_the_optional_revision_and_options() {
    let output = presswerk(&["publish", "--help"]);
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(output.status.success());
    assert!(stdout.contains("Usage: presswerk publish [OPTIONS] [REVISION]"));
    assert!(stdout.contains("--fail-fast"));
    assert!(stdout.contains("--jobs <N>"));
    assert!(stdout.contains("default: 8"));
    assert!(stdout.contains("default: HEAD"));
}

#[test]
fn verbose_is_accepted_before_and_after_a_command() {
    for args in [
        &["-v", "publish", "--help"][..],
        &["publish", "--verbose", "--help"][..],
    ] {
        let output = presswerk(args);
        let stdout = String::from_utf8_lossy(&output.stdout);

        assert!(output.status.success(), "{args:?}");
        assert!(stdout.contains("-v, --verbose"), "{stdout}");
        assert!(
            stdout.contains("Show more detail about what Presswerk does"),
            "{stdout}"
        );
    }
}

#[test]
fn plan_and_prepare_help_document_the_trusted_predecessor_boundary() {
    for command in ["plan", "prepare"] {
        let output = presswerk(&[command, "--help"]);
        let stdout = String::from_utf8_lossy(&output.stdout);

        assert!(output.status.success());
        assert!(stdout.contains("--trust-predecessor <TAG=SHA>"), "{stdout}");
        assert!(stdout.contains("trustedPredecessor"), "{stdout}");
    }
}

#[test]
fn publish_defaults_to_head_and_exits_for_an_ordinary_commit() {
    let repository = ordinary_repository();

    let output = presswerk_in(repository.path(), &["publish"]);

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let head = repository.head();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!(
            "Nothing to publish: {} is not a release commit.\n",
            &head[..7]
        )
    );
}

#[test]
fn help_flag_prints_plan_and_prepare_commands() {
    let output = presswerk(&["--help"]);
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(output.status.success());
    for command in ["plan", "prepare"] {
        assert!(stdout.contains(command), "help did not contain {command}");
    }
}

#[test]
fn plan_reads_head_and_prepare_creates_the_first_release_commit() {
    let repository = release_repository();
    repository.write("Cargo.toml", "uncommitted and invalid\n");

    let plan = presswerk_in(repository.path(), &["plan"]);
    let stdout = String::from_utf8_lossy(&plan.stdout);
    let stderr = String::from_utf8_lossy(&plan.stderr);
    assert!(plan.status.success(), "{stderr}");
    assert!(stderr.contains("working tree is dirty"));
    assert!(stdout.contains("previous release   none (implicit 0.0.0 baseline)"));
    assert!(stdout.contains("next version       0.1.0"));
    assert!(stdout.contains("Cargo.toml  0.0.0 -> 0.1.0"));
    assert!(stdout.contains("✨ Add the first feature"));

    let refused = presswerk_in(repository.path(), &["prepare"]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success());
    assert!(
        stderr.contains("local changes in Cargo.toml would be overwritten"),
        "{stderr}"
    );

    repository.git(["checkout", "--", "Cargo.toml"]);
    repository.write("scratch", "untracked\n");
    let prepared = presswerk_in(repository.path(), &["prepare"]);
    let stderr = String::from_utf8_lossy(&prepared.stderr);
    assert!(prepared.status.success(), "{stderr}");
    assert!(
        stderr.contains("warning: working tree is dirty; preparing HEAD"),
        "{stderr}"
    );
    assert_eq!(repository.git(["status", "--short"]), "?? scratch");
    let stdout = String::from_utf8_lossy(&prepared.stdout);
    assert!(stdout.starts_with("Preparing v0.1.0 on "), "{stdout}");
    assert!(stdout.contains("Cargo.toml"), "{stdout}");
    assert!(stdout.contains("0.0.0 -> 0.1.0"), "{stdout}");
    assert!(stdout.contains("added 0.1.0"), "{stdout}");
    let release = repository.head();
    assert!(
        repository
            .git(["show", &format!("{release}:Cargo.toml")])
            .contains("version = \"0.1.0\"")
    );
    assert!(
        repository
            .git(["show", &format!("{release}:Cargo.lock")])
            .contains("version = \"0.1.0\"")
    );
    let changelog = repository.git(["show", &format!("{release}:CHANGELOG.md")]);
    assert!(
        changelog.contains("### ✨ Introduce new features\n\n- Add the first feature"),
        "{changelog}"
    );
}

#[test]
fn publish_without_a_declared_secret_fails_before_writing_anything() {
    let repository = release_repository();
    let prepared = presswerk_in(repository.path(), &["prepare"]);
    assert!(
        prepared.status.success(),
        "{}",
        String::from_utf8_lossy(&prepared.stderr)
    );
    let remote = tempfile::tempdir().unwrap();
    let remote_path = remote.path().to_string_lossy().into_owned();
    repository.git(["init", "--bare", "--quiet", &remote_path]);
    repository.git(["remote", "add", "origin", &remote_path]);

    let output = presswerk_in_with(
        repository.path(),
        &["publish"],
        &[("GITHUB_TOKEN", Path::new(""))],
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "secret environment variable \"GITHUB_TOKEN\" for publishers.github-release.default.token is not set"
        ),
        "{stderr}"
    );
    assert_eq!(repository.git(["tag", "--list"]), "");
    assert_eq!(repository.git(["ls-remote", "--tags", &remote_path]), "");
}

/// A secret value that must never appear in what the CLI prints.
const SENTINEL: &str = "presswerk-sentinel-4711";

#[test]
fn plan_never_prints_a_secret_value() {
    let repository = release_repository();
    repository.write("other", "implemented\n");
    repository.commit(&format!("✨ Add {SENTINEL}"));

    let output = presswerk_in_with(
        repository.path(),
        &["plan"],
        &[("GITHUB_TOKEN", Path::new(SENTINEL))],
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("✨ Add [redacted]"), "{stdout}");
    assert!(!stdout.contains(SENTINEL) && !stderr.contains(SENTINEL));
}

#[test]
fn publish_errors_never_print_a_secret_value() {
    let repository = release_repository();
    let prepared = presswerk_in(repository.path(), &["prepare"]);
    assert!(
        prepared.status.success(),
        "{}",
        String::from_utf8_lossy(&prepared.stderr)
    );
    // The remote is unreachable, and Git names it in the error.
    repository.git([
        "remote",
        "add",
        "origin",
        &format!("/nonexistent/{SENTINEL}"),
    ]);

    let output = presswerk_in_with(
        repository.path(),
        &["publish"],
        &[("GITHUB_TOKEN", Path::new(SENTINEL))],
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("/nonexistent/[redacted]"), "{stderr}");
    assert!(!stdout.contains(SENTINEL) && !stderr.contains(SENTINEL));
}

#[test]
fn publish_without_a_git_identity_fails_before_writing_anything() {
    let repository = release_repository();
    let prepared = presswerk_in(repository.path(), &["prepare"]);
    assert!(
        prepared.status.success(),
        "{}",
        String::from_utf8_lossy(&prepared.stderr)
    );
    let remote = tempfile::tempdir().unwrap();
    let remote_path = remote.path().to_string_lossy().into_owned();
    repository.git(["init", "--bare", "--quiet", &remote_path]);
    repository.git(["remote", "add", "origin", &remote_path]);
    repository.git(["config", "--unset", "user.name"]);
    repository.git(["config", "--unset", "user.email"]);
    // Keep the host's global and system Git configuration, and with it any identity, out of reach.
    let home = tempfile::tempdir().unwrap();
    let nowhere = home.path().join("missing");

    let output = presswerk_in_with(
        repository.path(),
        &["publish"],
        &[
            ("HOME", home.path()),
            ("XDG_CONFIG_HOME", home.path()),
            ("GIT_CONFIG_GLOBAL", &nowhere),
            ("GIT_CONFIG_NOSYSTEM", Path::new("1")),
            // Every declared secret is checked first; this test is about the identity.
            ("GITHUB_TOKEN", Path::new("presswerk-test-token")),
        ],
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("could not read Git tagger configuration"),
        "{stderr}"
    );
    assert!(
        stderr.contains("set them with `git config` in the job that runs `publish`"),
        "{stderr}"
    );
    assert_eq!(repository.git(["tag", "--list"]), "");
    let remote_tags = Command::new("git")
        .args(["--git-dir", &remote_path, "tag", "--list"])
        .output()
        .unwrap();
    assert!(remote_tags.status.success());
    assert!(remote_tags.stdout.is_empty());
}

/// A repository whose release v0.38.2 was made by another tool, followed by the Presswerk declaration.
fn adopted_repository(lightweight_tag: bool) -> (GitRepo, String, tempfile::TempDir) {
    let repository = GitRepo::new();
    write_cargo_version(&repository, "0.38.2");
    repository.write(
        "CHANGELOG.md",
        "# Changelog\n\n## v0.38.2 (2026-11-10)\n\n- Old\n",
    );
    let predecessor = repository.commit("chore(release): 0.38.2");
    if lightweight_tag {
        repository.tag("v0.38.2");
    } else {
        repository.annotated_tag("v0.38.2");
    }
    repository.write("flake.nix", RELEASE_FLAKE);
    repository.write("flake.lock", LOCK_FILE);
    repository.write("feature", "implemented\n");
    repository.commit("✨ Release with Presswerk");
    let remote = tempfile::tempdir().unwrap();
    repository.git(["init", "--quiet", "--bare", remote.path().to_str().unwrap()]);
    repository.git(["remote", "add", "origin", remote.path().to_str().unwrap()]);
    repository.git([
        "push",
        "--quiet",
        "origin",
        "HEAD:refs/heads/main",
        "v0.38.2",
    ]);
    (repository, predecessor, remote)
}

#[test]
fn prepare_adopts_a_release_of_another_tool_once_it_is_trusted() {
    let (repository, predecessor, _remote) = adopted_repository(false);
    let command = format!("presswerk prepare --trust-predecessor v0.38.2={predecessor}");

    let refused = presswerk_in(repository.path(), &["prepare"]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success());
    assert!(
        stderr.contains(&format!(
            "previous release v0.38.2 at {predecessor} has no Presswerk declaration"
        )),
        "{stderr}"
    );
    assert!(stderr.contains(&command), "{stderr}");

    let trust = format!("v0.38.2={predecessor}");
    let prepared = presswerk_in(
        repository.path(),
        &["prepare", "--trust-predecessor", &trust],
    );
    let stderr = String::from_utf8_lossy(&prepared.stderr);
    assert!(prepared.status.success(), "{stderr}");
    let message = repository.git(["log", "-1", "--format=%B"]);
    assert!(
        message.ends_with(&format!(
            "Presswerk-Trusted-Predecessor: v0.38.2 {predecessor}"
        )),
        "{message}"
    );
    let release = repository.head();
    assert!(
        repository
            .git(["show", &format!("{release}:Cargo.toml")])
            .contains("version = \"0.39.0\"")
    );
}

/// Declares `trustedPredecessor` in the adopted repository's release module, in a new commit.
fn declare_trusted_predecessor(repository: &GitRepo, tag: &str, commit: &str) {
    let flake = RELEASE_FLAKE.replace(
        r#"changelog.path = "CHANGELOG.md";"#,
        &format!(
            "changelog.path = \"CHANGELOG.md\";\n      trustedPredecessor = {{ tag = \"{tag}\"; commit = \"{commit}\"; }};"
        ),
    );
    assert_ne!(flake, RELEASE_FLAKE);
    repository.write("flake.nix", flake);
    repository.commit("🔧 Trust the previous release");
}

#[test]
fn plan_and_prepare_adopt_a_release_trusted_in_the_release_module() {
    let (repository, predecessor, _remote) = adopted_repository(false);
    declare_trusted_predecessor(&repository, "v0.38.2", &predecessor);

    let plan = presswerk_in(repository.path(), &["plan"]);
    let stdout = String::from_utf8_lossy(&plan.stdout);
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    assert!(stdout.contains("next version       0.39.0\n"), "{stdout}");
    assert!(
        stdout.ends_with("\nNothing written. Run `presswerk prepare` to commit 0.39.0.\n"),
        "{stdout}"
    );

    let prepared = presswerk_in(repository.path(), &["prepare"]);
    let stderr = String::from_utf8_lossy(&prepared.stderr);
    assert!(prepared.status.success(), "{stderr}");
    assert!(!stderr.contains("trustedPredecessor"), "{stderr}");
    let release = repository.head();
    assert!(
        repository
            .git(["log", "-1", "--format=%B"])
            .ends_with(&format!(
                "Presswerk-Trusted-Predecessor: v0.38.2 {predecessor}"
            ))
    );

    // Above the release it was meant for, the entry is stale: harmless, with a warning.
    let plan = presswerk_in(repository.path(), &["plan"]);
    let stdout = String::from_utf8_lossy(&plan.stdout);
    let stderr = String::from_utf8_lossy(&plan.stderr);
    assert!(plan.status.success(), "{stderr}");
    assert!(
        stdout.contains(&format!(
            "previous release   v0.39.0 ({release}, pending: not published yet)\n"
        )),
        "{stdout}"
    );
    assert!(
        stderr.contains(&format!(
            "warning: trustedPredecessor v0.38.2={predecessor} names an older release than the previous release v0.39.0; it has no effect and can be removed\n"
        )),
        "{stderr}"
    );
    let prepared = presswerk_in(repository.path(), &["prepare"]);
    let stderr = String::from_utf8_lossy(&prepared.stderr);
    assert!(prepared.status.success(), "{stderr}");
    assert!(
        stderr.contains("it has no effect and can be removed"),
        "{stderr}"
    );
    assert_eq!(repository.head(), release);
}

#[test]
fn plan_and_prepare_accept_the_same_trust_from_flag_and_module() {
    let (repository, predecessor, _remote) = adopted_repository(false);
    declare_trusted_predecessor(&repository, "v0.38.2", &predecessor);
    let trust = format!("v0.38.2={predecessor}");

    for command in ["plan", "prepare"] {
        let output = presswerk_in(repository.path(), &[command, "--trust-predecessor", &trust]);
        assert!(
            output.status.success(),
            "{command}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert!(
        repository
            .git(["log", "-1", "--format=%B"])
            .ends_with(&format!(
                "Presswerk-Trusted-Predecessor: v0.38.2 {predecessor}"
            ))
    );
}

#[test]
fn plan_and_prepare_refuse_different_trust_from_flag_and_module() {
    let (repository, predecessor, _remote) = adopted_repository(false);
    declare_trusted_predecessor(&repository, "v0.38.2", &predecessor);
    let head = repository.head();
    let trust = format!("v0.38.2={head}");

    for command in ["plan", "prepare"] {
        let output = presswerk_in(repository.path(), &[command, "--trust-predecessor", &trust]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{command}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "--trust-predecessor v0.38.2={head} differs from trustedPredecessor v0.38.2={predecessor} in the release declaration"
            )),
            "{command}: {stderr}"
        );
    }
    assert_eq!(repository.head(), head);
}

#[test]
fn plan_and_prepare_refuse_a_trusted_predecessor_whose_tag_moved() {
    let (repository, predecessor, _remote) = adopted_repository(false);
    let declared = repository.git(["rev-parse", "HEAD"]);
    declare_trusted_predecessor(&repository, "v0.38.2", &declared);
    let head = repository.head();

    for command in ["plan", "prepare"] {
        let output = presswerk_in(repository.path(), &[command]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{command}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "trusted predecessor v0.38.2={declared} does not match expected predecessor v0.38.2={predecessor}"
            )),
            "{command}: {stderr}"
        );
    }
    assert_eq!(repository.head(), head);
}

#[test]
fn plan_and_prepare_refuse_a_trusted_predecessor_outside_the_history() {
    let (repository, _predecessor, _remote) = adopted_repository(false);
    let unrelated = "d1d91d0afbc0840d2f9b4c60321acbc8e1b7ce6b";
    declare_trusted_predecessor(&repository, "v0.38.1", unrelated);
    let head = repository.head();

    for command in ["plan", "prepare"] {
        let output = presswerk_in(repository.path(), &[command]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{command}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "trustedPredecessor v0.38.1={unrelated} in the release declaration names neither the previous release v0.38.2 nor an older one"
            )),
            "{command}: {stderr}"
        );
    }
    assert_eq!(repository.head(), head);
}

#[test]
fn plan_and_prepare_refuse_a_trusted_predecessor_at_or_after_the_previous_release() {
    let (repository, predecessor, _remote) = adopted_repository(false);
    let after = repository.head();
    for (tag, commit) in [
        ("v0.38.1", predecessor.as_str()),
        ("v0.39.0", after.as_str()),
    ] {
        declare_trusted_predecessor(&repository, tag, commit);
        for command in ["plan", "prepare"] {
            let output = presswerk_in(repository.path(), &[command]);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{command}: {stderr}");
            assert!(
                stderr.contains(&format!(
                    "trustedPredecessor {tag}={commit} in the release declaration names neither the previous release v0.38.2 nor an older one"
                )),
                "{command}: {stderr}"
            );
        }
    }
}

#[test]
fn trust_instructions_quote_a_tag_for_nix_and_the_shell() {
    let repository = GitRepo::new();
    let flake = RELEASE_FLAKE.replace(
        r#"tag.format = "v{version}";"#,
        r#"tag.format = "v{version}-\"$HOME'";"#,
    );
    assert_ne!(flake, RELEASE_FLAKE);
    let tag = "v0.38.2-\"$HOME'";
    write_cargo_version(&repository, "0.38.2");
    repository.write("CHANGELOG.md", "# Changelog\n");
    let predecessor = repository.commit("chore(release): 0.38.2");
    repository.annotated_tag(tag);
    repository.write("flake.nix", &flake);
    repository.write("flake.lock", LOCK_FILE);
    repository.write("feature", "implemented\n");
    repository.commit("✨ Release with Presswerk");
    let remote = tempfile::tempdir().unwrap();
    repository.git(["init", "--quiet", "--bare", remote.path().to_str().unwrap()]);
    repository.git(["remote", "add", "origin", remote.path().to_str().unwrap()]);
    repository.git(["push", "--quiet", "origin", "HEAD:refs/heads/main", tag]);

    let option = format!(
        r#"trustedPredecessor = {{ tag = "v0.38.2-\"$HOME'"; commit = "{predecessor}"; }};"#
    );
    let flag = format!(r#"--trust-predecessor 'v0.38.2-"$HOME'\''={predecessor}'"#);
    let refused = presswerk_in(repository.path(), &["plan"]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success());
    assert!(stderr.contains(&format!("    {option}\n")), "{stderr}");
    assert!(
        stderr.contains(&format!("presswerk prepare {flag}")),
        "{stderr}"
    );

    // The flag, unquoted by the shell, crosses it, and the hint quotes it again.
    let plan = presswerk_in(
        repository.path(),
        &[
            "plan",
            "--trust-predecessor",
            &format!("{tag}={predecessor}"),
        ],
    );
    let stdout = String::from_utf8_lossy(&plan.stdout);
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    assert!(
        stdout.contains(&format!("Run `presswerk prepare {flag}` to commit")),
        "{stdout}"
    );

    // The printed option is valid Nix that names the same release.
    repository.write(
        "flake.nix",
        flake.replace(
            r#"changelog.path = "CHANGELOG.md";"#,
            &format!("changelog.path = \"CHANGELOG.md\";\n      {option}"),
        ),
    );
    repository.commit("🔧 Trust the previous release");
    let plan = presswerk_in(repository.path(), &["plan"]);
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
}

#[test]
fn plan_crosses_an_untrusted_predecessor_with_the_flag() {
    let (repository, predecessor, _remote) = adopted_repository(false);

    let refused = presswerk_in(repository.path(), &["plan"]);
    assert!(!refused.status.success());

    let trust = format!("v0.38.2={predecessor}");
    let plan = presswerk_in(repository.path(), &["plan", "--trust-predecessor", &trust]);
    let stdout = String::from_utf8_lossy(&plan.stdout);
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    assert!(stdout.contains("next version       0.39.0\n"), "{stdout}");
    assert!(
        stdout.ends_with(&format!(
            "\nNothing written. Run `presswerk prepare --trust-predecessor {trust}` to commit 0.39.0.\n"
        )),
        "{stdout}"
    );
}

#[test]
fn a_predecessor_with_the_old_secret_shape_needs_trust() {
    predecessor_this_cli_cannot_read_needs_trust(
        &RELEASE_FLAKE.replace("token.env = ", "token.secret = "),
        "unknown variant `secret`, expected `value` or `env`",
    );
}

#[test]
fn a_predecessor_with_the_nested_secret_shape_needs_trust() {
    predecessor_this_cli_cannot_read_needs_trust(
        &RELEASE_FLAKE.replace("token.env = ", "token.secret.env = "),
        "unknown variant `secret`, expected `value` or `env`",
    );
}

#[test]
fn a_predecessor_with_an_unknown_publisher_type_needs_trust() {
    predecessor_this_cli_cannot_read_needs_trust(
        &RELEASE_FLAKE.replace(
            "publishers.\"github-release\".default = {",
            "publishers.nuget.default = { };\n      publishers.\"github-release\".default = {",
        ),
        "unknown publisher type \"nuget\"",
    );
}

/// A previous release whose declaration this CLI cannot read stops `prepare` with the reason and
/// the trust command, and the command crosses it.
fn predecessor_this_cli_cannot_read_needs_trust(predecessor_flake: &str, reason: &str) {
    let repository = GitRepo::new();
    write_cargo_version(&repository, "0.1.0");
    repository.write("flake.nix", predecessor_flake);
    repository.write("flake.lock", LOCK_FILE);
    repository.write(
        "CHANGELOG.md",
        "# Changelog\n\n## [0.1.0] - 2026-11-10\n\n- Old\n",
    );
    let predecessor = repository.commit("🔖 Release v0.1.0");
    repository.annotated_tag("v0.1.0");
    repository.write("flake.nix", RELEASE_FLAKE);
    repository.write("feature", "implemented\n");
    repository.commit("✨ Add a feature");
    let remote = tempfile::tempdir().unwrap();
    repository.git(["init", "--quiet", "--bare", remote.path().to_str().unwrap()]);
    repository.git(["remote", "add", "origin", remote.path().to_str().unwrap()]);
    repository.git([
        "push",
        "--quiet",
        "origin",
        "HEAD:refs/heads/main",
        "v0.1.0",
    ]);

    let refused = presswerk_in(repository.path(), &["prepare"]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success());
    assert!(
        stderr.contains("uses a declaration with schemaVersion 0 that this CLI cannot read"),
        "{stderr}"
    );
    assert!(stderr.contains(reason), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "presswerk prepare --trust-predecessor v0.1.0={predecessor}"
        )),
        "{stderr}"
    );

    let trust = format!("v0.1.0={predecessor}");
    let prepared = presswerk_in(
        repository.path(),
        &["prepare", "--trust-predecessor", &trust],
    );
    assert!(
        prepared.status.success(),
        "{}",
        String::from_utf8_lossy(&prepared.stderr)
    );
}

#[test]
fn prepare_adopts_a_lightweight_tag_of_another_tool() {
    let (repository, predecessor, _remote) = adopted_repository(true);

    let trust = format!("v0.38.2={predecessor}");
    let prepared = presswerk_in(
        repository.path(),
        &["prepare", "--trust-predecessor", &trust],
    );
    let stderr = String::from_utf8_lossy(&prepared.stderr);
    assert!(prepared.status.success(), "{stderr}");
    assert!(
        repository
            .git(["log", "-1", "--format=%B"])
            .ends_with(&format!(
                "Presswerk-Trusted-Predecessor: v0.38.2 {predecessor}"
            ))
    );
}

#[test]
fn version_flag_prints_cargo_version() {
    let output = presswerk(&["--version"]);

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("presswerk {}\n", env!("CARGO_PKG_VERSION"))
    );
}

/// A repository whose first release commit v0.1.0 is prepared and pushed but not published, with
/// the remote that lacks its tag.
fn pending_repository() -> (GitRepo, String, tempfile::TempDir) {
    pending_repository_with(RELEASE_FLAKE)
}

fn pending_repository_with(flake: &str) -> (GitRepo, String, tempfile::TempDir) {
    let repository = release_repository_with(flake);
    let remote = tempfile::tempdir().unwrap();
    repository.git(["init", "--quiet", "--bare", remote.path().to_str().unwrap()]);
    repository.git(["remote", "add", "origin", remote.path().to_str().unwrap()]);
    let prepared = presswerk_in(repository.path(), &["prepare"]);
    assert!(
        prepared.status.success(),
        "{}",
        String::from_utf8_lossy(&prepared.stderr)
    );
    let pending = repository.head();
    repository.git(["push", "--quiet", "origin", "HEAD:refs/heads/main"]);
    (repository, pending, remote)
}

#[test]
fn prepare_has_nothing_to_do_at_a_pending_release() {
    // A template that needs a commit renders for the release, but not for the empty range above it.
    let flake = RELEASE_FLAKE.replace(
        r#"changelog.path = "CHANGELOG.md";"#,
        r#"changelog = {
        path = "CHANGELOG.md";
        template = "{{ groups[0].commits[0].message }}\n";
      };"#,
    );
    assert_ne!(flake, RELEASE_FLAKE);
    let (repository, pending, _remote) = pending_repository_with(&flake);

    let plan = presswerk_in(repository.path(), &["plan"]);
    let stdout = String::from_utf8_lossy(&plan.stdout);
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    assert!(
        stdout.contains(&format!(
            "previous release   v0.1.0 ({pending}, pending: not published yet)\n"
        )),
        "{stdout}"
    );
    assert!(stdout.contains("analyzed commits   0\n"), "{stdout}");
    assert!(
        stdout.contains("next version       none (no release-worthy commits)\n"),
        "{stdout}"
    );

    let prepared = presswerk_in(repository.path(), &["prepare"]);
    assert!(
        prepared.status.success(),
        "{}",
        String::from_utf8_lossy(&prepared.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&prepared.stdout),
        format!(
            "Nothing to prepare: pending release v0.1.0 at {} is not published yet.\n",
            &pending[..7]
        )
    );
    assert_eq!(repository.head(), pending);
    assert_eq!(repository.git(["status", "--short"]), "");
}

#[test]
fn plan_builds_on_a_pending_release_that_prepare_refuses_to_build_on() {
    let (repository, pending, _remote) = pending_repository();
    // A pull request branched off before the release commit, merged the way pull request CI does.
    repository.git(["checkout", "--quiet", "-b", "feature", "HEAD~1"]);
    repository.write("second", "implemented\n");
    repository.commit("✨ Add the second feature");
    repository.write("third", "implemented\n");
    repository.commit("✨ Add the third feature");
    repository.git(["checkout", "--quiet", "-"]);
    repository.git([
        "merge",
        "--quiet",
        "--no-ff",
        "--message",
        "🔀 Merge the feature",
        "feature",
    ]);
    let merge = repository.head();

    let plan = presswerk_in(repository.path(), &["plan"]);
    let stdout = String::from_utf8_lossy(&plan.stdout);
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    assert!(
        stdout.contains(&format!(
            "previous release   v0.1.0 ({pending}, pending: not published yet)\n"
        )),
        "{stdout}"
    );
    assert!(stdout.contains("analyzed commits   2\n"), "{stdout}");
    assert!(stdout.contains("✨ Add the second feature"), "{stdout}");
    assert!(stdout.contains("✨ Add the third feature"), "{stdout}");
    assert!(!stdout.contains("✨ Add the first feature"), "{stdout}");
    assert!(stdout.contains("next version       0.2.0\n"), "{stdout}");
    assert!(stdout.ends_with("\nNothing written.\n"), "{stdout}");

    let refused = presswerk_in(repository.path(), &["prepare"]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{stderr}");
    assert_eq!(
        stderr,
        format!(
            "error: pending release v0.1.0 at {} is not published yet; publish it before preparing the next one\n",
            &pending[..7]
        )
    );
    assert_eq!(repository.head(), merge);

    let trust = format!("v0.1.0={pending}");
    let trusted = presswerk_in(
        repository.path(),
        &["prepare", "--trust-predecessor", &trust],
    );
    let stderr = String::from_utf8_lossy(&trusted.stderr);
    assert!(!trusted.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "trusted predecessor is unnecessary: pending release v0.1.0 at {} is not published yet",
            &pending[..7]
        )),
        "{stderr}"
    );
    assert_eq!(repository.head(), merge);
}

fn tag_only_flake() -> String {
    let flake = RELEASE_FLAKE.replace(
        r#"publishers."github-release".default = {
        apiUrl = "https://api.github.com";
        repository = "owner/project";
        token.env = "GITHUB_TOKEN";
      };"#,
        r#"publishers."github-release" = { };"#,
    );
    assert_ne!(flake, RELEASE_FLAKE);
    flake
}

#[test]
fn publish_checks_the_version_files_in_the_new_release_commit() {
    let (repository, prepared, _remote) = pending_repository_with(&tag_only_flake());
    repository.git(["checkout", "HEAD^", "--", "Cargo.lock"]);
    repository.git(["commit", "--amend", "--no-edit"]);
    // Only the working tree has the correct lock file.
    repository.git(["restore", "--source", &prepared, "Cargo.lock"]);

    let stderr = failure(&presswerk_in(repository.path(), &["publish"]));
    assert!(
        stderr.contains(
            "version files disagree: Cargo.toml contains 0.1.0, but Cargo.lock contains 0.0.0"
        ),
        "{stderr}"
    );
    assert_eq!(repository.git(["tag", "--list"]), "");
    assert_eq!(repository.git(["ls-remote", "--tags", "origin"]), "");
}

#[test]
fn a_release_tagged_on_only_one_side_is_not_pending() {
    // Without publishers, a published predecessor is complete once its tag is on the remote.
    let (repository, pending, _remote) = pending_repository_with(&tag_only_flake());
    repository.write("second", "implemented\n");
    repository.commit("✨ Add the second feature");

    // Tagged locally, but the push of the tag failed.
    repository.git([
        "tag",
        "--annotate",
        "--message",
        "v0.1.0",
        "v0.1.0",
        &pending,
    ]);
    let plan = presswerk_in(repository.path(), &["plan"]);
    let stderr = String::from_utf8_lossy(&plan.stderr);
    assert!(!plan.status.success(), "{stderr}");
    assert!(
        stderr.contains("previous release tag \"v0.1.0\" is missing from the remote"),
        "{stderr}"
    );

    // Published, but the tag was not fetched: the remote tag stands in for it.
    repository.git(["push", "--quiet", "origin", "v0.1.0"]);
    repository.git(["tag", "--delete", "v0.1.0"]);
    let plan = presswerk_in(repository.path(), &["plan"]);
    let stdout = String::from_utf8_lossy(&plan.stdout);
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    assert!(
        stdout.contains(&format!("previous release   v0.1.0 ({pending})\n")),
        "{stdout}"
    );
    assert!(stdout.contains("analyzed commits   1\n"), "{stdout}");
    assert!(stdout.contains("✨ Add the second feature"), "{stdout}");
    assert!(stdout.contains("next version       0.2.0\n"), "{stdout}");

    let prepared = presswerk_in(repository.path(), &["prepare"]);
    let stdout = String::from_utf8_lossy(&prepared.stdout);
    assert!(
        prepared.status.success(),
        "{}",
        String::from_utf8_lossy(&prepared.stderr)
    );
    assert!(stdout.starts_with("Preparing v0.2.0 on "), "{stdout}");
    assert_eq!(repository.git(["tag", "--list"]), "");
}

#[test]
fn plan_and_prepare_report_a_missing_changelog_section_in_the_pending_commit() {
    let (repository, prepared, _remote) = pending_repository_with(&tag_only_flake());
    repository.write("CHANGELOG.md", "# Changelog\n\n## [Unreleased]\n");
    repository.git(["commit", "--amend", "--all", "--no-edit"]);
    let pending = repository.head();
    let expected = format!(
        "error: invalid release commit v0.1.0 at {}: CHANGELOG.md has no changelog section for version 0.1.0; revert the release commit\n",
        &pending[..7]
    );
    assert_eq!(
        failure(&presswerk_in(repository.path(), &["plan"])),
        expected
    );
    // Adding the section in a later commit cannot repair the invalid release commit.
    repository.git(["checkout", &prepared, "--", "CHANGELOG.md"]);
    let head = repository.commit("📝 Add the missing changelog section");
    assert_eq!(
        failure(&presswerk_in(repository.path(), &["prepare"])),
        expected
    );
    assert_eq!(repository.head(), head);
}

#[test]
fn plan_prepare_and_publish_use_the_declared_tag_remote() {
    let flake =
        tag_only_flake().replace("tag.format =", r#"tag.remote = "canonical"; tag.format ="#);
    let (repository, pending, _remote) = pending_repository_with(&flake);
    repository.git(["remote", "rename", "origin", "canonical"]);

    for command in ["plan", "prepare", "publish"] {
        let output = presswerk_in(repository.path(), &[command]);
        assert!(
            output.status.success(),
            "{command}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert!(
        repository
            .git(["ls-remote", "--tags", "canonical"])
            .contains(&format!("{pending}\trefs/tags/v0.1.0^{{}}"))
    );
}

#[test]
fn plans_prepares_and_publishes_a_maintenance_release_on_a_release_line() {
    let flake = tag_only_flake().replace(
        "gitmoji.catalog.sparkles = {",
        r#"gitmoji.catalog.bug = {
          emoji = "🐛";
          description = "Fix a bug.";
          semver = "patch";
        };
        gitmoji.catalog.sparkles = {"#,
    );
    let (repository, first, _remote) = pending_repository_with(&flake);
    success(&presswerk_in(repository.path(), &["publish"]));
    repository.write("export", "implemented\n");
    repository.commit("✨ Add export");
    success(&presswerk_in(repository.path(), &["prepare"]));
    success(&presswerk_in(repository.path(), &["publish"]));
    let tags = repository.git(["ls-remote", "--tags", "origin"]);
    assert!(tags.contains("refs/tags/v0.2.0^{}"), "{tags}");

    repository.git(["switch", "--quiet", "--create", "release/v0.1.x", "v0.1.0"]);
    repository.write("path", "checked\n");
    repository.commit("🐛 Refuse path traversal");
    let plan = success(&presswerk_in(repository.path(), &["plan"]));
    assert!(
        plan.contains(&format!("previous release   v0.1.0 ({first})\n")),
        "{plan}"
    );
    assert!(plan.contains("next version       0.1.1\n"), "{plan}");
    success(&presswerk_in(repository.path(), &["prepare"]));
    let maintenance = repository.head();
    success(&presswerk_in(repository.path(), &["publish"]));
    assert!(
        repository
            .git(["ls-remote", "--tags", "origin"])
            .contains(&format!("{maintenance}\trefs/tags/v0.1.1^{{}}"))
    );

    // A feature would make 0.2.0, which main has released.
    repository.write("import", "implemented\n");
    let head = repository.commit("✨ Add import");
    for command in ["plan", "prepare"] {
        let stderr = failure(&presswerk_in(repository.path(), &[command]));
        assert!(
            stderr.contains(&format!(
                "next version 0.2.0 reaches release tag v0.2.0 of another line, which is not reachable from {}",
                &head[..7]
            )),
            "{command}: {stderr}"
        );
    }
    assert_eq!(repository.head(), head);
}

#[test]
fn prepare_refuses_a_pending_base_before_computing_the_next_release() {
    let (repository, pending, _remote) = pending_repository();
    let changelog = std::fs::read_to_string(repository.path().join("CHANGELOG.md")).unwrap();
    // The next release could not be prepared anyway; the pending release is the reason to report.
    repository.write(
        "CHANGELOG.md",
        changelog.replacen("## [0.1.0]", "## [0.2.0] - 2026-11-19\n\n## [0.1.0]", 1),
    );
    repository.write("second", "implemented\n");
    let head = repository.commit("✨ Add the second feature");

    let refused = presswerk_in(repository.path(), &["prepare"]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{stderr}");
    assert_eq!(
        stderr,
        format!(
            "error: pending release v0.1.0 at {} is not published yet; publish it before preparing the next one\n",
            &pending[..7]
        )
    );
    assert_eq!(repository.head(), head);

    // `plan` keeps validating the next release.
    let plan = presswerk_in(repository.path(), &["plan"]);
    let stderr = String::from_utf8_lossy(&plan.stderr);
    assert!(!plan.status.success(), "{stderr}");
    assert!(
        stderr.contains("changelog already contains version 0.2.0"),
        "{stderr}"
    );
}

/// A flake with a release declaration as `presswerk.default` and an impure-only profile
/// `presswerk.<profile>` that moves the alias `latest` of an OCI image and nothing else.
fn impure_repository(default_impure: bool) -> GitRepo {
    let repository = GitRepo::new();
    repository.write(
        "flake.nix",
        format!(
            r#"{{
  outputs = {{ self }}:
    let
      base = {{
        schemaVersion = 0;
        version = "0.0.0";
        stable = false;
        versionFiles = [];
        tag.format = "v{{version}}";
        analyzer = {{
          convention = "gitmoji";
          gitmoji.catalog = {{}};
        }};
        changelog.path = "CHANGELOG.md";
      }};
    in
    {{
      presswerk.default = base // {{
        publishers."github-release".default = {{
          apiUrl = "https://api.github.com";
          repository = "owner/project";
          token.env = "GITHUB_TOKEN";
        }};
      }} // (if {default_impure} then {{ impure = true; }} else {{ }});
      presswerk.scan = base // {{
        impure = true;
        tag = {{ format = "v{{version}}"; remote = "https://github.com/owner/project.git"; }};
        publishers.github-comment.scan = {{
          apiUrl = "https://api.github.com";
          token.env = "PRESSWERK_MISSING_TEST_TOKEN";
          number = "{{var.pr}}";
          marker = "scan";
          body = "{{{{ files.findings }}}}";
          mode = "edit";
          files.findings = {{}};
        }};
      }};
      presswerk.main = base // {{
        impure = true;
        tag.format = "snap-{{version}}";
        publishers."oci-image".image = {{
          repository = "ghcr.io/owner/project";
          platforms."linux/amd64" = "/nix/store/00000000000000000000000000000000-image.tar.gz";
          tags = [];
          aliases = [ "latest" "{{var.channel}}" ];
          username.env = "REGISTRY_USERNAME";
          password.env = "REGISTRY_TOKEN";
        }};
      }};
      # A profile name is any string; the CLI never restricts it.
      presswerk."qa.preview" = base // {{
        impure = true;
        tag.format = "qa-{{version}}";
        publishers."oci-image".image = {{
          repository = "ghcr.io/owner/project";
          platforms."linux/amd64" = "/nix/store/00000000000000000000000000000000-image.tar.gz";
          tags = [];
          aliases = [ "qa" ];
          username.env = "REGISTRY_USERNAME";
          password.env = "REGISTRY_TOKEN";
        }};
      }};
    }};
}}
"#
        ),
    );
    repository.write("flake.lock", LOCK_FILE);
    repository.commit("🎉 Begin project");
    repository
}

fn failure(output: &Output) -> String {
    assert!(
        !output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn an_impure_declaration_never_produces_a_release() {
    let repository = impure_repository(true);
    for command in [&["plan"][..], &["prepare"], &["publish"]] {
        let stderr = failure(&presswerk_in(repository.path(), command));
        assert!(
            stderr.contains("the declaration sets impure = true, so it can never produce a release; only `presswerk prepare --impure` and `presswerk publish --impure` may use it"),
            "{command:?}: {stderr}"
        );
    }
}

#[test]
fn impure_options_need_impure() {
    for option in [
        &["-p", "main"][..],
        &["--var", "channel=edge"],
        &["--version", "1.0.0-pr.1"],
        &["--artifact", "npm.lib=lib.tgz"],
    ] {
        let mut arguments = vec!["publish"];
        arguments.extend(option);
        let stderr = failure(&presswerk(&arguments));
        assert!(stderr.contains("--impure"), "{option:?}: {stderr}");
    }
}

#[test]
fn publish_impure_checks_everything_before_writing_anything() {
    let repository = impure_repository(false);
    let publish = |arguments: &[&str]| {
        let mut all = vec!["publish", "--impure"];
        all.extend(arguments);
        failure(&presswerk_in(repository.path(), &all))
    };

    // The GitHub Release of the default profile needs a tag.
    let stderr = publish(&["--version", "0.1.0-pr.1"]);
    assert!(
        stderr.contains("publishers.github-release.default: a GitHub Release needs a Git tag"),
        "{stderr}"
    );
    // The version of an impure publication is always a pre-release, and given when no artifact
    // carries one.
    let stderr = publish(&["--version", "0.1.0"]);
    assert!(stderr.contains("must be a pre-release"), "{stderr}");
    let stderr = publish(&["-p", "main", "--var", "channel=edge"]);
    assert!(stderr.contains("--version is required"), "{stderr}");
    // Every placeholder needs a value, and every value a placeholder.
    let stderr = publish(&["-p", "main", "--version", "0.1.0-main.1"]);
    assert!(
        stderr
            .contains("uses the placeholder {var.channel}, but no --var channel=<value> is given"),
        "{stderr}"
    );
    let stderr = publish(&[
        "-p",
        "main",
        "--version",
        "0.1.0-main.1",
        "--var",
        "channel=edge",
        "--var",
        "pr=1",
    ]);
    assert!(
        stderr.contains("--var pr has no {var.pr} placeholder"),
        "{stderr}"
    );
    let stderr = publish(&["-p", "missing", "--version", "0.1.0-main.1"]);
    assert!(
        stderr.contains("has no Presswerk profile \"missing\" (flake output `presswerk.missing`)"),
        "{stderr}"
    );
    // Any profile name selects its flake output, and a missing one is named as it was given.
    let stderr = publish(&["-p", "qa.preview"]);
    assert!(stderr.contains("--version is required"), "{stderr}");
    let stderr = publish(&["-p", "", "--version", "0.1.0-main.1"]);
    assert!(
        stderr.contains("has no Presswerk profile \"\" (flake output `presswerk.\"\"`)"),
        "{stderr}"
    );
    let stderr = publish(&["-p", "${throw \"injected\"}", "--version", "0.1.0-main.1"]);
    assert!(
        stderr.contains("has no Presswerk profile \"${throw \\\"injected\\\"}\""),
        "{stderr}"
    );
    let stderr = publish(&[
        "-p",
        "main",
        "--version",
        "0.1.0-main.1",
        "--var",
        "channel=edge",
        "--artifact",
        "npm.lib=flake.nix",
    ]);
    assert!(
        stderr.contains("--artifact npm.lib: profile \"main\" declares no publisher npm.lib"),
        "{stderr}"
    );
    // A named override fills just its declared slot and contributes no embedded version.
    let scan = |slot| {
        publish(&[
            "-p",
            "scan",
            "--version",
            "0.1.0-pr.1",
            "--var",
            "pr=42",
            "--artifact",
            slot,
        ])
    };
    let stderr = scan("github-comment.scan=typo=flake.nix");
    assert!(stderr.contains("undeclared file \"typo\""), "{stderr}");
    let stderr = scan("github-comment.scan=findings=flake.nix");
    assert!(
        stderr.contains("for publishers.github-comment.scan.token is not set"),
        "{stderr}"
    );

    // With everything in place, the secrets are checked before any write.
    let stderr = publish(&[
        "-p",
        "main",
        "--version",
        "0.1.0-main.1",
        "--var",
        "channel=edge",
    ]);
    assert!(
        stderr.contains("for publishers.oci-image.image.password is not set"),
        "{stderr}"
    );
    // A replaced image is added to the store as a copy, and the run goes on to the same check.
    repository.write("image.tar.gz", "image");
    let stderr = publish(&[
        "-p",
        "main",
        "--version",
        "0.1.0-main.1",
        "--var",
        "channel=edge",
        "--artifact",
        "oci-image.image=image.tar.gz",
    ]);
    assert!(
        stderr.contains("for publishers.oci-image.image.password is not set"),
        "{stderr}"
    );
    assert_eq!(repository.git(["tag", "--list"]), "");
}

#[test]
fn plan_and_prepare_a_release_candidate() {
    let repository = release_repository();

    let plan = presswerk_in(repository.path(), &["plan", "--pre", "rc"]);
    let stdout = String::from_utf8_lossy(&plan.stdout);
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    assert!(stdout.contains("next version       0.1.0-rc.1"), "{stdout}");
    assert!(
        stdout.contains("Run `presswerk prepare --pre rc` to commit 0.1.0-rc.1."),
        "{stdout}"
    );

    let prepared = presswerk_in(repository.path(), &["prepare", "--pre", "rc"]);
    let stdout = String::from_utf8_lossy(&prepared.stdout);
    assert!(
        prepared.status.success(),
        "{}",
        String::from_utf8_lossy(&prepared.stderr)
    );
    assert!(stdout.starts_with("Preparing v0.1.0-rc.1 on "), "{stdout}");
    assert!(
        repository
            .git(["show", "HEAD:Cargo.toml"])
            .contains("version = \"0.1.0-rc.1\"")
    );
}

#[test]
fn prepare_refuses_an_unknown_pre_release_identifier() {
    let output = presswerk(&["prepare", "--pre", "preview"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("invalid value 'preview' for '--pre <ID>'"),
        "{stderr}"
    );
    assert!(
        stderr.contains("[possible values: alpha, beta, rc]"),
        "{stderr}"
    );
}

fn committer_seconds(repository: &GitRepo, revision: &str) -> String {
    repository.git(["log", "-1", "--format=%ct", revision])
}

#[test]
fn version_describe_prints_only_the_version_on_stdout() {
    let repository = release_repository();
    let (seconds, sha) = (committer_seconds(&repository, "HEAD"), repository.head());

    let output = presswerk_in(repository.path(), &["version", "describe"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("0.1.0-dev.{seconds}.g{sha}\n")
    );
    assert!(output.stderr.is_empty(), "{output:?}");

    let again = presswerk_in(repository.path(), &["version", "describe", &sha]);
    assert_eq!(again.stdout, output.stdout);

    let pep440 = presswerk_in(
        repository.path(),
        &["version", "describe", "--format", "pep440", "HEAD"],
    );
    assert!(pep440.status.success(), "{pep440:?}");
    let dev = seconds.parse::<u64>().unwrap() * 1_000_000_000
        + u64::from_str_radix(&sha[..7], 16).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&pep440.stdout),
        format!("0.1.0.dev{dev}\n")
    );
}

#[test]
fn version_describe_notes_the_minimum_patch_bump_on_stderr() {
    let repository = ordinary_repository();

    let output = presswerk_in(
        repository.path(),
        &["version", "describe", "--label", "pr7"],
    );

    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("0.0.1-pr7."));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("note: no commit up to ")
            && stderr.contains("requires a release; using the minimum patch bump"),
        "{stderr}"
    );
}

#[test]
fn version_describe_refuses_a_label_for_pep440() {
    let output = presswerk(&[
        "version", "describe", "--format", "pep440", "--label", "pr7",
    ]);

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--label applies only"));
}

/// A clone of `origin` with only its last commit, as CI systems often check out.
fn shallow_clone(origin: &GitRepo) -> tempfile::TempDir {
    let clone = tempfile::tempdir().expect("create shallow clone directory");
    let output = std::process::Command::new("git")
        .args(["clone", "--quiet", "--depth=1"])
        .arg(format!("file://{}", origin.path().display()))
        .arg(clone.path())
        .output()
        .expect("run Git");
    assert!(output.status.success(), "{output:?}");
    assert!(clone.path().join(".git/shallow").exists());
    clone
}

#[test]
fn version_describe_works_without_analysis_in_a_shallow_clone() {
    let origin = release_repository();
    origin.write("more", "changed\n");
    origin.commit("🐛 Fix a bug");
    let clone = shallow_clone(&origin);
    let (seconds, sha) = (committer_seconds(&origin, "HEAD"), origin.head());

    let output = presswerk_in(clone.path(), &["version", "describe", "--no-analyze"]);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("0.0.1-dev.{seconds}.g{sha}\n")
    );
}

#[test]
fn version_describe_refuses_analysis_in_a_shallow_clone_with_a_hint() {
    let origin = release_repository();
    origin.write("more", "changed\n");
    origin.commit("🐛 Fix a bug");
    let clone = shallow_clone(&origin);

    let output = presswerk_in(clone.path(), &["version", "describe"]);

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("shallow clone") && stderr.contains("--no-analyze"),
        "{stderr}"
    );
}

#[test]
fn version_describe_reads_an_impure_declaration() {
    let repository = impure_repository(true);
    let output = presswerk_in(
        repository.path(),
        &[
            "version",
            "describe",
            "--no-analyze",
            "--label",
            "main",
            "HEAD",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let version = String::from_utf8_lossy(&output.stdout);
    assert!(version.starts_with("0.0.1-main."), "{version}");
}

#[test]
fn publish_impure_works_in_a_shallow_clone() {
    let origin = impure_repository(false);
    origin.write("more", "changed\n");
    origin.commit("🐛 Fix a bug");
    let clone = shallow_clone(&origin);

    let stderr = failure(&presswerk_in(
        clone.path(),
        &[
            "publish",
            "--impure",
            "-p",
            "main",
            "--version",
            "0.1.0-main.1",
            "--var",
            "channel=edge",
        ],
    ));

    // It gets past the evaluation to the last check before any write.
    assert!(
        stderr.contains("for publishers.oci-image.image.password is not set"),
        "{stderr}"
    );
}

#[test]
fn version_describe_refuses_the_identifiers_of_prepare_pre_as_labels() {
    for label in ["alpha", "beta", "rc"] {
        let output = presswerk(&["version", "describe", "--label", label]);

        assert!(!output.status.success(), "{label}");
        assert!(output.stdout.is_empty(), "{label}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("`prepare --pre` uses"), "{stderr}");
    }
}

#[test]
fn publish_impure_refuses_a_version_with_a_release_tag_of_the_default_declaration() {
    let repository = impure_repository(false);
    let publish = |version: &str| {
        failure(&presswerk_in(
            repository.path(),
            &[
                "publish",
                "--impure",
                "-p",
                "main",
                "--version",
                version,
                "--var",
                "channel=edge",
            ],
        ))
    };
    // A release in the format of presswerk.default, not of the profile.
    repository.git(["tag", "v0.1.0-main.1"]);
    let stderr = publish("0.1.0-main.1");
    assert!(
        stderr.contains("the release tag v0.1.0-main.1 exists"),
        "{stderr}"
    );
    // The profile's own format counts, too.
    repository.git(["tag", "snap-0.1.0-main.2"]);
    let stderr = publish("0.1.0-main.2");
    assert!(
        stderr.contains("the release tag snap-0.1.0-main.2 exists"),
        "{stderr}"
    );
}

/// A flake whose profiles share the version files `Cargo.toml`, `Cargo.lock`, and the PEP 440
/// `pyproject.toml`: `presswerk.default` releases, `presswerk.main` publishes an OCI image only
/// with `--impure`, and `presswerk.python` declares nothing but the PEP 440 file.
const IMPURE_PREPARE_FLAKE: &str = r#"{
  outputs = { self }:
    let
      base = {
        schemaVersion = 0;
        version = (builtins.fromTOML (builtins.readFile (self + "/Cargo.toml"))).package.version;
        stable = false;
        versionFiles = [
          { path = "Cargo.toml"; toml = "package.version"; }
          { path = "Cargo.lock"; cargoLock = "example"; }
          { path = "pyproject.toml"; toml = "project.version"; spelling = "pep440"; }
        ];
        tag.format = "v{version}";
        analyzer = {
          convention = "gitmoji";
          gitmoji.catalog = {};
        };
        changelog.path = "CHANGELOG.md";
      };
    in
    {
      presswerk.default = base // {
        publishers."github-release".default = {
          apiUrl = "https://api.github.com";
          repository = "owner/project";
          token.env = "GITHUB_TOKEN";
        };
      };
      presswerk.main = base // {
        impure = true;
        tag.format = "snap-{version}";
        publishers."oci-image".image = {
          repository = "ghcr.io/owner/project";
          platforms."linux/amd64" = "/nix/store/00000000000000000000000000000000-image.tar.gz";
          tags = [];
          aliases = [ "{var.channel}" ];
          username.env = "REGISTRY_USERNAME";
          password.env = "REGISTRY_TOKEN";
        };
      };
      presswerk.python = base // {
        impure = true;
        versionFiles = [
          { path = "pyproject.toml"; toml = "project.version"; spelling = "pep440"; }
        ];
        publishers = {};
      };
    };
}
"#;

/// A version as `version describe` gives it, which PEP 440 can spell.
const DESCRIBED: &str = "0.0.1-pr7.1796304193.g0123456789abcdef0123456789abcdef01234567";
/// The same with the label of the profile `main`.
const DESCRIBED_MAIN: &str = "0.0.1-main.1796304193.g0123456789abcdef0123456789abcdef01234567";

fn impure_prepare_repository() -> GitRepo {
    let repository = GitRepo::new();
    write_cargo_version(&repository, "0.0.0");
    repository.write(
        "pyproject.toml",
        "[project]\nname = \"example\"\nversion = \"0.0.0\"\n",
    );
    repository.write("flake.nix", IMPURE_PREPARE_FLAKE);
    repository.write("flake.lock", LOCK_FILE);
    repository.commit("🎉 Begin project");
    repository
}

fn success(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn prepare_impure_commits_the_version_files_on_a_detached_head() {
    let repository = impure_prepare_repository();
    let branch = repository.git(["symbolic-ref", "HEAD"]);
    let parent = repository.head();
    let pep440 = presswerk::describe::pep440_spelling(&DESCRIBED.parse().unwrap()).unwrap();

    let stdout = success(&presswerk_in(
        repository.path(),
        &["prepare", "--impure", "--version", DESCRIBED],
    ));

    let commit = repository.head();
    assert!(
        stdout.contains(&format!("Preparing impure {DESCRIBED} on {}", &parent[..7])),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("pyproject.toml  0.0.0 -> {pep440}")),
        "{stdout}"
    );
    assert!(stdout.contains("publish --impure HEAD"), "{stdout}");
    // No branch moves; HEAD is detached at the new commit on top of the old HEAD.
    assert_eq!(repository.git(["rev-parse", &branch]), parent);
    assert!(
        !repository
            .git_output(["symbolic-ref", "-q", "HEAD"])
            .status
            .success()
    );
    assert_eq!(repository.git(["rev-parse", "HEAD^"]), parent);
    assert_eq!(
        repository.git(["log", "-1", "--format=%B"]),
        format!("🚧 Impure {DESCRIBED}\n\nPresswerk-Impure: {DESCRIBED}")
    );
    assert_eq!(
        repository.git(["log", "-1", "--format=%an <%ae>|%cn <%ce>"]),
        "Presswerk Tests <presswerk@example.invalid>|Presswerk Tests <presswerk@example.invalid>"
    );
    // Only the version files change, each in its own spelling, with no changelog.
    assert_eq!(
        repository.git(["diff", "--name-only", &parent, &commit]),
        "Cargo.lock\nCargo.toml\npyproject.toml"
    );
    assert!(
        repository
            .git(["show", "HEAD:Cargo.toml"])
            .contains(&format!("version = \"{DESCRIBED}\""))
    );
    assert!(
        repository
            .git(["show", "HEAD:Cargo.lock"])
            .contains(&format!("version = \"{DESCRIBED}\""))
    );
    assert!(
        repository
            .git(["show", "HEAD:pyproject.toml"])
            .contains(&format!("version = \"{pep440}\""))
    );
    // The working tree and index match the commit.
    assert_eq!(repository.git(["status", "--porcelain"]), "");
}

#[test]
fn prepare_impure_takes_a_profile_and_its_subject_follows_the_analyzer() {
    let repository = impure_prepare_repository();
    let flake = IMPURE_PREPARE_FLAKE.replace(
        r#"convention = "gitmoji";
          gitmoji.catalog = {};"#,
        r#"convention = "conventional";
          conventional.catalog = {};"#,
    );
    repository.write("flake.nix", flake);
    repository.commit("chore: use conventional commits");

    success(&presswerk_in(
        repository.path(),
        &[
            "prepare",
            "--impure",
            "-p",
            "main",
            "--version",
            DESCRIBED_MAIN,
        ],
    ));

    assert_eq!(
        repository.git(["log", "-1", "--format=%s"]),
        format!("chore(impure): {DESCRIBED_MAIN}")
    );
}

#[test]
fn prepare_impure_options_need_impure_and_a_version() {
    let stderr = failure(&presswerk(&["prepare", "--impure"]));
    assert!(stderr.contains("--version"), "{stderr}");
    for option in [&["-p", "main"][..], &["--version", "1.0.0-pr.1"]] {
        let mut arguments = vec!["prepare"];
        arguments.extend(option);
        let stderr = failure(&presswerk(&arguments));
        assert!(stderr.contains("--impure"), "{option:?}: {stderr}");
    }
    for option in [&["--pre", "rc"][..], &["--trust-predecessor", "v1=abc"]] {
        let mut arguments = vec!["prepare", "--impure", "--version", "1.0.0-pr.1"];
        arguments.extend(option);
        let stderr = failure(&presswerk(&arguments));
        assert!(
            stderr.contains("cannot be used with"),
            "{option:?}: {stderr}"
        );
    }
}

#[test]
fn prepare_impure_checks_the_version_like_publish_impure() {
    let repository = impure_prepare_repository();
    let prepare = |arguments: &[&str]| {
        let mut all = vec!["prepare", "--impure"];
        all.extend(arguments);
        failure(&presswerk_in(repository.path(), &all))
    };
    let parent = repository.head();

    let stderr = prepare(&["--version", "0.1.0"]);
    assert!(stderr.contains("must be a pre-release"), "{stderr}");
    let stderr = prepare(&["--version", "0.1.0-rc.1"]);
    assert!(stderr.contains("which `prepare --pre` uses"), "{stderr}");
    let stderr = prepare(&["--version", "latest"]);
    assert!(stderr.contains("is no SemVer version"), "{stderr}");
    // A release tag in the format of the profile or of presswerk.default.
    repository.git(["tag", "v0.1.0-main.1"]);
    let stderr = prepare(&["-p", "main", "--version", "0.1.0-main.1"]);
    assert!(
        stderr.contains("the release tag v0.1.0-main.1 exists"),
        "{stderr}"
    );
    repository.git(["tag", "snap-0.1.0-main.2"]);
    let stderr = prepare(&["-p", "main", "--version", "0.1.0-main.2"]);
    assert!(
        stderr.contains("the release tag snap-0.1.0-main.2 exists"),
        "{stderr}"
    );
    // PEP 440 spells only a version of `version describe`.
    let stderr = prepare(&["--version", "0.1.0-pr.1"]);
    assert!(
        stderr.contains(
            "pyproject.toml spells the version in PEP 440, which has no spelling for 0.1.0-pr.1"
        ),
        "{stderr}"
    );
    // A profile of PEP 440 files alone carries no SemVer version to publish.
    let stderr = prepare(&["-p", "python", "--version", DESCRIBED]);
    assert!(
        stderr.contains("every version file of profile \"python\" spells the version in PEP 440"),
        "{stderr}"
    );
    // Local changes in a version file stay.
    repository.write(
        "pyproject.toml",
        "[project]\nname = \"example\"\nversion = \"0.0.0\"\n# local\n",
    );
    let stderr = prepare(&["--version", DESCRIBED]);
    assert!(
        stderr.contains("local changes in pyproject.toml would be overwritten"),
        "{stderr}"
    );

    assert_eq!(repository.head(), parent);
    assert!(
        repository
            .git_output(["symbolic-ref", "-q", "HEAD"])
            .status
            .success()
    );
}

#[test]
fn prepare_impure_works_in_a_shallow_clone() {
    let origin = impure_prepare_repository();
    origin.write("more", "changed\n");
    origin.commit("🐛 Fix a bug");
    let clone = shallow_clone(&origin);
    // The clone is a repository of this test, so it gets the test identity.
    for (key, value) in [
        ("user.name", "Presswerk Tests"),
        ("user.email", "presswerk@example.invalid"),
        ("commit.gpgSign", "false"),
    ] {
        let status = Command::new("git")
            .args(["config", key, value])
            .current_dir(clone.path())
            .status()
            .unwrap();
        assert!(status.success());
    }

    success(&presswerk_in(
        clone.path(),
        &["prepare", "--impure", "--version", DESCRIBED],
    ));

    let output = Command::new("git")
        .args(["show", "HEAD:Cargo.toml"])
        .current_dir(clone.path())
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains(DESCRIBED));
}

#[test]
fn an_impure_commit_is_refused_by_everything_but_publish_impure() {
    let repository = impure_prepare_repository();
    success(&presswerk_in(
        repository.path(),
        &["prepare", "--impure", "--version", DESCRIBED],
    ));
    for command in [&["plan"][..], &["prepare"], &["publish"]] {
        let stderr = failure(&presswerk_in(repository.path(), command));
        assert!(
            stderr.contains(&format!(
                "is a local commit of `prepare --impure` for version {DESCRIBED}"
            )),
            "{command:?}: {stderr}"
        );
    }
}

#[test]
fn publish_impure_takes_the_version_of_an_impure_commit() {
    let repository = impure_prepare_repository();
    let version = DESCRIBED_MAIN;
    success(&presswerk_in(
        repository.path(),
        &["prepare", "--impure", "-p", "main", "--version", version],
    ));
    let publish = |arguments: &[&str]| {
        let mut all = vec!["publish", "--impure", "-p", "main", "--var", "channel=edge"];
        all.extend(arguments);
        failure(&presswerk_in(repository.path(), &all))
    };

    // Without --version, the run gets to the last check before any write.
    let stderr = publish(&[]);
    assert!(
        stderr.contains("for publishers.oci-image.image.password is not set"),
        "{stderr}"
    );
    let stderr = publish(&["--version", version]);
    assert!(
        stderr.contains("for publishers.oci-image.image.password is not set"),
        "{stderr}"
    );
    let stderr = publish(&["--version", "0.0.1-main.2"]);
    assert!(
        stderr.contains(&format!(
            "--version 0.0.1-main.2 differs from version {DESCRIBED_MAIN} that `prepare --impure` committed"
        )),
        "{stderr}"
    );
}

#[test]
fn publish_impure_refuses_version_files_without_the_version() {
    let repository = impure_prepare_repository();
    let publish = |revision: &str, version: &str| {
        failure(&presswerk_in(
            repository.path(),
            &[
                "publish",
                "--impure",
                "-p",
                "main",
                "--var",
                "channel=edge",
                "--version",
                version,
                revision,
            ],
        ))
    };

    let stderr = publish("HEAD", DESCRIBED_MAIN);
    assert!(
        stderr.contains(&format!("do not carry version {DESCRIBED_MAIN}: Cargo.toml carries 0.0.0, Cargo.lock carries 0.0.0, pyproject.toml carries 0.0.0")),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!(
            "presswerk prepare --impure --version {DESCRIBED_MAIN}"
        )),
        "{stderr}"
    );
    // A version that PEP 440 cannot spell is never in a PEP 440 file.
    let stderr = publish("HEAD", "0.0.1-main.1");
    assert!(
        stderr.contains(
            "pyproject.toml spells the version in PEP 440, which has no spelling for 0.0.1-main.1"
        ),
        "{stderr}"
    );
    // A PEP 440 file must carry the PEP 440 spelling of the version.
    success(&presswerk_in(
        repository.path(),
        &[
            "prepare",
            "--impure",
            "-p",
            "main",
            "--version",
            DESCRIBED_MAIN,
        ],
    ));
    let pep440 = presswerk::describe::pep440_spelling(&DESCRIBED_MAIN.parse().unwrap()).unwrap();
    repository.write(
        "pyproject.toml",
        "[project]\nname = \"example\"\nversion = \"0.0.0\"\n",
    );
    let message = format!("🚧 Impure {DESCRIBED_MAIN}\n\nPresswerk-Impure: {DESCRIBED_MAIN}");
    repository.git([
        "commit",
        "--quiet",
        "--all",
        "--amend",
        "--message",
        &message,
    ]);
    let stderr = publish("HEAD", DESCRIBED_MAIN);
    assert!(stderr.contains("pyproject.toml carries 0.0.0"), "{stderr}");
    assert!(!stderr.contains("Cargo.toml carries"), "{stderr}");
    // An equivalent spelling that PEP 440 normalizes is not the spelling a file must hold.
    let noncanonical = pep440.replace(".dev", "DEV");
    repository.write(
        "pyproject.toml",
        format!("[project]\nname = \"example\"\nversion = \"{noncanonical}\"\n"),
    );
    repository.git([
        "commit",
        "--quiet",
        "--all",
        "--amend",
        "--message",
        &message,
    ]);
    let stderr = publish("HEAD", DESCRIBED_MAIN);
    assert!(
        stderr.contains(&format!("pyproject.toml carries {noncanonical}")),
        "{stderr}"
    );
    repository.write(
        "pyproject.toml",
        format!("[project]\nname = \"example\"\nversion = \"{pep440}\"\n"),
    );
    repository.git([
        "commit",
        "--quiet",
        "--all",
        "--amend",
        "--message",
        &message,
    ]);
    let stderr = publish("HEAD", DESCRIBED_MAIN);
    assert!(
        stderr.contains("for publishers.oci-image.image.password is not set"),
        "{stderr}"
    );
}

#[test]
fn prepare_without_a_git_identity_says_how_to_set_one() {
    // Keep the host's global and system Git configuration, and with it any identity, out of reach.
    let home = tempfile::tempdir().unwrap();
    let nowhere = home.path().join("missing");
    let environment = [
        ("HOME", home.path()),
        ("XDG_CONFIG_HOME", home.path()),
        ("GIT_CONFIG_GLOBAL", nowhere.as_path()),
        ("GIT_CONFIG_NOSYSTEM", Path::new("1")),
    ];
    for (repository, command) in [
        (
            impure_prepare_repository(),
            &["prepare", "--impure", "--version", DESCRIBED][..],
        ),
        (release_repository(), &["prepare"]),
    ] {
        repository.git(["config", "--unset", "user.name"]);
        repository.git(["config", "--unset", "user.email"]);
        let parent = repository.head();
        let stderr = failure(&presswerk_in_with(repository.path(), command, &environment));
        assert!(
            stderr.contains("no Git identity to commit with; set user.name and user.email"),
            "{command:?}: {stderr}"
        );
        assert_eq!(repository.head(), parent, "{command:?}");
        assert_eq!(repository.git(["status", "--porcelain"]), "", "{command:?}");
    }
}

/// `impure_prepare_repository` with the version files `extra` added to every profile but
/// `python`, and a release-worthy commit on top for `prepare`.
fn impure_prepare_repository_with(extra: &str, setup: impl FnOnce(&GitRepo)) -> GitRepo {
    let anchor = "spelling = \"pep440\"; }\n        ];\n        tag.format";
    assert_eq!(IMPURE_PREPARE_FLAKE.matches(anchor).count(), 1);
    let flake = IMPURE_PREPARE_FLAKE
        .replace(
            anchor,
            &format!("spelling = \"pep440\"; }}\n          {extra}\n        ];\n        tag.format"),
        )
        .replace(
            "gitmoji.catalog = {};",
            r#"gitmoji.catalog.sparkles = { emoji = "✨"; description = "Introduce new features."; semver = "minor"; };"#,
        );
    let repository = GitRepo::new();
    write_cargo_version(&repository, "0.0.0");
    repository.write(
        "pyproject.toml",
        "[project]\nname = \"example\"\nversion = \"0.0.0\"\n",
    );
    repository.write("flake.nix", flake);
    repository.write("flake.lock", LOCK_FILE);
    setup(&repository);
    repository.commit("✨ Add the first feature");
    repository
}

/// Runs `prepare` and `prepare --impure` and asserts that both fail with `expected` and leave
/// HEAD, the branch, the index, and `untouched` as they were.
fn assert_prepare_refuses(repository: &GitRepo, expected: &str, untouched: &[&Path]) {
    let snapshot = || {
        (
            repository.git(["rev-parse", "HEAD"]),
            repository.git(["symbolic-ref", "HEAD"]),
            repository.git(["ls-files", "--stage"]),
            untouched
                .iter()
                .map(|path| std::fs::read(path).ok())
                .collect::<Vec<_>>(),
        )
    };
    let before = snapshot();
    for command in [
        &["prepare"][..],
        &["prepare", "--impure", "--version", DESCRIBED],
    ] {
        let stderr = failure(&presswerk_in(repository.path(), command));
        assert!(stderr.contains(expected), "{command:?}: {stderr}");
        assert_eq!(snapshot(), before, "{command:?}");
    }
}

#[test]
fn prepare_never_overwrites_an_ignored_file_the_commit_does_not_hold() {
    let repository = impure_prepare_repository_with(
        r#"{ path = ".github/badge.svg"; badge = { colorScheme = "auto"; }; }"#,
        |repository| repository.write(".gitignore", ".github/badge.svg\n"),
    );
    repository.write(".github/badge.svg", "local badge\n");

    assert_prepare_refuses(
        &repository,
        ".github/badge.svg exists locally but not in the commit",
        &[&repository.path().join(".github/badge.svg")],
    );
    assert_eq!(
        std::fs::read_to_string(repository.path().join(".github/badge.svg")).unwrap(),
        "local badge\n"
    );
}

#[test]
fn prepare_never_writes_through_a_committed_symbolic_link() {
    let repository =
        impure_prepare_repository_with(r#"{ path = "VERSION"; plain = { }; }"#, |repository| {
            // The link text reads as the version, so `prepare` gets as far as writing it.
            repository.write("0.0.0", "unrelated\n");
            std::os::unix::fs::symlink("0.0.0", repository.path().join("VERSION")).unwrap();
        });

    assert_prepare_refuses(
        &repository,
        "VERSION is a symbolic link in the commit",
        &[&repository.path().join("0.0.0")],
    );
    assert_eq!(
        std::fs::read_to_string(repository.path().join("0.0.0")).unwrap(),
        "unrelated\n"
    );
}

#[test]
fn prepare_never_writes_through_a_hard_link() {
    let repository =
        impure_prepare_repository_with(r#"{ path = "VERSION"; plain = { }; }"#, |repository| {
            repository.write("VERSION", "0.0.0\n")
        });
    // A clean VERSION that shares its inode with a file outside the repository, as a build tree
    // that links its sources does.
    let outside = tempfile::tempdir().unwrap();
    let other = outside.path().join("VERSION");
    std::fs::hard_link(repository.path().join("VERSION"), &other).unwrap();
    assert_eq!(repository.git(["status", "--porcelain"]), "");

    assert_prepare_refuses(&repository, "VERSION has other hard links", &[&other]);
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "0.0.0\n");
}

#[test]
fn prepare_never_writes_through_a_local_parent_link() {
    let repository = impure_prepare_repository_with(
        r#"{ path = "badges/version.svg"; badge = { colorScheme = "auto"; }; }"#,
        |_| {},
    );
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), repository.path().join("badges")).unwrap();
    std::fs::write(repository.path().join(".git/info/exclude"), "badges\n").unwrap();

    assert_prepare_refuses(
        &repository,
        "badges is a local symbolic link",
        &[&outside.path().join("version.svg")],
    );
    assert!(!outside.path().join("version.svg").exists());
}

/// Like the release module, the flake reads the version only from `pyproject.toml`, so a PEP 440
/// development release there leaves no version, though `Chart.yaml`, a regex file the flake does
/// not read, spells it in SemVer.
const UNREADABLE_SEMVER_FLAKE: &str = r#"{
  outputs = { self }:
    let
      spelled = (builtins.fromTOML (builtins.readFile (self + "/pyproject.toml"))).project.version;
    in
    {
      presswerk.default = {
        schemaVersion = 0;
        version =
          if builtins.match ".*[.]dev.*" spelled != null
          then throw "pyproject.toml carries a PEP 440 development version, which defines no version"
          else spelled;
        stable = false;
        versionFiles = [
          { path = "pyproject.toml"; toml = "project.version"; spelling = "pep440"; }
          { path = "Chart.yaml"; regex = "^version: (?<version>.+)$"; }
        ];
        tag.format = "v{version}";
        analyzer = {
          convention = "gitmoji";
          gitmoji.catalog = {};
        };
        changelog.path = "CHANGELOG.md";
        publishers = {};
      };
    };
}
"#;

#[test]
fn prepare_impure_refuses_a_commit_whose_flake_reads_no_version() {
    let repository = GitRepo::new();
    repository.write(
        "pyproject.toml",
        "[project]\nname = \"example\"\nversion = \"0.0.0\"\n",
    );
    repository.write("Chart.yaml", "name: example\nversion: 0.0.0\n");
    repository.write("flake.nix", UNREADABLE_SEMVER_FLAKE);
    repository.write("flake.lock", LOCK_FILE);
    let parent = repository.commit("🎉 Begin project");
    let branch = repository.git(["symbolic-ref", "HEAD"]);

    let stderr = failure(&presswerk_in(
        repository.path(),
        &["prepare", "--impure", "--version", DESCRIBED],
    ));

    assert!(
        stderr.contains(&format!(
            "the flake of the prepared commit does not evaluate, so it cannot be built or published; HEAD stays at {}",
            &parent[..7]
        )),
        "{stderr}"
    );
    assert!(
        stderr.contains("pyproject.toml holds the PEP 440 development release"),
        "{stderr}"
    );
    assert!(stderr.contains("it does not read regex files"), "{stderr}");
    assert_eq!(repository.head(), parent);
    assert_eq!(repository.git(["symbolic-ref", "HEAD"]), branch);
    assert_eq!(repository.git(["status", "--porcelain"]), "");
    assert_eq!(
        std::fs::read_to_string(repository.path().join("Chart.yaml")).unwrap(),
        "name: example\nversion: 0.0.0\n"
    );
}

/// `presswerk.default` reads its version from `Cargo.toml` and `VERSION`, which must agree; the
/// profile `snapshot` declares only `Cargo.toml`, so `prepare --impure -p snapshot` leaves them
/// apart.
const DEFAULT_READS_MORE_FLAKE: &str = r#"{
  outputs = { self }:
    let
      read = path: builtins.readFile (self + "/${path}");
      cargo = (builtins.fromTOML (read "Cargo.toml")).package.version;
      plain = builtins.head (builtins.split "\n" (read "VERSION"));
      base = {
        schemaVersion = 0;
        version = cargo;
        stable = false;
        versionFiles = [ { path = "Cargo.toml"; toml = "package.version"; } ];
        tag.format = "snap-{version}";
        analyzer = {
          convention = "gitmoji";
          gitmoji.catalog = {};
        };
        changelog.path = "CHANGELOG.md";
        publishers = {};
      };
    in
    {
      presswerk.default = base // {
        version = if cargo == plain then cargo else throw "Cargo.toml has ${cargo}, but VERSION has ${plain}";
        versionFiles = base.versionFiles ++ [ { path = "VERSION"; plain = { }; } ];
        tag.format = "v{version}";
      };
      presswerk.snapshot = base // { impure = true; };
    };
}
"#;

#[test]
fn prepare_impure_checks_the_release_tags_of_the_prepared_commit() {
    let repository = GitRepo::new();
    write_cargo_version(&repository, "0.0.0");
    repository.write("VERSION", "0.0.0\n");
    repository.write("flake.nix", DEFAULT_READS_MORE_FLAKE);
    repository.write("flake.lock", LOCK_FILE);
    let parent = repository.commit("🎉 Begin project");
    let branch = repository.git(["symbolic-ref", "HEAD"]);

    let stderr = failure(&presswerk_in(
        repository.path(),
        &[
            "prepare",
            "--impure",
            "-p",
            "snapshot",
            "--version",
            "0.0.1-snap.1",
        ],
    ));

    assert!(
        stderr.contains(&format!(
            "`publish --impure` could not publish the prepared commit; HEAD stays at {}",
            &parent[..7]
        )),
        "{stderr}"
    );
    assert!(
        stderr.contains("could not read presswerk.default for its release tags"),
        "{stderr}"
    );
    assert_eq!(repository.head(), parent);
    assert_eq!(repository.git(["symbolic-ref", "HEAD"]), branch);
    assert_eq!(repository.git(["status", "--porcelain"]), "");
}

#[test]
fn prepare_impure_refuses_a_commit_whose_flake_declares_another_version() {
    let repository = GitRepo::new();
    write_cargo_version(&repository, "0.0.0");
    // The version is set explicitly instead of read from the version files.
    repository.write(
        "flake.nix",
        RELEASE_FLAKE.replace(
            r#"(builtins.fromTOML (builtins.readFile (self + "/Cargo.toml"))).package.version"#,
            r#""0.0.0""#,
        ),
    );
    repository.write("flake.lock", LOCK_FILE);
    let parent = repository.commit("🎉 Begin project");
    let branch = repository.git(["symbolic-ref", "HEAD"]);

    let stderr = failure(&presswerk_in(
        repository.path(),
        &["prepare", "--impure", "--version", "0.0.1-pr.1"],
    ));

    assert!(
        stderr.contains(&format!(
            "the flake of the prepared commit declares version 0.0.0, not 0.0.1-pr.1, so `publish --impure` could not publish it; HEAD stays at {}",
            &parent[..7]
        )),
        "{stderr}"
    );
    assert!(
        stderr.contains("The profile sets `version` explicitly"),
        "{stderr}"
    );
    assert_eq!(repository.head(), parent);
    assert_eq!(repository.git(["symbolic-ref", "HEAD"]), branch);
    assert_eq!(repository.git(["status", "--porcelain"]), "");
}

#[test]
fn plan_prepare_and_publish_fail_for_a_revision_that_names_no_commit() {
    let repository = impure_prepare_repository();
    let stderr = failure(&presswerk_in(repository.path(), &["publish", "v9.9.9"]));
    assert!(stderr.contains("resolve Git revision:"), "{stderr}");
    // An unborn HEAD names no commit either.
    let empty = GitRepo::new();
    for command in [&["plan"][..], &["prepare"], &["publish"]] {
        let stderr = failure(&presswerk_in(empty.path(), command));
        assert!(
            stderr.contains("resolve Git revision:"),
            "{command:?}: {stderr}"
        );
    }
}

#[test]
fn the_impure_trailer_counts_in_a_message_that_is_not_utf8() {
    let repository = impure_prepare_repository();
    success(&presswerk_in(
        repository.path(),
        &[
            "prepare",
            "--impure",
            "-p",
            "main",
            "--version",
            DESCRIBED_MAIN,
        ],
    ));
    // The same commit with a Latin-1 subject, as Git writes it with `i18n.commitEncoding=latin1`.
    let mut message = b"\xe9 Impure build\n\n".to_vec();
    message.extend(format!("Presswerk-Impure: {DESCRIBED_MAIN}\n").bytes());
    let file = repository.path().join(".git/latin1-message");
    std::fs::write(&file, message).unwrap();
    let commit = repository.git([
        "-c",
        "i18n.commitEncoding=latin1",
        "commit-tree",
        "HEAD^{tree}",
        "-p",
        "HEAD^",
        "-F",
        file.to_str().unwrap(),
    ]);
    repository.git(["checkout", "--quiet", "--detach", &commit]);
    assert!(
        std::str::from_utf8(&repository.git_output(["cat-file", "commit", "HEAD"]).stdout).is_err()
    );

    for command in [&["plan"][..], &["prepare"], &["publish"]] {
        let stderr = failure(&presswerk_in(repository.path(), command));
        assert!(
            stderr.contains("is a local commit of `prepare --impure`"),
            "{command:?}: {stderr}"
        );
    }
    // `publish --impure` takes the version from the trailer and gets to its last check.
    let stderr = failure(&presswerk_in(
        repository.path(),
        &["publish", "--impure", "-p", "main", "--var", "channel=edge"],
    ));
    assert!(
        stderr.contains("for publishers.oci-image.image.password is not set"),
        "{stderr}"
    );
}
