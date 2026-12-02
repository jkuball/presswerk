---
title: Release model
description: The commits and remote state that make a Presswerk release exact, retryable, and conflict-safe.
---

Presswerk gives a few ordinary Git objects precise roles. The rules for them are strict for one
reason: a version, its notes, its tag, and its published release must all come from the same commit.

The examples use [Gitmoji commit subjects](/reference/analyzers/gitmoji/). [Conventional
Commits](/reference/analyzers/conventional-commits/) provide the same release levels and behavior
with different subject syntax.

## Terms

- An **ordinary commit** is any commit that does not change the declared version. Your changes are
  ordinary commits.
- A **release commit** changes the declared version compared with its first parent. Create it with
  `prepare`, which also writes every version file and the matching section in the changelog. A
  release commit written by hand must get all of that right itself.
- The **master record** of a release is the flake at its release commit: the committed version,
  `flake.lock`, release declaration, and frozen notes. Uncommitted changes are never part of it.
- A **pressing** is published state made from the master record. Today that is the annotated Git tag
  and one or more GitHub Releases.
- A **candidate** is a release commit that is being checked or published, identified by its full
  commit SHA and version. A branch name is never a candidate, because it can move.
- A **pending release** is a release commit without its tag.

## Lifecycle of a release commit

```mermaid A release commit starts pending; publishing makes it published, and publishing again keeps it published. A broken one is reverted instead.
stateDiagram-v2
  direction LR
  [*] --> Pending: prepare
  Pending --> Published: publish
  Pending --> Reverted: revert
  Published --> Published: publish again
  Reverted --> [*]
```

- **prepare** creates the release commit on top of the ordinary commits since the previous release.
  Until it is tagged, it is a pending release.
- **publish** tags the candidate and creates its pressings, ideally once your checks passed on it.
  From then on, the version is taken.
- **publish again** compares the pressings with the commit. Matching state is kept, missing state is
  created, and conflicting state fails the run. A retry never creates a second release.
- **revert** is the way out for a candidate whose contents fail its checks. It restores the previous
  version, so a fix can follow and `prepare` can create a fresh candidate, even with the same
  version, because no tag points to the broken one. See
  [Recovery](../recovery/#candidate-checks-fail).

Presswerk cannot tell whether the checks of a pending release are still running or have failed. It
reports the pending commit and refuses to prepare another release until the pending one is published
or reverted. On the pending release commit itself, `prepare` has nothing to do and succeeds. `plan`
treats the pending release as the previous one and shows what would follow it.

## The strict boundary

- One version belongs to exactly one release commit.
- Later commits never inherit a release, even though they contain the same version.
- A tag reserves its version and is never moved.

Together these rules mean a fix on top of a pending release cannot be published in its place:

```mermaid A fixup on top of an untagged release commit carries the pending version but is not a candidate; only the release commit can publish 0.3.0.
gitGraph
  commit id: "🔖 0.2.2" tag: "v0.2.2"
  commit id: "✨ feature"
  commit id: "🔖 0.3.0 (pending)"
  commit id: "🐛 fixup"
```

The release commit `🔖 0.3.0` has no tag yet. The fixup on top still contains version `0.3.0`, but
it did not change it, so it is not a release commit: `publish` on the fixup fails instead of
publishing `0.3.0`, and `prepare` refuses to start another release. Only `🔖 0.3.0` can publish
`0.3.0`. Retry it if its checks did not show a problem in its contents, or
[revert it](../recovery/#candidate-checks-fail).

## What publish checks

For a new release, `publish` validates that:

- the version is a valid SemVer successor of its parent;
- the bump is at least what commit analysis requires;
- the changelog contains the frozen section for that version;
- the previous release is complete;
- the candidate's tag is missing rather than conflicting.

On every run, new release or retry, `publish` also fetches every artifact it publishes from the
local store or a substituter before it writes anything. It never builds one: an artifact is
published exactly as CI built it for the candidate, and a missing one stops the run before the tag.

If the tag already exists and matches, `publish` treats the run as a retry. It does not apply newer
analysis rules to the old release, but it still checks the candidate, its predecessor, and the
remote state.

## Versions

Presswerk follows SemVer. A fresh repository starts from an implicit `0.0.0` baseline, committed as
`0.0.0` and without a tag. For projects that already have a version, see
[Adopt an existing project](../adoption/).

Moving to `1.0.0` is explicit. Set [`stable = true`](/reference/options/#stable) in a commit that
declares the public API stable and selects the `major` level, such as `💥 Declare the API stable` with
Gitmoji or `feat!: declare the API stable` with Conventional Commits. That commit then prepares
`1.0.0`; without the setting, breaking changes on `0.x` continue to advance the minor component. The
setting can stay or be removed afterward. Which level a commit selects, and how levels map to
versions, is described under [Version levels](/reference/analyzers/#version-levels).

How publication proceeds step by step, and what it does with existing releases, is described in the
[GitHub Release publisher](/reference/publishers/github-release/#behavior) reference.

## Pre-releases

Pre-releases such as `1.4.0-rc.1` are ordinary releases on the release branch. They get release
commits, tags, and publication like any other version, and revert, republishing, and the tag as
lock work unchanged.

How `prepare` is called decides whether the result is a pre-release; commit analysis still decides
which number is bumped. `prepare --pre <id>` prepares a pre-release, and `prepare` without `--pre`
promotes a series to its final release:

| Call | Analysis | Result |
| --- | --- | --- |
| `prepare --pre rc` | minor | `1.3.0` → `1.4.0-rc.1` |
| `prepare --pre rc` | patch | `1.4.0-rc.1` → `1.4.0-rc.2` |
| `prepare --pre rc` | major | `1.4.0-rc.2` → `2.0.0-rc.1` |
| `prepare` | up to minor since `v1.3.0` | `1.4.0-rc.2` → `1.4.0` |
| `prepare` | major since `v1.3.0` | `1.4.0-rc.2` → `2.0.0` |

During a series, the analysis covers the whole range since the last final release, the series
base. The resulting version is the higher of the series' current target (`1.4.0`) and what the
analysis requires from the series base (`1.3.0`). A breaking change that lands after `rc.2`
therefore leads to `2.0.0-rc.1` or `2.0.0`, never to `1.4.0`.

`--pre` takes the identifiers `alpha`, `beta`, and `rc`, and moves through them only forward:
`prepare --pre beta` on `1.4.0-alpha.3` prepares `1.4.0-beta.1`, while going back from `rc` to
`beta` or `alpha`, or from `beta` to `alpha`, fails. Moving on to a later identifier, like the
promotion to the final release, needs no new commit. Another pre-release with the same identifier
needs a release-worthy commit since the previous one, so running `prepare --pre rc` on every push
prepares a candidate only when something changed. These limits apply only to what `--pre`
prepares: `publish` accepts any valid SemVer successor, and `prepare` without `--pre` promotes any
pre-release, such as a hand-made `1.4.0-preview.1`, to its final version.

Each pre-release gets its own changelog section with the commits since the previous release. The
final release gets a section over the whole series since the series base, above the pre-release
sections, which stay in the changelog. Only the notes generated from commits cover the whole series:
hand-written [unreleased notes](/reference/changelog/#unreleased-notes) stay with the release they
were prepared with, and the final release gets only what is under the unreleased heading when it is
prepared. Publishers mark pre-releases as such: the GitHub Release is a pre-release and never the
latest one, and no OCI alias moves to a pre-release.

Pre-releases on separate branches would leave the release branch's committed version behind, so
the next release there would propose the same version again. Prepare them on the release branch
instead. Whatever is merged during a series ends up in its next pre-release and in the final
release; a freeze is your team's own choice.

### Before the first pre-release

Before the first `prepare --pre`, check the declaration for:

- An [npm publisher](/reference/publishers/npm/#tag-and-aliases) with `tag = "latest"`, which fails
  every pre-release. Leave `tag` unset: final versions then get `latest`, and pre-releases their
  first identifier, such as `rc`.
- Python version files without `spelling = "pep440"`, which get `1.4.0-rc.1` instead of
  `1.4.0rc1`. Builds accept both, but the PEP 440 spelling is
  [recommended](/reference/version-files/#pep-440-for-python-files).

`plan --pre rc` shows the pre-release with its version files and publishers without writing
anything.

## Describe commits as versions

A build of a commit that is no release, such as a pull-request build, may want to name its artifacts
with a version that orders them among the releases and each other. For that case,
`presswerk version describe` derives a version from the commit, like `git describe`, but counting
forward so that it sorts above the last release:

```console
$ presswerk version describe --label pr123
1.3.0-pr123.1795962612.g0123abc456def7890123abc456def7890123abcd
$ presswerk version describe --format pep440
1.3.0.dev1795962612001194684
```

The base is the next version that the analyzer finds for the commits since the last release, at
least a patch bump above the committed version. When no commit requires a release, `describe` uses
the patch bump and says so on standard error; standard output carries only the version. A committed
pre-release, such as `1.4.0-rc.2`, gives a base above its core, `1.4.1` at least.

The SemVer spelling adds the label (`dev` if not given), the committer time of the commit in
seconds, and its full SHA. The label is never one of the identifiers of `prepare --pre`, such as
`rc`, so a described version never takes a name that a [pre-release](#pre-releases) needs. The
PEP 440 spelling has no room for a label and appends `.devN`, with `N` the commit seconds × 10⁹
plus the first seven hex digits of the SHA. Both derive from the commit and its history alone,
never from the current clock, so the same revision always gives the same version.

Analysis needs the full history and the tag of the committed version, so `describe` fails in a
shallow clone or without that tag. `--no-analyze` takes the committed version plus one patch
instead and needs neither.
