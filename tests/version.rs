use presswerk::declaration::{
    CargoLockVersionFile, JsonVersionFile, PlainOptions, PlainVersionFile, RegexVersionFile,
    Spelling, TomlVersionFile,
};
use presswerk::version::{
    CargoWorkspaceLock, SourceTree, VersionFileError, VersionFileWriter, cargo_workspace_packages,
    check_consistent_versions,
};
use semver::Version;
use std::collections::BTreeMap;

#[test]
fn writes_and_reads_a_toml_version_without_reformatting_the_file() {
    let writer = TomlVersionFile {
        path: "Cargo.toml".into(),
        toml: "package.version".into(),
        spelling: Default::default(),
    };
    let contents = "# manifest\n[package]\nname = \"example\"\nversion = \"1.2.3\" # released\n\n[dependencies]\nserde = \"1\"\n";

    let written = writer
        .write_version(contents, &Version::new(1, 3, 0))
        .unwrap();

    assert_eq!(
        writer.read_version(&written).unwrap(),
        Version::new(1, 3, 0)
    );
    assert!(written.starts_with("# manifest\n[package]\nname = \"example\"\n"));
    assert!(written.contains("version = \"1.3.0\" # released"));
    assert!(written.ends_with("[dependencies]\nserde = \"1\"\n"));
}

#[test]
fn preserves_crlf_around_a_toml_version() {
    let writer = TomlVersionFile {
        path: "Cargo.toml".into(),
        toml: "package.version".into(),
        spelling: Default::default(),
    };
    let contents = "[package]\r\nname = \"example\"\r\nversion = \"1.2.3\" # released\r\n\r\n[dependencies]\r\nserde = \"1\"\r\n";

    let written = writer
        .write_version(contents, &Version::new(1, 3, 0))
        .unwrap();

    assert_eq!(written, contents.replace("\"1.2.3\"", "\"1.3.0\""));
}

#[test]
fn reads_and_writes_only_the_local_cargo_lock_package() {
    let writer = CargoLockVersionFile {
        path: "Cargo.lock".into(),
        cargo_lock: "example".into(),
    };
    let contents = r#"version = 4

[[package]]
name = "example"
version = "9.9.9"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "example"
version = "1.2.3"
"#;

    let written = writer
        .write_version(contents, &Version::new(2, 0, 0))
        .unwrap();

    assert_eq!(
        writer.read_version(&written).unwrap(),
        Version::new(2, 0, 0)
    );
    assert_eq!(written, contents.replace("1.2.3", "2.0.0"));
}

#[test]
fn cargo_lock_writers_refuse_a_bump_that_may_invalidate_dependency_references() {
    let contents = r#"version = 4

[[package]]
name = "app"
version = "0.1.0"
dependencies = ["itoa 0.1.0", "itoa 1.0.19"]

[[package]]
name = "itoa"
version = "0.1.0"

[[package]]
name = "itoa"
version = "1.0.19"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;
    let crate_writer = CargoLockVersionFile {
        path: "Cargo.lock".into(),
        cargo_lock: "itoa".into(),
    };
    let workspace_writer = CargoWorkspaceLock {
        path: "Cargo.lock".into(),
        packages: vec!["app".into(), "itoa".into()],
    };
    for writer in [&crate_writer as &dyn VersionFileWriter, &workspace_writer] {
        let error = writer
            .write_version(contents, &Version::new(0, 2, 0))
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "cannot change itoa to 0.2.0 in Cargo.lock: dependency references to itoa may need updating because an external package has the same name"
        );
        assert_eq!(
            writer.read_version(contents).unwrap(),
            Version::new(0, 1, 0)
        );
        assert_eq!(
            writer
                .write_version(contents, &Version::new(0, 1, 0))
                .unwrap(),
            contents
        );
    }
}

#[test]
fn preserves_crlf_around_a_cargo_lock_version() {
    let writer = CargoLockVersionFile {
        path: "Cargo.lock".into(),
        cargo_lock: "example".into(),
    };
    let contents = "version = 4\r\n\r\n[[package]]\r\nname = \"dependency\"\r\nversion = \"9.9.9\"\r\n\r\n[[package]]\r\nname = \"example\"\r\nversion = \"1.2.3\"\r\n";
    let expected = contents.replace(
        "name = \"example\"\r\nversion = \"1.2.3\"",
        "name = \"example\"\r\nversion = \"2.0.0\"",
    );

    let written = writer
        .write_version(contents, &Version::new(2, 0, 0))
        .unwrap();

    assert_eq!(written, expected);
}

#[test]
fn requires_one_unambiguous_cargo_lock_package() {
    let writer = CargoLockVersionFile {
        path: "Cargo.lock".into(),
        cargo_lock: "duplicate".into(),
    };
    let contents = r#"version = 4

[[package]]
name = "duplicate"
version = "1.0.0"

[[package]]
name = "duplicate"
version = "2.0.0"
"#;

    assert!(
        writer
            .read_version(contents)
            .unwrap_err()
            .to_string()
            .contains("more than one local package")
    );
}

#[test]
fn checks_that_all_version_files_agree() {
    let manifest = TomlVersionFile {
        path: "Cargo.toml".into(),
        toml: "package.version".into(),
        spelling: Default::default(),
    };
    let lock = CargoLockVersionFile {
        path: "Cargo.lock".into(),
        cargo_lock: "example".into(),
    };
    let manifest_contents = "[package]\nversion = \"1.2.3\"\n";
    let matching_lock = "[[package]]\nname = \"example\"\nversion = \"1.2.3\"\n";
    let mismatching_lock = matching_lock.replace("1.2.3", "1.2.4");

    assert_eq!(
        check_consistent_versions(&[
            (&manifest as &dyn VersionFileWriter, manifest_contents),
            (&lock as &dyn VersionFileWriter, matching_lock),
        ])
        .unwrap(),
        Version::new(1, 2, 3)
    );
    assert!(
        check_consistent_versions(&[
            (&manifest as &dyn VersionFileWriter, manifest_contents),
            (&lock as &dyn VersionFileWriter, &mismatching_lock),
        ])
        .unwrap_err()
        .to_string()
        .contains("version files disagree")
    );
}

#[test]
fn writes_a_nested_json_version_without_reformatting_the_file() {
    let writer = JsonVersionFile {
        path: "plugin.json".into(),
        json: "plugin.version".into(),
        spelling: Default::default(),
    };
    let contents = "{\n    \"name\": \"example\",\n    \"plugin\": { \"version\": \"1.2.3\", \"tags\": [\"a\"] },\n    \"version\": \"9.9.9\"\n}\n";

    let written = writer
        .write_version(contents, &Version::new(1, 3, 0))
        .unwrap();

    assert_eq!(written, contents.replace("\"1.2.3\"", "\"1.3.0\""));
    assert_eq!(
        writer.read_version(&written).unwrap(),
        Version::new(1, 3, 0)
    );
}

#[test]
fn writes_the_root_package_version_of_an_npm_lockfile() {
    let writer = JsonVersionFile {
        path: "package-lock.json".into(),
        json: r#"packages."".version"#.into(),
        spelling: Default::default(),
    };
    let contents = r#"{
  "name": "frontend",
  "version": "0.38.2",
  "lockfileVersion": 3,
  "packages": {
    "": {
      "name": "frontend",
      "version": "0.38.2"
    },
    "node_modules/left-pad": {
      "version": "0.38.2"
    }
  }
}
"#;
    assert_eq!(
        writer.read_version(contents).unwrap(),
        Version::new(0, 38, 2)
    );

    let written = writer
        .write_version(contents, &Version::new(0, 39, 0))
        .unwrap();

    assert_eq!(
        written,
        contents.replacen(
            "\"name\": \"frontend\",\n      \"version\": \"0.38.2\"",
            "\"name\": \"frontend\",\n      \"version\": \"0.39.0\"",
            1
        )
    );
}

#[test]
fn selects_a_toml_key_segment_with_a_dot() {
    let writer = TomlVersionFile {
        path: "versions.toml".into(),
        toml: r#"components."api.v1".version"#.into(),
        spelling: Default::default(),
    };
    let contents = "[components.\"api.v1\"]\nversion = \"1.2.3\"\n\n[components.api.v1]\nversion = \"9.9.9\"\n";

    let written = writer
        .write_version(contents, &Version::new(1, 3, 0))
        .unwrap();

    assert_eq!(written, contents.replace("\"1.2.3\"", "\"1.3.0\""));
}

#[test]
fn rejects_a_malformed_key() {
    let writer = JsonVersionFile {
        path: "package-lock.json".into(),
        json: r#"packages."version"#.into(),
        spelling: Default::default(),
    };
    assert!(
        writer
            .read_version("{}")
            .unwrap_err()
            .to_string()
            .contains("is not a TOML dotted key")
    );
}

#[test]
fn rejects_missing_and_non_string_json_versions() {
    let missing = JsonVersionFile {
        path: "package.json".into(),
        json: "version".into(),
        spelling: Default::default(),
    };
    assert!(
        missing
            .read_version("{\"name\": \"example\"}")
            .unwrap_err()
            .to_string()
            .contains("does not contain JSON key version")
    );
    assert!(
        missing
            .write_version("{\"version\": 1}", &Version::new(1, 0, 0))
            .unwrap_err()
            .to_string()
            .contains("must be a string")
    );
}

#[test]
fn keeps_the_line_break_of_a_plain_version_file() {
    let writer = PlainVersionFile {
        path: "VERSION".into(),
        plain: PlainOptions {},
        spelling: Default::default(),
    };

    for (contents, written) in [
        ("1.2.3\n", "1.3.0\n"),
        ("1.2.3\r\n", "1.3.0\r\n"),
        ("1.2.3", "1.3.0"),
    ] {
        assert_eq!(
            writer.read_version(contents).unwrap(),
            Version::new(1, 2, 3)
        );
        assert_eq!(
            writer
                .write_version(contents, &Version::new(1, 3, 0))
                .unwrap(),
            written
        );
    }
    assert!(writer.read_version("1.2.3\nmore\n").is_err());
}

#[test]
fn replaces_only_the_version_group_of_a_regex_match() {
    let writer = RegexVersionFile {
        path: "Chart.yaml".into(),
        regex: r"^version: (?<version>\S+)$".into(),
        spelling: Default::default(),
    };
    let contents = "apiVersion: v2\nversion: 1.2.3\nappVersion: 1.2.3\n";

    let written = writer
        .write_version(contents, &Version::new(1, 3, 0))
        .unwrap();

    assert_eq!(
        written,
        "apiVersion: v2\nversion: 1.3.0\nappVersion: 1.2.3\n"
    );
    assert_eq!(
        writer.read_version(&written).unwrap(),
        Version::new(1, 3, 0)
    );
}

#[test]
fn a_regex_must_match_exactly_once() {
    let writer = RegexVersionFile {
        path: "Chart.yaml".into(),
        regex: r"(?<version>\d+\.\d+\.\d+)".into(),
        spelling: Default::default(),
    };

    for (contents, message) in [
        ("no version here\n", "does not match"),
        ("1.2.3 and 4.5.6\n", "matches more than once"),
    ] {
        assert!(
            writer
                .read_version(contents)
                .unwrap_err()
                .to_string()
                .contains(message)
        );
    }
}

/// A commit made of the given files.
struct Files(BTreeMap<&'static str, &'static str>);

impl SourceTree for Files {
    fn read(&self, path: &str) -> Result<Option<String>, VersionFileError> {
        Ok(self.0.get(path).map(|contents| (*contents).to_owned()))
    }

    fn directories(&self) -> Result<Vec<String>, VersionFileError> {
        let mut directories: Vec<String> = self
            .0
            .keys()
            .flat_map(|path| {
                let parts: Vec<&str> = path.split('/').collect();
                (1..parts.len()).map(move |end| parts[..end].join("/"))
            })
            .collect();
        directories.sort();
        directories.dedup();
        Ok(directories)
    }
}

fn member(name: &str, version: &str) -> String {
    format!("[package]\nname = \"{name}\"\n{version}\n")
}

#[test]
fn resolves_the_workspace_members_that_inherit_the_version() {
    let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
    let files = Files(BTreeMap::from([
        (
            "rust/Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\", \"./tools/cli/\", \"crates/*\"]\nexclude = [\"crates/old\", \"tools\"]\n\n[workspace.package]\nversion = \"1.2.3\"\n\n[package]\nname = \"root\"\nversion.workspace = true\n",
        ),
        (
            "rust/crates/a/Cargo.toml",
            leak(member("a", "version.workspace = true")),
        ),
        (
            "rust/crates/b/Cargo.toml",
            leak(member("b", "version = { workspace = true }")),
        ),
        (
            "rust/crates/own/Cargo.toml",
            leak(member("own", "version = \"9.0.0\"")),
        ),
        (
            "rust/crates/old/Cargo.toml",
            leak(member("old", "version.workspace = true")),
        ),
        (
            "rust/crates/a/nested/Cargo.toml",
            leak(member("nested", "version.workspace = true")),
        ),
        (
            "rust/tools/cli/Cargo.toml",
            leak(member("cli", "version.workspace = true")),
        ),
    ]));

    assert_eq!(
        cargo_workspace_packages("rust/Cargo.toml", &files).unwrap(),
        ["root", "a", "b", "cli"]
    );
}

#[test]
fn rejects_workspaces_without_inheriting_members_or_with_missing_manifests() {
    let own_versions = Files(BTreeMap::from([
        ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
        (
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"1.0.0\"\n",
        ),
    ]));
    assert!(
        cargo_workspace_packages("Cargo.toml", &own_versions)
            .unwrap_err()
            .to_string()
            .contains("inherits workspace.package.version")
    );

    let missing = Files(BTreeMap::from([(
        "Cargo.toml",
        "[workspace]\nmembers = [\"a\"]\n",
    )]));
    assert!(
        cargo_workspace_packages("Cargo.toml", &missing)
            .unwrap_err()
            .to_string()
            .contains("workspace member a of Cargo.toml has no Cargo.toml")
    );

    let crate_manifest = Files(BTreeMap::from([(
        "Cargo.toml",
        "[package]\nname = \"a\"\nversion = \"1.0.0\"\n",
    )]));
    assert!(
        cargo_workspace_packages("Cargo.toml", &crate_manifest)
            .unwrap_err()
            .to_string()
            .contains("has no [workspace] table")
    );
}

#[test]
fn writes_and_reads_every_workspace_member_in_cargo_lock() {
    let writer = CargoWorkspaceLock {
        path: "Cargo.lock".into(),
        packages: vec!["a".into(), "b".into()],
    };
    let contents = "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"1.2.3\"\n\n[[package]]\nname = \"dependency\"\nversion = \"1.2.3\"\n\n[[package]]\nname = \"b\"\nversion = \"1.2.3\"\ndependencies = [\n \"a\",\n]\n";

    let written = writer
        .write_version(contents, &Version::new(1, 10, 0))
        .unwrap();

    assert_eq!(
        written,
        contents.replacen("\"1.2.3\"", "\"1.10.0\"", 1).replace(
            "name = \"b\"\nversion = \"1.2.3\"",
            "name = \"b\"\nversion = \"1.10.0\""
        )
    );
    assert_eq!(
        writer.read_version(&written).unwrap(),
        Version::new(1, 10, 0)
    );
    assert!(
        writer
            .read_version(contents.replacen("1.2.3", "1.2.4", 1).as_str())
            .unwrap_err()
            .to_string()
            .contains("workspace members disagree in Cargo.lock: a has 1.2.4, but b has 1.2.3")
    );
}

fn pyproject() -> TomlVersionFile {
    TomlVersionFile {
        path: "pyproject.toml".into(),
        toml: "project.version".into(),
        spelling: Spelling::Pep440,
    }
}

#[test]
fn writes_and_reads_the_pep440_spelling() {
    let writer = pyproject();
    let contents = "[project]\nname = \"example\"\nversion = \"1.2.3\"\n";
    for (version, spelled) in [
        ("1.3.0", "1.3.0"),
        ("1.3.0-rc.1", "1.3.0rc1"),
        ("1.3.0-beta.2", "1.3.0b2"),
        ("1.3.0-alpha.3", "1.3.0a3"),
    ] {
        let version = Version::parse(version).unwrap();
        let written = writer.write_version(contents, &version).unwrap();
        assert_eq!(written, contents.replace("1.2.3", spelled));
        assert_eq!(writer.read_version(&written).unwrap(), version);
    }

    let plain = PlainVersionFile {
        path: "VERSION".into(),
        plain: PlainOptions {},
        spelling: Spelling::Pep440,
    };
    let rc = Version::parse("1.3.0-rc.1").unwrap();
    assert_eq!(plain.write_version("1.2.3\n", &rc).unwrap(), "1.3.0rc1\n");
    assert_eq!(plain.read_version("1.3.0rc1\n").unwrap(), rc);

    let json = JsonVersionFile {
        path: "package.json".into(),
        json: "version".into(),
        spelling: Spelling::Pep440,
    };
    assert_eq!(
        json.write_version("{\"version\": \"1.2.3\"}", &rc).unwrap(),
        "{\"version\": \"1.3.0rc1\"}"
    );

    let regex = RegexVersionFile {
        path: "src/example/__init__.py".into(),
        regex: r#"^__version__ = "(?<version>[^"]+)"$"#.into(),
        spelling: Spelling::Pep440,
    };
    assert_eq!(
        regex
            .write_version("__version__ = \"1.2.3\"\n", &rc)
            .unwrap(),
        "__version__ = \"1.3.0rc1\"\n"
    );
}

#[test]
fn fails_for_versions_without_a_pep440_spelling() {
    let writer = pyproject();
    let contents = "[project]\nversion = \"1.2.3\"\n";
    for version in ["1.3.0-dev.1", "1.3.0-c.1", "1.3.0-rc.1.2", "1.3.0+build"] {
        let error = writer
            .write_version(contents, &Version::parse(version).unwrap())
            .unwrap_err()
            .to_string();
        assert!(error.contains("cannot write pyproject.toml"), "{error}");
    }
    for spelled in ["1.3.0-rc.1", "1.3.0.dev1", "1.3", "1.3.0+local"] {
        assert!(
            writer
                .read_version(&contents.replace("1.2.3", spelled))
                .is_err(),
            "{spelled}"
        );
    }
}

#[test]
fn compares_pep440_files_by_their_decoded_version() {
    let manifest = TomlVersionFile {
        path: "Cargo.toml".into(),
        toml: "package.version".into(),
        spelling: Spelling::Semver,
    };
    let pyproject = pyproject();
    let pyproject_contents = "[project]\nversion = \"1.2.3rc1\"\n";

    assert_eq!(
        check_consistent_versions(&[
            (&pyproject as &dyn VersionFileWriter, pyproject_contents),
            (
                &manifest as &dyn VersionFileWriter,
                "[package]\nversion = \"1.2.3-rc.1\"\n"
            ),
        ])
        .unwrap(),
        Version::parse("1.2.3-rc.1").unwrap()
    );
    // Other SemVer spellings of a release candidate have no PEP 440 spelling.
    assert!(
        check_consistent_versions(&[
            (
                &manifest as &dyn VersionFileWriter,
                "[package]\nversion = \"1.2.3-c.1\"\n"
            ),
            (&pyproject as &dyn VersionFileWriter, pyproject_contents),
        ])
        .unwrap_err()
        .to_string()
        .contains("version files disagree")
    );

    let error = check_consistent_versions(&[
        (
            &manifest as &dyn VersionFileWriter,
            "[package]\nversion = \"1.2.3-rc.2\"\n",
        ),
        (&pyproject as &dyn VersionFileWriter, pyproject_contents),
    ])
    .unwrap_err()
    .to_string();
    assert_eq!(
        error,
        "version files disagree: Cargo.toml contains 1.2.3-rc.2, but pyproject.toml contains 1.2.3-rc.1"
    );
}
