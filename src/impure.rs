//! `presswerk publish --impure`: publishes something that the commit alone does not determine,
//! such as a build of a branch.
//!
//! It never pushes a tag, has no master record, and never enters the release history, so no
//! predecessor, pending release, or history is checked. Every other check of `publish` applies:
//! the publishers compare their remote state before anything is written, so a retry with the same
//! inputs changes nothing and different bytes under the same version fail. The version is a
//! SemVer pre-release that no release can take: its first identifier is none of those that
//! `prepare --pre` uses, and no release tag carries it.

use crate::declaration::Purity;
use crate::evaluation::{DEFAULT_PROFILE, EvaluationError, ReleaseDeclarationEvaluator};
use crate::pep440;
use crate::prerelease::PreReleaseIdentifier;
use crate::publication::{
    Progress, PublicationError, PublishEvent, PublishReport, Release, check_secrets,
    fetch_artifacts, run_publishers,
};
use crate::publishers::{EmbeddedVersion, ReplacedArtifact, Session, check_claims};
use clap::ValueEnum;
use semver::Version;
use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// What `publish --impure` publishes, as given on the command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImpureRequest {
    /// The revision whose flake declares the profile.
    pub revision: String,
    /// The profile, the flake output `presswerk.<profile>`.
    pub profile: String,
    /// Archives that replace the store paths of a publisher, as `<publisher>=<path>`.
    pub artifacts: Vec<String>,
    /// Values of `{var.<key>}` placeholders, as `<key>=<value>`.
    pub variables: Vec<String>,
    /// The version, required when no artifact carries one.
    pub version: Option<String>,
}

/// Publishes the profile of `request` without a tag, reporting each step to `progress`.
pub fn publish_impure(
    repository_path: impl AsRef<Path>,
    request: &ImpureRequest,
    jobs: NonZeroUsize,
    fail_fast: bool,
    progress: &mut Progress<'_>,
) -> Result<PublishReport, PublicationError> {
    let repository_path = repository_path.as_ref();
    validate_profile(&request.profile)?;
    let variables = parse_variables(&request.variables)?;
    let artifacts = parse_artifacts(&request.artifacts)?;
    let given_version = request
        .version
        .as_deref()
        .map(|version| {
            Version::parse(version).map_err(|error| {
                PublicationError::new(format!(
                    "--version {version:?} is no SemVer version: {error}"
                ))
            })
        })
        .transpose()?;

    // No history is needed, so a shallow clone, as CI checks out, works.
    let evaluated = ReleaseDeclarationEvaluator::new()
        .allow_shallow()
        .with_profile(&request.profile, Purity::Impure { variables })
        .evaluate(repository_path, &request.revision)
        .map_err(|error| PublicationError::new(error.to_string()))?;
    let mut declaration = evaluated.declaration;
    // Read the secrets first, so that nothing printed from here on can show one.
    let session = Session {
        impure: true,
        ..Session::for_declaration(&declaration)
    };

    let mut embedded = Vec::new();
    for (address, files) in &artifacts {
        let (registration, publisher) =
            declaration.publishers.get_mut(address).ok_or_else(|| {
                PublicationError::new(format!(
                    "--artifact {address}: profile {:?} declares no publisher {address}",
                    request.profile
                ))
            })?;
        // Copies in the store, named by their contents: a retry recognizes the same files from
        // any workspace, other bytes never pass as them, and none is executable.
        let staged = stage(files)?;
        let stored = crate::artifacts::add(&staged.directory)
            .map_err(|error| PublicationError::new(format!("--artifact {address}: {error}")))?;
        let versions =
            (registration.replace_artifacts)(publisher, &staged.files, Path::new(&stored))
                .map_err(|error| PublicationError::new(format!("--artifact {address}: {error}")))?;
        embedded.extend(versions);
    }
    let version = resolve_version(given_version.as_ref(), &embedded)?;
    // A release may be tagged in the format of `presswerk.default` rather than the profile's.
    let mut formats = vec![declaration.tag.clone()];
    if request.profile != DEFAULT_PROFILE {
        match ReleaseDeclarationEvaluator::new()
            .allow_shallow()
            .with_purity(Purity::Inspect)
            // The commit of the profile, so both formats come from one snapshot even if the
            // revision moves meanwhile.
            .evaluate(repository_path, &evaluated.commit.to_string())
        {
            Ok(default) if default.declaration.tag != declaration.tag => {
                formats.push(default.declaration.tag);
            }
            Ok(_) | Err(EvaluationError::MissingDeclaration(_)) => {}
            Err(error) => {
                return Err(PublicationError::new(format!(
                    "could not read presswerk.default for its release tags: {error}"
                )));
            }
        }
    }
    for format in &formats {
        let tag = format
            .render(&version)
            .map_err(|error| PublicationError::new(error.to_string()))?;
        refuse_release_tag(repository_path, &tag, &version)?;
    }

    let publishers = declaration
        .publishers
        .nodes()
        .map_err(|error| PublicationError::new(error.to_string()))?;
    let refused: Vec<_> = publishers
        .iter()
        .filter_map(|node| {
            node.publisher
                .check_impure()
                .err()
                .map(|error| format!("publishers.{}: {error}", node.name))
        })
        .collect();
    if !refused.is_empty() {
        return Err(PublicationError::new(refused.join("; ")));
    }
    check_claims(&declaration.publishers, &version).map_err(PublicationError::new)?;
    check_secrets(&session)?;

    let release = Release {
        commit: evaluated.commit.to_string(),
        // Publishers that name a release by its tag refuse `--impure`; the others only describe it.
        tag: declaration
            .tag
            .render(&version)
            .map_err(|error| PublicationError::new(error.to_string()))?,
        version,
        notes: String::new(),
    };
    // Every publisher must be able to express this version before anything is written.
    for node in &publishers {
        node.publisher
            .describe(&release.version, &release.tag)
            .map_err(|error| PublicationError::new(format!("{}: {error}", node.name)))?;
    }
    // The roots also keep the stored replacements from garbage collection.
    let _artifact_roots = fetch_artifacts(&publishers)?;

    let name = release.version.to_string();
    progress(PublishEvent::Started {
        tag: &name,
        commit: &release.commit,
    });
    let (_, outcomes) = run_publishers(
        None,
        &release,
        &publishers,
        &session,
        jobs,
        fail_fast,
        progress,
    )?;
    Ok(PublishReport {
        commit: release.commit,
        tag: name,
        tag_step: None,
        publisher_outcomes: publishers
            .into_iter()
            .zip(outcomes)
            .map(|(publisher, outcome)| (publisher.name, outcome))
            .collect(),
    })
}

/// A profile names a flake output, `presswerk.<profile>`.
fn validate_profile(profile: &str) -> Result<(), PublicationError> {
    if is_name(profile) {
        Ok(())
    } else {
        Err(PublicationError::new(format!(
            "profile {profile:?} must consist of letters, digits, `_`, and `-`"
        )))
    }
}

fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Reads `--var <key>=<value>` arguments. A key is given at most once, and a value is not empty
/// and has no braces, so it cannot form another placeholder.
pub fn parse_variables(arguments: &[String]) -> Result<BTreeMap<String, String>, PublicationError> {
    let mut variables = BTreeMap::new();
    for argument in arguments {
        let (key, value) = argument.split_once('=').ok_or_else(|| {
            PublicationError::new(format!(
                "--var {argument:?} must have the form <key>=<value>"
            ))
        })?;
        if !is_name(key) {
            return Err(PublicationError::new(format!(
                "--var key {key:?} must consist of letters, digits, `_`, and `-`"
            )));
        }
        if value.is_empty() || value.contains(['{', '}']) {
            return Err(PublicationError::new(format!(
                "--var {key} needs a value without braces, not {value:?}"
            )));
        }
        if variables.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(PublicationError::new(format!("--var {key} is given twice")));
        }
    }
    Ok(variables)
}

/// Reads `--artifact <publisher>=<path>` arguments into the files of each publisher, in the
/// order given. Every path must be a file, or a link to one; it is made absolute, but keeps its
/// file name, which names a Python distribution even when it links into the store.
pub fn parse_artifacts(
    arguments: &[String],
) -> Result<BTreeMap<String, Vec<PathBuf>>, PublicationError> {
    let mut artifacts: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for argument in arguments {
        let (address, path) = argument
            .split_once('=')
            .filter(|(address, path)| address.contains('.') && !path.is_empty())
            .ok_or_else(|| {
                PublicationError::new(format!(
                    "--artifact {argument:?} must have the form <type>.<name>=<path>, such as npm.lib=./lib.tgz"
                ))
            })?;
        let file = std::path::absolute(path).map_err(|error| {
            PublicationError::new(format!("--artifact {address}: cannot read {path}: {error}"))
        })?;
        // `is_file` follows links, as the copy into the store does.
        if !file.is_file() {
            return Err(PublicationError::new(format!(
                "--artifact {address}: {path} is not a file"
            )));
        }
        artifacts.entry(address.to_owned()).or_default().push(file);
    }
    Ok(artifacts)
}

/// Read-only copies of the artifacts of one publisher in a directory of their own, under their
/// file names, ready to be added to the store.
#[derive(Debug)]
struct Staged {
    _root: tempfile::TempDir,
    directory: PathBuf,
    files: Vec<PathBuf>,
}

/// Copies `files` into a new directory. Every copy is read-only and not executable, so the store
/// path of the directory depends on the bytes and names alone.
fn stage(files: &[PathBuf]) -> Result<Staged, PublicationError> {
    let root = tempfile::Builder::new()
        .prefix("presswerk-artifacts-")
        .tempdir()
        .map_err(|error| {
            PublicationError::new(format!(
                "could not create a directory for artifacts: {error}"
            ))
        })?;
    let directory = root.path().join("presswerk-artifacts");
    let failed = |action: &str, path: &Path, error: std::io::Error| {
        PublicationError::new(format!("could not {action} {}: {error}", path.display()))
    };
    std::fs::create_dir(&directory).map_err(|error| failed("create", &directory, error))?;
    let mut copies = Vec::with_capacity(files.len());
    for file in files {
        let name = file
            .file_name()
            .ok_or_else(|| PublicationError::new(format!("{} has no file name", file.display())))?;
        let copy = directory.join(name);
        if copy.exists() {
            return Err(PublicationError::new(format!(
                "two artifacts of one publisher are named {}",
                name.to_string_lossy()
            )));
        }
        std::fs::copy(file, &copy).map_err(|error| failed("copy", file, error))?;
        std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o444))
            .map_err(|error| failed("protect", &copy, error))?;
        copies.push(copy);
    }
    Ok(Staged {
        _root: root,
        directory,
        files: copies,
    })
}

/// The version of the publication: `--version`, or else the one SemVer version the artifacts
/// carry. Every artifact must carry the same version, compared in PEP 440 for Python, and the
/// version must be a pre-release.
pub fn resolve_version(
    given: Option<&Version>,
    artifacts: &[ReplacedArtifact],
) -> Result<Version, PublicationError> {
    let mut source = given.map(|version| (version.clone(), "--version".to_owned()));
    for artifact in artifacts {
        let EmbeddedVersion::SemVer(text) = &artifact.version else {
            continue;
        };
        let found = Version::parse(text).map_err(|error| {
            PublicationError::new(format!(
                "{} carries version {text:?}, which is no SemVer version: {error}",
                artifact.path.display()
            ))
        })?;
        match &source {
            None => source = Some((found, artifact.path.display().to_string())),
            Some((version, from)) if *version != found => {
                return Err(PublicationError::new(format!(
                    "{} carries version {found}, but {from} says {version}",
                    artifact.path.display()
                )));
            }
            Some(_) => {}
        }
    }
    let Some((version, from)) = source else {
        return Err(PublicationError::new(
            "--version is required: no --artifact carries a SemVer version; OCI images and Python files carry none that Presswerk can use",
        ));
    };
    for artifact in artifacts {
        if let EmbeddedVersion::Pep440(text) = &artifact.version
            && !pep440::same_version(text, &version)
        {
            return Err(PublicationError::new(format!(
                "{} carries version {text}, which is not {version} from {from} in PEP 440",
                artifact.path.display()
            )));
        }
    }
    if version.pre.is_empty() {
        return Err(PublicationError::new(format!(
            "version {version} from {from} must be a pre-release, so an impure publication never takes the name of a release"
        )));
    }
    // `prepare --pre` releases pre-releases with these identifiers, such as `1.4.0-rc.1`.
    let identifier = version.pre.as_str().split('.').next().unwrap_or_default();
    if PreReleaseIdentifier::from_str(identifier, false).is_ok() {
        return Err(PublicationError::new(format!(
            "version {version} from {from} starts its pre-release with {identifier:?}, which `prepare --pre` uses for releases; use another label, such as `version describe` gives"
        )));
    }
    Ok(version)
}

/// Fails if the local repository has the release tag of `version`, so an impure publication
/// never takes the version of a release, such as one of an older release line. Only local tags
/// count, so CI must fetch them, as `version describe` needs anyway.
fn refuse_release_tag(
    repository_path: &Path,
    tag: &str,
    version: &Version,
) -> Result<(), PublicationError> {
    let repository = git2::Repository::open(repository_path).map_err(|error| {
        PublicationError::new(format!(
            "could not open Git repository {}: {error}",
            repository_path.display()
        ))
    })?;
    match repository.find_reference(&format!("refs/tags/{tag}")) {
        Ok(_) => Err(PublicationError::new(format!(
            "version {version} is released: the release tag {tag} exists, so an impure publication cannot take it"
        ))),
        Err(error) if error.code() == git2::ErrorCode::NotFound => Ok(()),
        Err(error) => Err(PublicationError::new(format!(
            "could not look up the release tag {tag}: {error}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn semver(path: &str, version: &str) -> ReplacedArtifact {
        ReplacedArtifact {
            path: PathBuf::from(path),
            version: EmbeddedVersion::SemVer(version.into()),
        }
    }

    fn pep440(path: &str, version: &str) -> ReplacedArtifact {
        ReplacedArtifact {
            path: PathBuf::from(path),
            version: EmbeddedVersion::Pep440(version.into()),
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn the_version_comes_from_the_flag_or_the_artifacts_and_must_agree() {
        let version = Version::parse("1.3.0-pr123.1").unwrap();
        assert_eq!(resolve_version(Some(&version), &[]).unwrap(), version);
        assert_eq!(
            resolve_version(None, &[semver("lib.tgz", "1.3.0-pr123.1")]).unwrap(),
            version
        );
        let error = resolve_version(Some(&version), &[semver("lib.tgz", "1.3.0-pr123.2")])
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "lib.tgz carries version 1.3.0-pr123.2, but --version says 1.3.0-pr123.1"
        );
        let error = resolve_version(
            None,
            &[
                semver("a.tgz", "1.3.0-pr.1"),
                semver("b.crate", "1.3.0-pr.2"),
            ],
        )
        .unwrap_err()
        .to_string();
        assert!(error.ends_with("but a.tgz says 1.3.0-pr.1"), "{error}");
    }

    #[test]
    fn python_versions_are_compared_in_pep_440() {
        let version = Version::parse("1.3.0-rc.1").unwrap();
        // The comparison comes first, so a wrong file is named before the version is judged.
        let error = resolve_version(Some(&version), &[pep440("lib.whl", "1.3.0rc2")])
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("lib.whl carries version 1.3.0rc2"),
            "{error}"
        );
        // A Python file never names the version, not even a lossless `1.3.0rc1`, whose
        // identifier no impure version may use.
        let error = resolve_version(None, &[pep440("lib.whl", "1.3.0rc1")])
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("--version is required"), "{error}");
        // One of `version describe` names none, so --version is required.
        let error = resolve_version(None, &[pep440("lib.whl", "1.2.4.dev1795962612001194684")])
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("--version is required"), "{error}");
    }

    #[test]
    fn python_versions_of_a_described_commit_match_by_seconds_and_sha() {
        let sha = "0123abc".to_owned() + &"0".repeat(33);
        let version = Version::parse(&format!("1.2.4-pr123.1795962612.g{sha}")).unwrap();
        // 0x0123abc = 1194684.
        resolve_version(
            Some(&version),
            &[pep440("lib.whl", "1.2.4.dev1795962612001194684")],
        )
        .unwrap();
        let error = resolve_version(
            Some(&version),
            &[pep440("lib.whl", "1.2.4.dev1795962612001194685")],
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("which is not"), "{error}");
    }

    #[test]
    fn the_version_takes_no_identifier_of_prepare_pre() {
        for version in [
            "1.3.0-alpha.1",
            "1.3.0-beta.2",
            "1.3.0-rc.1",
            "1.3.0-rc.1.x",
        ] {
            let error = resolve_version(Some(&Version::parse(version).unwrap()), &[])
                .unwrap_err()
                .to_string();
            assert!(error.contains("which `prepare --pre` uses"), "{error}");
        }
        for version in [
            "1.3.0-dev.1",
            "1.3.0-pr123.1",
            "1.3.0-rcx.1",
            "1.3.0-preview.1",
        ] {
            resolve_version(Some(&Version::parse(version).unwrap()), &[]).unwrap();
        }
    }

    #[test]
    fn a_released_version_is_refused_by_its_tag() {
        let directory = tempfile::tempdir().unwrap();
        let repository = git2::Repository::init(directory.path()).unwrap();
        let signature = git2::Signature::now("Test", "test@example.com").unwrap();
        let tree = repository
            .find_tree(repository.index().unwrap().write_tree().unwrap())
            .unwrap();
        let commit = repository
            .commit(Some("HEAD"), &signature, &signature, "init", &tree, &[])
            .unwrap();
        repository
            .tag_lightweight(
                "v1.3.0-snapshot.1",
                &repository.find_object(commit, None).unwrap(),
                false,
            )
            .unwrap();
        let released = Version::parse("1.3.0-snapshot.1").unwrap();
        let error = refuse_release_tag(directory.path(), "v1.3.0-snapshot.1", &released)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("the release tag v1.3.0-snapshot.1 exists"),
            "{error}"
        );
        let other = Version::parse("1.3.0-snapshot.2").unwrap();
        refuse_release_tag(directory.path(), "v1.3.0-snapshot.2", &other).unwrap();
    }

    #[test]
    fn the_version_must_be_a_pre_release() {
        let error = resolve_version(Some(&Version::new(1, 3, 0)), &[])
            .unwrap_err()
            .to_string();
        assert!(error.contains("must be a pre-release"), "{error}");
        let error = resolve_version(None, &[]).unwrap_err().to_string();
        assert!(error.starts_with("--version is required"), "{error}");
    }

    #[test]
    fn variables_have_unique_keys_and_plain_values() {
        assert_eq!(
            parse_variables(&strings(&["pr=123", "branch=feature-x"])).unwrap(),
            BTreeMap::from([
                ("branch".to_owned(), "feature-x".to_owned()),
                ("pr".to_owned(), "123".to_owned())
            ])
        );
        for invalid in [
            &["pr"][..],
            &["pr="],
            &["pr={version}"],
            &["p.r=1"],
            &["pr=1", "pr=2"],
        ] {
            parse_variables(&strings(invalid)).unwrap_err();
        }
    }

    #[test]
    fn artifacts_name_a_publisher_and_an_existing_file() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("lib.tgz");
        std::fs::write(&file, b"").unwrap();
        let argument = format!("npm.lib={}", file.display());
        let artifacts = parse_artifacts(&[argument.clone(), argument]).unwrap();
        assert_eq!(artifacts["npm.lib"].len(), 2);
        for invalid in [
            format!("npm={}", file.display()),
            "npm.lib=".to_owned(),
            format!("npm.lib={}", directory.path().display()),
            format!("npm.lib={}/missing.tgz", directory.path().display()),
        ] {
            parse_artifacts(&[invalid]).unwrap_err();
        }
    }

    #[test]
    fn a_linked_artifact_keeps_the_name_it_is_given() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("0123-archive");
        std::fs::write(&target, b"wheel").unwrap();
        let link = directory.path().join("demo-1.0rc1-py3-none-any.whl");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let artifacts = parse_artifacts(&[format!("python.demo={}", link.display())]).unwrap();
        assert_eq!(artifacts["python.demo"], std::slice::from_ref(&link));
        let staged = stage(&artifacts["python.demo"]).unwrap();
        let copy = staged.directory.join("demo-1.0rc1-py3-none-any.whl");
        assert_eq!(staged.files, std::slice::from_ref(&copy));
        // The copy holds the bytes, not the link.
        assert!(!std::fs::symlink_metadata(&copy).unwrap().is_symlink());
        assert_eq!(std::fs::read(&copy).unwrap(), b"wheel");
    }

    #[test]
    fn staged_artifacts_are_read_only_copies_under_their_names() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("image.tar.gz");
        std::fs::write(&file, b"image").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        let staged = stage(std::slice::from_ref(&file)).unwrap();
        let copy = staged.directory.join("image.tar.gz");
        assert_eq!(staged.files, std::slice::from_ref(&copy));
        assert_eq!(std::fs::read(&copy).unwrap(), b"image");
        // Never executable, so an OCI image publisher reads it as an archive.
        assert_eq!(
            std::fs::metadata(&copy).unwrap().permissions().mode() & 0o777,
            0o444
        );
        stage(&[file.clone(), file]).unwrap_err();
    }
}
