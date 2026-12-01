//! `presswerk version describe`: a commit described as a version that sorts above the last release.
//!
//! Like `git describe`, but counting forward. The base is the next version that the analyzer finds
//! for the commits since the last release, at least a patch bump above the committed version. The
//! commit time and the SHA make the version unique, and both come from the commit alone, so the
//! same revision always gives the same version.

use crate::analysis::{Analyzer, Bump, CommitRange, next_version};
use crate::declaration::Purity;
use crate::evaluation::{EvaluatedReleaseDeclaration, ReleaseDeclarationEvaluator};
use crate::pep440;
use crate::prerelease::PreReleaseIdentifier;
use anyhow::{Context, Result, bail};
use git2::{Oid, Repository};
use semver::{BuildMetadata, Prerelease, Version};
use std::path::Path;

/// The label of a SemVer description when none is given.
pub const DEFAULT_LABEL: &str = "dev";

/// How a description spells the version.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    /// `<base>-<label>.<commit seconds>.g<full SHA>`.
    #[default]
    Semver,
    /// `<base>.dev<commit seconds × 10⁹ + first seven SHA hex digits>`.
    Pep440,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DescribeOptions {
    /// The SemVer pre-release label; only valid with [`Format::Semver`].
    pub label: Option<String>,
    pub format: Format,
    /// Whether to analyze the commits since the last release, or take one patch bump.
    pub analyze: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Description {
    /// The version, the only thing `describe` prints on standard output.
    pub version: String,
    /// Why the base is the minimum patch bump, when no commit requires a release.
    pub notice: Option<String>,
}

/// Describe `revision` of the repository at `repository_path` as a version.
pub fn describe(
    repository_path: impl AsRef<Path>,
    revision: &str,
    options: &DescribeOptions,
    analyzer: &dyn Analyzer,
) -> Result<Description> {
    let repository_path = repository_path.as_ref();
    // Check the options before evaluating the flake, which takes a while.
    label(options)?;
    let repository = Repository::open(repository_path).with_context(|| {
        format!(
            "could not open Git repository {}",
            repository_path.display()
        )
    })?;
    let commit = repository
        .revparse_single(revision)
        .and_then(|object| object.peel_to_commit())
        .with_context(|| format!("could not resolve revision {revision:?} to a commit"))?
        .id();
    // Tell about the missing history before Nix fails on the shallow clone.
    if options.analyze {
        refuse_shallow(&repository)?;
    }
    // A repository that only publishes with `publish --impure` describes its commits, too.
    let evaluated = ReleaseDeclarationEvaluator::new()
        .allow_shallow()
        .with_purity(Purity::Inspect)
        .evaluate(repository_path, &commit.to_string())?;
    describe_evaluated(repository_path, &evaluated, options, analyzer)
}

/// Describe the commit of `evaluated` as a version, with its declaration already evaluated.
pub fn describe_evaluated(
    repository_path: impl AsRef<Path>,
    evaluated: &EvaluatedReleaseDeclaration,
    options: &DescribeOptions,
    analyzer: &dyn Analyzer,
) -> Result<Description> {
    let repository_path = repository_path.as_ref();
    let label = label(options)?;
    let repository = Repository::open(repository_path).with_context(|| {
        format!(
            "could not open Git repository {}",
            repository_path.display()
        )
    })?;
    let seconds = commit_seconds(&repository, evaluated.commit)?;
    let (base, notice) = if options.analyze {
        analyzed_base(repository_path, &repository, evaluated, analyzer)?
    } else {
        (patch_bump(evaluated)?, None)
    };
    let sha = evaluated.commit.to_string();
    let version = match options.format {
        Format::Semver => semver(&base, label, seconds, &sha)?,
        Format::Pep440 => pep440(&base, seconds, &sha)?,
    };
    Ok(Description { version, notice })
}

/// The label of a SemVer description, a single SemVer pre-release identifier.
fn label(options: &DescribeOptions) -> Result<&str> {
    match (options.format, options.label.as_deref()) {
        (Format::Pep440, Some(_)) => {
            bail!("--label applies only to --format semver; PEP 440 has no room for a label")
        }
        (Format::Pep440, None) => Ok(""),
        (Format::Semver, label) => {
            let label = label.unwrap_or(DEFAULT_LABEL);
            if !is_identifier(label) {
                bail!(
                    "label {label:?} is no SemVer pre-release identifier: use ASCII letters, digits, and hyphens, without dots, and no leading zero in a number"
                );
            }
            if let Some(identifier) = prepared_identifier(label) {
                bail!(
                    "label {label:?} is the pre-release identifier {identifier} that `prepare --pre` uses; a described version must never take the name of a release, so choose another label"
                );
            }
            Ok(label)
        }
    }
}

/// The identifier of `prepare --pre` that `label` is, decided by the same parser as `--pre`.
fn prepared_identifier(label: &str) -> Option<PreReleaseIdentifier> {
    <PreReleaseIdentifier as clap::ValueEnum>::from_str(label, false).ok()
}

fn is_identifier(identifier: &str) -> bool {
    let numeric = identifier.bytes().all(|byte| byte.is_ascii_digit());
    !identifier.is_empty()
        && identifier
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && !(numeric && identifier.len() > 1 && identifier.starts_with('0'))
}

/// The committer time of `commit` in seconds since the epoch, which may be the epoch itself, as in
/// reproducible fixtures. The current clock never enters a description.
fn commit_seconds(repository: &Repository, commit: Oid) -> Result<u64> {
    let seconds = repository
        .find_commit(commit)
        .with_context(|| format!("could not read Git commit {commit}"))?
        .committer()
        .when()
        .seconds();
    match u64::try_from(seconds) {
        Ok(seconds) => Ok(seconds),
        Err(_) => bail!("Git commit {commit} has a committer time before the epoch: {seconds}"),
    }
}

/// The committed version plus one patch.
fn patch_bump(evaluated: &EvaluatedReleaseDeclaration) -> Result<Version> {
    let declaration = &evaluated.declaration;
    Ok(next_version(
        Some(&declaration.version),
        Bump::Patch,
        declaration.stable,
    )?)
}

/// The next version the analyzer finds for the commits since the last release, at least a patch
/// bump.
fn analyzed_base(
    repository_path: &Path,
    repository: &Repository,
    evaluated: &EvaluatedReleaseDeclaration,
    analyzer: &dyn Analyzer,
) -> Result<(Version, Option<String>)> {
    let declaration = &evaluated.declaration;
    let target = evaluated.commit;
    refuse_shallow(repository)?;
    // The implicit 0.0.0 baseline is never released: every commit counts.
    let (range, since) = if declaration.version == Version::new(0, 0, 0) {
        (
            CommitRange::initial(repository_path, target.to_string())?,
            None,
        )
    } else {
        let tag = declaration.tag.render(&declaration.version)?;
        let released = match repository.find_reference(&format!("refs/tags/{tag}")) {
            Ok(reference) => reference
                .peel_to_commit()
                .with_context(|| format!("Git tag {tag} does not resolve to a commit"))?
                .id(),
            Err(error) if error.code() == git2::ErrorCode::NotFound => bail!(
                "release tag {tag} of the committed version {} is missing; fetch the tags with `git fetch --tags`, or {HINT}",
                declaration.version
            ),
            Err(error) => {
                return Err(error).with_context(|| format!("could not read Git tag {tag}"));
            }
        };
        if released != target
            && !repository
                .graph_descendant_of(target, released)
                .context("could not check the release tag's ancestry")?
        {
            bail!(
                "release tag {tag} at {} is no ancestor of {target}",
                short(&released.to_string())
            );
        }
        (
            CommitRange::between(repository_path, released.to_string(), target.to_string())?,
            Some(tag),
        )
    };
    let analysis = analyzer.analyze(&range, &declaration.analyzer, &declaration.tag)?;
    // `next_version` counts from the core of a pre-release, so the base always lies above it.
    if let Some(base) = analysis.next_version(Some(&declaration.version), declaration.stable)? {
        return Ok((base, None));
    }
    let notice = match since {
        Some(tag) => {
            format!("no commit since {tag} requires a release; using the minimum patch bump")
        }
        None => format!(
            "no commit up to {} requires a release; using the minimum patch bump",
            short(&target.to_string())
        ),
    };
    Ok((patch_bump(evaluated)?, Some(notice)))
}

/// The PEP 440 spelling of a SemVer description, `<base>-<label>.<seconds>.g<sha>`, as
/// `describe --format pep440` gives it for the same commit; `None` if `version` has another form.
///
/// The SHA has 40 or 64 lowercase hex digits, and the version has no build metadata.
pub fn pep440_spelling(version: &Version) -> Option<String> {
    if version.build != BuildMetadata::EMPTY {
        return None;
    }
    let mut identifiers = version.pre.as_str().split('.');
    let (Some(label), Some(seconds), Some(sha), None) = (
        identifiers.next(),
        identifiers.next(),
        identifiers.next(),
        identifiers.next(),
    ) else {
        return None;
    };
    let sha = sha.strip_prefix('g')?;
    let hex = sha
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if !is_identifier(label)
        || prepared_identifier(label).is_some()
        || !matches!(sha.len(), 40 | 64)
        || !hex
    {
        return None;
    }
    if seconds.is_empty() || !seconds.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let seconds: u64 = seconds.parse().ok()?;
    let base = Version::new(version.major, version.minor, version.patch);
    pep440(&base, seconds, sha).ok()
}

const HINT: &str = "--no-analyze takes the committed version plus one patch without history";

/// Analysis needs the full history, which a shallow clone cuts off.
fn refuse_shallow(repository: &Repository) -> Result<()> {
    if repository.is_shallow() {
        bail!(
            "describing a version needs the full history and tags, but the repository is a shallow clone; fetch them with `git fetch --unshallow --tags`, or {HINT}"
        );
    }
    Ok(())
}

fn semver(base: &Version, label: &str, seconds: u64, sha: &str) -> Result<String> {
    let pre = Prerelease::new(&format!("{label}.{seconds}.g{sha}"))
        .context("could not build the SemVer pre-release")?;
    Ok(Version {
        pre,
        build: BuildMetadata::EMPTY,
        ..base.clone()
    }
    .to_string())
}

/// `<base>.devN` with N the commit seconds × 10⁹ plus the first seven SHA hex digits, which stay
/// below 10⁹, so N grows with the commit time and the SHA tells commits of one second apart.
fn pep440(base: &Version, seconds: u64, sha: &str) -> Result<String> {
    let prefix = sha
        .get(..7)
        .and_then(|prefix| u64::from_str_radix(prefix, 16).ok())
        .with_context(|| format!("commit {sha:?} has no hexadecimal SHA"))?;
    let dev = seconds
        .checked_mul(1_000_000_000)
        .and_then(|dev| dev.checked_add(prefix))
        .with_context(|| {
            format!("commit time {seconds} is too large for a PEP 440 development number")
        })?;
    // The base is always a release without pre-release or build metadata, so its core is its
    // PEP 440 spelling; `normalize` validates the result.
    let (major, minor, patch) = (base.major, base.minor, base.patch);
    Ok(pep440::normalize(&format!(
        "{major}.{minor}.{patch}.dev{dev}"
    ))?)
}

fn short(commit: &str) -> &str {
    &commit[..commit.len().min(7)]
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "0123abc456def7890123abc456def7890123abcd";

    #[test]
    fn spells_semver_with_label_time_and_full_sha() {
        assert_eq!(
            semver(&Version::new(1, 3, 0), "pr123", 1_795_962_612, SHA).unwrap(),
            format!("1.3.0-pr123.1795962612.g{SHA}")
        );
    }

    #[test]
    fn spells_pep440_with_time_and_sha_prefix() {
        // 0x0123abc = 1_194_684.
        assert_eq!(
            pep440(&Version::new(1, 3, 0), 1_795_962_612, SHA).unwrap(),
            "1.3.0.dev1795962612001194684"
        );
    }

    #[test]
    fn pep440_refuses_an_overflowing_development_number() {
        let error = pep440(&Version::new(1, 3, 0), u64::MAX / 1_000_000_000 + 1, SHA)
            .unwrap_err()
            .to_string();
        assert!(error.contains("too large"), "{error}");
        // The largest time that still fits.
        assert!(pep440(&Version::new(1, 3, 0), u64::MAX / 1_000_000_000 - 1, SHA).is_ok());
    }

    #[test]
    fn pep440_sorts_by_time_then_sha() {
        let parse = |version: &str| version.parse::<uv_pep440::Version>().unwrap();
        let earlier = pep440(
            &Version::new(1, 3, 0),
            1_795_962_612,
            "f".repeat(40).as_str(),
        );
        let later = pep440(
            &Version::new(1, 3, 0),
            1_795_962_613,
            "0".repeat(40).as_str(),
        );
        assert!(parse(&earlier.unwrap()) < parse(&later.unwrap()));
        assert!(
            parse("1.2.9") < parse(&pep440(&Version::new(1, 3, 0), 1, SHA).unwrap())
                && parse(&pep440(&Version::new(1, 3, 0), 1, SHA).unwrap()) < parse("1.3.0")
        );
    }

    #[test]
    fn accepts_only_single_semver_identifiers_as_labels() {
        for valid in ["dev", "pr123", "feature-x", "0", "42"] {
            assert!(is_identifier(valid), "{valid}");
        }
        for invalid in ["", "a.b", "pr_1", "01", "ä", "pr+1"] {
            assert!(!is_identifier(invalid), "{invalid}");
        }
    }

    #[test]
    fn spells_a_semver_description_in_pep440() {
        let base = Version::new(1, 3, 0);
        let semver = Version::parse(&semver(&base, "pr123", 1_795_962_612, SHA).unwrap()).unwrap();
        assert_eq!(
            pep440_spelling(&semver).as_deref(),
            Some(pep440(&base, 1_795_962_612, SHA).unwrap().as_str())
        );
        let sha256 = "a".repeat(64);
        let long = Version::parse(&format!("1.3.0-dev.1.g{sha256}")).unwrap();
        assert_eq!(
            pep440_spelling(&long).as_deref(),
            Some("1.3.0.dev1178956970")
        );
        // The epoch is a valid committer time.
        let epoch = Version::parse(&super::semver(&base, "dev", 0, SHA).unwrap()).unwrap();
        assert_eq!(epoch.to_string(), format!("1.3.0-dev.0.g{SHA}"));
        assert_eq!(pep440_spelling(&epoch).as_deref(), Some("1.3.0.dev1194684"));
    }

    #[test]
    fn spells_no_other_semver_form_in_pep440() {
        for version in [
            "1.3.0".to_owned(),
            "1.3.0-rc.1".to_owned(),
            format!("1.3.0-dev.1795962612.{SHA}"),
            format!("1.3.0-dev.1795962612.g{}", &SHA[..39]),
            format!("1.3.0-dev.1795962612.g{}", SHA.to_uppercase()),
            format!("1.3.0-dev.x1.g{SHA}"),
            format!("1.3.0-dev.1795962612.g{SHA}.extra"),
            format!("1.3.0-dev.1795962612.g{SHA}+build"),
            format!("1.3.0-dev.99999999999999999999.g{SHA}"),
        ] {
            let version = Version::parse(&version).unwrap();
            assert_eq!(pep440_spelling(&version), None, "{version}");
        }
    }

    #[test]
    fn refuses_the_identifiers_of_prepare_pre_as_labels() {
        for identifier in [
            PreReleaseIdentifier::Alpha,
            PreReleaseIdentifier::Beta,
            PreReleaseIdentifier::Rc,
        ] {
            let options = DescribeOptions {
                label: Some(identifier.as_str().into()),
                format: Format::Semver,
                analyze: true,
            };
            let error = label(&options).unwrap_err().to_string();
            assert!(error.contains("prepare --pre"), "{error}");
            let version = Version::parse(&format!("1.3.0-{identifier}.1795962612.g{SHA}")).unwrap();
            assert_eq!(pep440_spelling(&version), None, "{identifier}");
        }
        // Only the exact identifiers, as `--pre` parses them.
        for other in ["RC", "rc1", "release", "pre", "dev"] {
            assert!(prepared_identifier(other).is_none(), "{other}");
        }
    }

    #[test]
    fn refuses_a_label_for_pep440() {
        let options = DescribeOptions {
            label: Some("pr1".into()),
            format: Format::Pep440,
            analyze: true,
        };
        assert!(label(&options).unwrap_err().to_string().contains("--label"));
    }
}
