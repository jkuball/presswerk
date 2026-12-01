//! Pre-release series such as `1.4.0-rc.1`: which version `prepare --pre` produces, and which
//! version `prepare` without it promotes a series to.

use crate::analysis::{Bump, next_version};
use anyhow::{Result, bail};
use clap::ValueEnum;
use semver::{Prerelease, Version};
use std::fmt;

/// The identifier of a pre-release, in the order a series may move through them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum PreReleaseIdentifier {
    Alpha,
    Beta,
    Rc,
}

impl PreReleaseIdentifier {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Alpha => "alpha",
            Self::Beta => "beta",
            Self::Rc => "rc",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "alpha" => Some(Self::Alpha),
            "beta" => Some(Self::Beta),
            "rc" => Some(Self::Rc),
            _ => None,
        }
    }
}

impl fmt::Display for PreReleaseIdentifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The identifier and number of a pre-release version such as `1.4.0-rc.2`, or `None` if its
/// pre-release part is not one that Presswerk continues.
#[must_use]
pub fn pre_release_of(version: &Version) -> Option<(PreReleaseIdentifier, u64)> {
    let (identifier, number) = version.pre.as_str().split_once('.')?;
    let identifier = PreReleaseIdentifier::parse(identifier)?;
    // SemVer rejects leading zeros in numbers; a series starts at 1.
    let number: u64 = number.parse().ok().filter(|number| *number > 0)?;
    Some((identifier, number))
}

/// The next version of a release, or `None` if nothing is to be released.
///
/// - `current` is the committed version, a pre-release while a series is in progress.
/// - `final_base` is the last final release below a series, or `current` if it is final.
/// - `series_bump` is the highest bump of the commits since `final_base`.
/// - `bump_since_previous` is the highest bump of the commits since the previous release.
/// - `pre` is the identifier of `--pre`, or `None` for a final release.
///
/// The analysis decides the version core, and the call decides whether it is a pre-release. In a
/// series, the core is the higher of the series' target and what the analysis requires from the
/// final base. A new pre-release of an unchanged target needs a release-worthy commit since the
/// previous release; promoting the series to a final release or to a later identifier does not.
pub fn next_release_version(
    current: &Version,
    final_base: Option<&Version>,
    series_bump: Option<Bump>,
    bump_since_previous: Option<Bump>,
    stable: bool,
    pre: Option<PreReleaseIdentifier>,
) -> Result<Option<Version>> {
    let required = series_bump
        .map(|bump| next_version(final_base, bump, stable))
        .transpose()?;
    if current.pre.is_empty() {
        return Ok(required.map(|core| with_pre(core, pre.map(|pre| (pre, 1)))));
    }

    let target = Version::new(current.major, current.minor, current.patch);
    let core = required
        .filter(|required| *required > target)
        .unwrap_or(target.clone());
    let Some(pre) = pre else {
        return Ok(Some(core));
    };
    let Some((current_pre, number)) = pre_release_of(current) else {
        bail!(
            "version {current} is not a pre-release that `--pre` continues; expected one such as {target}-rc.1"
        );
    };
    if pre < current_pre {
        bail!(
            "--pre {pre} would go back from {current}; a series moves only forward from alpha to beta to rc"
        );
    }
    if core != target || pre > current_pre {
        return Ok(Some(with_pre(core, Some((pre, 1)))));
    }
    if bump_since_previous.is_none() {
        return Ok(None);
    }
    let Some(number) = number.checked_add(1) else {
        bail!("pre-release number of {current} overflowed");
    };
    Ok(Some(with_pre(core, Some((pre, number)))))
}

fn with_pre(mut core: Version, pre: Option<(PreReleaseIdentifier, u64)>) -> Version {
    if let Some((identifier, number)) = pre {
        core.pre = Prerelease::new(&format!("{identifier}.{number}"))
            .expect("an identifier and a number form a valid pre-release");
    }
    core
}

#[cfg(test)]
mod tests {
    use super::*;
    use PreReleaseIdentifier::{Alpha, Beta, Rc};

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn next(
        current: &str,
        final_base: Option<&str>,
        series_bump: Option<Bump>,
        bump_since_previous: Option<Bump>,
        pre: Option<PreReleaseIdentifier>,
    ) -> Result<Option<String>> {
        let current = version(current);
        let final_base = final_base.map(version);
        next_release_version(
            &current,
            final_base.as_ref(),
            series_bump,
            bump_since_previous,
            true,
            pre,
        )
        .map(|version| version.map(|version| version.to_string()))
    }

    #[test]
    fn follows_the_release_model_table() {
        let cases = [
            // `prepare --pre rc`, minor: 1.3.0 -> 1.4.0-rc.1
            (
                "1.3.0",
                "1.3.0",
                Bump::Minor,
                Bump::Minor,
                Some(Rc),
                "1.4.0-rc.1",
            ),
            // `prepare --pre rc`, patch: 1.4.0-rc.1 -> 1.4.0-rc.2
            (
                "1.4.0-rc.1",
                "1.3.0",
                Bump::Minor,
                Bump::Patch,
                Some(Rc),
                "1.4.0-rc.2",
            ),
            // `prepare --pre rc`, major: 1.4.0-rc.2 -> 2.0.0-rc.1
            (
                "1.4.0-rc.2",
                "1.3.0",
                Bump::Major,
                Bump::Major,
                Some(Rc),
                "2.0.0-rc.1",
            ),
            // `prepare`, up to minor since 1.3.0: 1.4.0-rc.2 -> 1.4.0
            (
                "1.4.0-rc.2",
                "1.3.0",
                Bump::Minor,
                Bump::Patch,
                None,
                "1.4.0",
            ),
            // `prepare`, major since 1.3.0: 1.4.0-rc.2 -> 2.0.0
            (
                "1.4.0-rc.2",
                "1.3.0",
                Bump::Major,
                Bump::Major,
                None,
                "2.0.0",
            ),
        ];
        for (current, base, series, since, pre, expected) in cases {
            assert_eq!(
                next(current, Some(base), Some(series), Some(since), pre).unwrap(),
                Some(expected.to_owned()),
                "{current} with {pre:?}"
            );
        }
    }

    #[test]
    fn keeps_the_series_target_when_the_analysis_requires_less() {
        // A fix after 1.4.0-rc.1 only requires 1.3.1 from the final base.
        assert_eq!(
            next(
                "1.4.0-rc.1",
                Some("1.3.0"),
                Some(Bump::Patch),
                Some(Bump::Patch),
                Some(Rc)
            )
            .unwrap(),
            Some("1.4.0-rc.2".to_owned())
        );
    }

    #[test]
    fn promotes_a_series_without_new_commits() {
        assert_eq!(
            next("1.4.0-rc.2", Some("1.3.0"), Some(Bump::Minor), None, None).unwrap(),
            Some("1.4.0".to_owned())
        );
        assert_eq!(
            next("1.4.0-rc.2", Some("1.3.0"), None, None, None).unwrap(),
            Some("1.4.0".to_owned())
        );
    }

    #[test]
    fn prepares_no_pre_release_without_a_release_worthy_commit_since_the_previous_one() {
        assert_eq!(
            next(
                "1.4.0-rc.1",
                Some("1.3.0"),
                Some(Bump::Minor),
                None,
                Some(Rc)
            )
            .unwrap(),
            None
        );
        assert_eq!(
            next("1.3.0", Some("1.3.0"), None, None, Some(Rc)).unwrap(),
            None
        );
    }

    #[test]
    fn switches_identifiers_only_forward() {
        assert_eq!(
            next(
                "1.4.0-alpha.3",
                Some("1.3.0"),
                Some(Bump::Minor),
                None,
                Some(Beta)
            )
            .unwrap(),
            Some("1.4.0-beta.1".to_owned())
        );
        assert_eq!(
            next(
                "1.4.0-beta.2",
                Some("1.3.0"),
                Some(Bump::Minor),
                Some(Bump::Patch),
                Some(Rc)
            )
            .unwrap(),
            Some("1.4.0-rc.1".to_owned())
        );
        for (current, pre) in [
            ("1.4.0-rc.1", Alpha),
            ("1.4.0-rc.1", Beta),
            ("1.4.0-beta.1", Alpha),
        ] {
            let error = next(
                current,
                Some("1.3.0"),
                Some(Bump::Major),
                Some(Bump::Major),
                Some(pre),
            )
            .unwrap_err();
            assert!(
                error.to_string().contains("would go back"),
                "{current} with {pre}: {error}"
            );
        }
    }

    #[test]
    fn starts_a_series_of_any_identifier() {
        for (pre, expected) in [(Alpha, "1.4.0-alpha.1"), (Beta, "1.4.0-beta.1")] {
            assert_eq!(
                next(
                    "1.3.0",
                    Some("1.3.0"),
                    Some(Bump::Minor),
                    Some(Bump::Minor),
                    Some(pre)
                )
                .unwrap(),
                Some(expected.to_owned())
            );
        }
    }

    #[test]
    fn starts_the_first_release_as_a_pre_release() {
        assert_eq!(
            next(
                "0.0.0",
                None,
                Some(Bump::Minor),
                Some(Bump::Minor),
                Some(Rc)
            )
            .unwrap(),
            Some("0.1.0-rc.1".to_owned())
        );
    }

    #[test]
    fn refuses_to_continue_an_unknown_pre_release() {
        for current in ["1.4.0-dev", "1.4.0-preview.1", "1.4.0-rc.1.2", "1.4.0-rc.0"] {
            let error = next(
                current,
                Some("1.3.0"),
                Some(Bump::Minor),
                Some(Bump::Patch),
                Some(Rc),
            )
            .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("not a pre-release that `--pre` continues"),
                "{current}: {error}"
            );
        }
        // Without `--pre`, any pre-release is promoted to its final version.
        assert_eq!(
            next("1.4.0-dev", Some("1.3.0"), Some(Bump::Minor), None, None).unwrap(),
            Some("1.4.0".to_owned())
        );
    }

    #[test]
    fn recognizes_the_pre_releases_it_continues() {
        assert_eq!(pre_release_of(&version("1.4.0-rc.12")), Some((Rc, 12)));
        assert_eq!(pre_release_of(&version("1.4.0-alpha.1")), Some((Alpha, 1)));
        assert_eq!(pre_release_of(&version("1.4.0")), None);
        assert_eq!(pre_release_of(&version("1.4.0-RC.1")), None);
    }
}
