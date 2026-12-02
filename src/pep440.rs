//! The PEP 440 spelling of SemVer versions, for Python version files and the Python publisher.
//!
//! There is no general conversion from SemVer to PEP 440, only from known forms. A release keeps
//! its spelling, and a pre-release of exactly one known identifier and one number is spelled by a
//! built-in table, and Presswerk's own form of `version describe` gets its development release.
//! Anything else fails, and so does build metadata, which would become a local
//! version that PyPI refuses.

use semver::{BuildMetadata, Prerelease, Version};
use std::error::Error;
use std::fmt;
use std::str::FromStr;

/// The PEP 440 spelling of `version`.
///
/// Releases stay as they are: `1.2.3`. Pre-releases of the exact forms `alpha.N`, `beta.N`, and
/// `rc.N` become `1.2.3aN`, `1.2.3bN`, and `1.2.3rcN`. Every other pre-release, including other
/// spellings such as `a.N` or `c.N`, and any build metadata is an error, so that two SemVer
/// versions never share one PEP 440 version.
///
/// The one exception is Presswerk's own form of `version describe`,
/// `1.2.3-<label>.<seconds>.g<sha>`, which becomes `1.2.3.dev<N>` as `describe --format pep440`
/// spells the same commit. PEP 440 has no room for the label, so descriptions of one commit with
/// different labels share their PEP 440 version.
pub fn to_pep440(version: &Version) -> Result<String, Pep440Error> {
    if version.build != BuildMetadata::EMPTY {
        return Err(Pep440Error::BuildMetadata(version.clone()));
    }
    if let Some(description) = crate::describe::pep440_spelling(version) {
        return Ok(description);
    }
    let release = format!("{}.{}.{}", version.major, version.minor, version.patch);
    if version.pre == Prerelease::EMPTY {
        return Ok(release);
    }
    let unsupported = || Pep440Error::UnsupportedPrerelease(version.clone());
    let (identifier, number) = version
        .pre
        .as_str()
        .split_once('.')
        .ok_or_else(unsupported)?;
    let kind = match identifier {
        "alpha" => "a",
        "beta" => "b",
        "rc" => "rc",
        _ => return Err(unsupported()),
    };
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(unsupported());
    }
    let number: u64 = number.parse().map_err(|_| unsupported())?;
    Ok(format!("{release}{kind}{number}"))
}

/// The normalized form of the PEP 440 version `version`, validated with `uv-pep440`.
///
/// A local version (`+…`) is an error, because PyPI refuses it.
pub fn normalize(version: &str) -> Result<String, Pep440Error> {
    let parsed = parse(version)?;
    Ok(parsed.to_string())
}

/// Whether the PEP 440 version `pep440` is the same version as the SemVer version `version`,
/// by PEP 440 comparison, so that `1.2.3rc1`, `1.2.3-rc.1`, and `1.2.3.0rc1` all equal SemVer
/// `1.2.3-rc.1`. It is `false` when either side is invalid or `version` has no PEP 440 spelling.
pub fn same_version(pep440: &str, version: &Version) -> bool {
    let Ok(spelled) = to_pep440(version) else {
        return false;
    };
    match (parse(pep440), parse(&spelled)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// The SemVer version that a version file spelled in PEP 440 carries.
///
/// The file must hold the normalized spelling that [`to_pep440`] writes: a release of exactly
/// three numbers, optionally followed by `aN`, `bN`, or `rcN`, which read back as `alpha.N`,
/// `beta.N`, and `rc.N`. Anything else, such as an epoch, a post or dev release, or a spelling
/// that PEP 440 normalizes, is an error.
pub fn from_pep440(version: &str) -> Result<Version, Pep440Error> {
    let parsed = parse(version)?;
    let unreadable = || Pep440Error::Unreadable(version.to_owned());
    if parsed.to_string() != version
        || parsed.epoch() != 0
        || parsed.post().is_some()
        || parsed.dev().is_some()
    {
        return Err(unreadable());
    }
    let &[major, minor, patch] = &*parsed.release() else {
        return Err(unreadable());
    };
    let mut semver = Version::new(major, minor, patch);
    if let Some(pre) = parsed.pre() {
        let identifier = match pre.kind {
            uv_pep440::PrereleaseKind::Alpha => "alpha",
            uv_pep440::PrereleaseKind::Beta => "beta",
            uv_pep440::PrereleaseKind::Rc => "rc",
        };
        semver.pre =
            Prerelease::new(&format!("{identifier}.{}", pre.number)).map_err(|_| unreadable())?;
    }
    Ok(semver)
}

fn parse(version: &str) -> Result<uv_pep440::Version, Pep440Error> {
    let parsed = uv_pep440::Version::from_str(version).map_err(|source| Pep440Error::Invalid {
        version: version.to_owned(),
        message: source.to_string(),
    })?;
    if parsed.is_local() {
        return Err(Pep440Error::Local(version.to_owned()));
    }
    Ok(parsed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pep440Error {
    /// A pre-release outside the built-in table.
    UnsupportedPrerelease(Version),
    /// SemVer build metadata, which would become a local version.
    BuildMetadata(Version),
    /// A string that is no PEP 440 version.
    Invalid { version: String, message: String },
    /// A PEP 440 local version.
    Local(String),
    /// A valid PEP 440 version that is not the normalized spelling of a SemVer version.
    Unreadable(String),
}

impl fmt::Display for Pep440Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPrerelease(version) => write!(
                formatter,
                "version {version} has no PEP 440 spelling; only pre-releases of the forms \
                 alpha.N, beta.N, and rc.N have one"
            ),
            Self::BuildMetadata(version) => write!(
                formatter,
                "version {version} has build metadata, which PEP 440 can only spell as a local \
                 version that package indexes refuse"
            ),
            Self::Invalid { version, message } => {
                write!(formatter, "{version:?} is no PEP 440 version: {message}")
            }
            Self::Local(version) => write!(
                formatter,
                "{version:?} is a PEP 440 local version, which package indexes refuse"
            ),
            Self::Unreadable(version) => write!(
                formatter,
                "PEP 440 version {version:?} does not read as a SemVer version; expected the \
                 normalized form of X.Y.Z, X.Y.ZaN, X.Y.ZbN, or X.Y.ZrcN"
            ),
        }
    }
}

impl Error for Pep440Error {}

#[cfg(test)]
mod tests {
    use super::*;

    fn semver(version: &str) -> Version {
        Version::parse(version).unwrap()
    }

    #[test]
    fn releases_keep_their_spelling() {
        assert_eq!(to_pep440(&semver("1.2.3")).unwrap(), "1.2.3");
    }

    #[test]
    fn known_prereleases_follow_the_table() {
        for (version, expected) in [
            ("1.2.3-alpha.1", "1.2.3a1"),
            ("1.2.3-beta.0", "1.2.3b0"),
            ("1.2.3-beta.10", "1.2.3b10"),
            ("1.2.3-rc.1", "1.2.3rc1"),
        ] {
            assert_eq!(to_pep440(&semver(version)).unwrap(), expected, "{version}");
        }
    }

    const SHA: &str = "0123abc456def7890123abc456def7890123abcd";

    #[test]
    fn descriptions_become_development_releases() {
        // 0x0123abc = 1_194_684.
        for label in ["dev", "pr123", "release-candidate"] {
            let version = semver(&format!("1.3.0-{label}.1795962612.g{SHA}"));
            assert_eq!(
                to_pep440(&version).unwrap(),
                "1.3.0.dev1795962612001194684",
                "{label}"
            );
        }
    }

    #[test]
    fn descriptions_match_their_pep440_spelling() {
        let version = semver(&format!("1.3.0-pr123.1795962612.g{SHA}"));
        assert!(same_version("1.3.0.dev1795962612001194684", &version));
        assert!(same_version("1.3.0.0.dev1795962612001194684", &version));
        assert!(!same_version("1.3.0.dev1795962612001194685", &version));
        assert!(!same_version("1.3.0", &version));
        let epoch = semver(&format!("1.3.0-dev.0.g{SHA}"));
        assert_eq!(to_pep440(&epoch).unwrap(), "1.3.0.dev1194684");
        assert!(same_version("1.3.0.dev1194684", &epoch));
    }

    #[test]
    fn near_descriptions_fail() {
        for version in [
            format!("1.3.0-dev.1795962612.{SHA}"),
            format!("1.3.0-dev.1795962612.g{}", &SHA[..39]),
            format!("1.3.0-dev.1795962612.g{SHA}.1"),
            // `prepare --pre` owns these identifiers, so they never name a description.
            format!("1.3.0-rc.1795962612.g{SHA}"),
            format!("1.3.0-alpha.1795962612.g{SHA}"),
            format!("1.3.0-dev.99999999999999999999.g{SHA}"),
        ] {
            let version = semver(&version);
            assert_eq!(
                to_pep440(&version),
                Err(Pep440Error::UnsupportedPrerelease(version.clone())),
                "{version}"
            );
        }
        let version = semver(&format!("1.3.0-dev.1795962612.g{SHA}+build"));
        assert_eq!(
            to_pep440(&version),
            Err(Pep440Error::BuildMetadata(version.clone()))
        );
    }

    #[test]
    fn other_prereleases_fail() {
        for version in [
            "1.2.3-rc",
            "1.2.3-a.1",
            "1.2.3-b.1",
            "1.2.3-c.1",
            "1.2.3-pre.1",
            "1.2.3-preview.1",
            "1.2.3-rc.1.2",
            "1.2.3-rc.x",
            "1.2.3-dev.1",
            "1.2.3-RC.1",
            "1.2.3-pr123.1",
            "1.2.3-0.1",
        ] {
            assert_eq!(
                to_pep440(&semver(version)),
                Err(Pep440Error::UnsupportedPrerelease(semver(version))),
                "{version}"
            );
        }
    }

    #[test]
    fn build_metadata_fails() {
        assert!(matches!(
            to_pep440(&semver("1.2.3+abc")),
            Err(Pep440Error::BuildMetadata(_))
        ));
    }

    #[test]
    fn normalize_validates() {
        assert_eq!(normalize("1.2.3-RC.1").unwrap(), "1.2.3rc1");
        assert_eq!(normalize("1.2.3.dev42").unwrap(), "1.2.3.dev42");
        assert!(matches!(
            normalize("1.2.3+local"),
            Err(Pep440Error::Local(_))
        ));
        assert!(matches!(normalize("one"), Err(Pep440Error::Invalid { .. })));
    }

    #[test]
    fn from_pep440_reads_the_written_spelling() {
        for (pep440, expected) in [
            ("1.2.3", "1.2.3"),
            ("1.2.3a1", "1.2.3-alpha.1"),
            ("1.2.3b0", "1.2.3-beta.0"),
            ("1.2.3rc12", "1.2.3-rc.12"),
        ] {
            assert_eq!(from_pep440(pep440).unwrap(), semver(expected), "{pep440}");
        }
        for (pep440, error) in [
            ("1.2.3-rc.1", Pep440Error::Unreadable("1.2.3-rc.1".into())),
            ("1.2", Pep440Error::Unreadable("1.2".into())),
            ("1.2.3.4", Pep440Error::Unreadable("1.2.3.4".into())),
            ("1!1.2.3", Pep440Error::Unreadable("1!1.2.3".into())),
            ("1.2.3.post1", Pep440Error::Unreadable("1.2.3.post1".into())),
            ("1.2.3.dev1", Pep440Error::Unreadable("1.2.3.dev1".into())),
            ("1.2.3+local", Pep440Error::Local("1.2.3+local".into())),
        ] {
            assert_eq!(from_pep440(pep440), Err(error), "{pep440}");
        }
    }

    #[test]
    fn same_version_compares_by_pep440() {
        assert!(same_version("1.2.3rc1", &semver("1.2.3-rc.1")));
        assert!(same_version("1.2.3-rc.1", &semver("1.2.3-rc.1")));
        assert!(same_version("1.2.3", &semver("1.2.3")));
        assert!(!same_version("1.2.3rc2", &semver("1.2.3-rc.1")));
        assert!(!same_version("1.2.3", &semver("1.2.3-rc.1")));
        assert!(!same_version("1.2.3.dev1", &semver("1.2.3-dev.1")));
        assert!(!same_version("1.2.3+local", &semver("1.2.3")));
    }
}
