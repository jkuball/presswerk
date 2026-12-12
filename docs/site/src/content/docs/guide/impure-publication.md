---
title: Impure publication
description: Publish builds that are no release with publish --impure and profiles.
sidebar:
  label: Impure publication
---

A release is determined by its commit: `prepare` writes the version and notes into a release
commit, and `publish` tags exactly that commit. `presswerk publish --impure` publishes other builds
with the same publishers and the same checks, and leaves your releases untouched.

## Why impure publication

Not every build you publish is a release. Some builds exist to be tried, deployed, or depended on
before a release exists, or instead of one:

- **Snapshots and nightlies**: the newest build of a branch, every night or on every push, for
  testers and early adopters.
- **Pull-request builds**: images and packages of an unmerged change, so a staging environment
  or another repository can try it before it lands.
- **Continuous delivery without releases**: a repository whose main branch goes to `latest` on
  every push, where old versions do not matter.
- **Documentation of a change**: the docs of a branch or pull request, published for review
  (needs a publisher for static sites, see [#37](https://github.com/jkuball/presswerk/issues/37)).

Without Presswerk, such flows repeat what the release already declares: registries, credentials,
naming rules, and checks that a retry does not publish twice. `--impure` reuses all of that and
keeps these builds out of the release history.

## How it differs from a release

An impure publication:

- pushes no Git tag, has no release commit, and never enters the release history, so `plan` and
  `prepare` never see it;
- needs a SemVer pre-release version that no release can take, such as
  `1.3.0-dev.1795962612.g0123abc…`, written into the version files by
  [`prepare --impure`](#version-files) before the build;
- still compares every publisher's remote state before anything is written, so a retry with the
  same inputs changes nothing and different bytes under the same version fail the run;
- moves the aliases of its profile, only forward, so an older build that finishes after a newer
  one leaves them at the newer one.

A publisher that needs a tag, such as the [GitHub Release](/reference/publishers/github-release/),
fails the run before anything is written. So does an alias that follows part of the version, such
as `{major}.{minor}`: it names the newest release of a line, and only a release may move it.

## Profiles

A profile is a declaration made for impure publication: another call of `lib.mkRelease`, published
as the flake output `presswerk.<name>` and selected with `--profile <name>` (`-p`). It shares the
release through `imports` and overrides it with the usual module priorities:

```nix title="flake.nix"
{
  # inputs = { … };

  outputs = { self, presswerk, ... }:
    let
      release = {
        sourceRoot = self.outPath;
        versionFiles.cargo.app = { };
        analyzer.gitmoji.enable = true;
        publishers.github-release.default.repository = "owner/project";
        publishers.oci-image.app = {
          repository = "ghcr.io/owner/project";
          platforms."linux/amd64" = self.packages.x86_64-linux.image;
          aliases = [ "latest" "{major}" ];
          username.env = "GITHUB_ACTOR";
          password.env = "GITHUB_TOKEN";
        };
      };
    in
    {
      presswerk.default = presswerk.lib.mkRelease release;

      presswerk.snapshot = presswerk.lib.mkRelease ({ lib, ... }: {
        imports = [ release ];
        impure = true;
        publishers.github-release.default.enable = false;
        # Replaces latest, kept for releases, and {major}, which only a release may move.
        publishers.oci-image.app.aliases = lib.mkForce [ "snapshot-{var.channel}" ];
      });
    };
}
```

Then these commands write the version that `version describe` gives for the commit into the
version files, publish the image built from them under that version, and move the alias
`snapshot-nightly` to it:

```console
$ presswerk prepare --impure -p snapshot --version "$(presswerk version describe HEAD)"
$ presswerk publish --impure -p snapshot --var channel=nightly HEAD
```

Without `--profile`, `prepare --impure` and `publish --impure` use `presswerk.default`, like every
other command.

The module system cannot remove what an import declares, so every publisher has
[`enable`](/reference/options/), `true` by default. A disabled publisher is left out of the
declaration, together with the `after` and `before` edges that name it.

[`impure = true`](/reference/options/#impure) marks a declaration as only for
`prepare --impure` and `publish --impure`. `plan`, `prepare`, and `publish` without `--impure`
refuse it, so a profile can never produce a release by mistake; `version describe` still reads it.

## Version files

Registries read the version from the artifact itself, such as `Cargo.toml` in a crate or
`package.json` in an npm tarball, so the version files must carry the version before the build.
`presswerk prepare --impure --version <version>` writes it into every version file of the profile,
each in its own spelling, and commits them on `HEAD`:

```console
$ presswerk prepare --impure --version "$(presswerk version describe --label pr123 HEAD)"
Preparing impure 1.3.0-pr123.1796304193.g0123abc… on 0123abc
  version  Cargo.toml  1.2.0 -> 1.3.0-pr123.1796304193.g0123abc…
  version  Cargo.lock  1.2.0 -> 1.3.0-pr123.1796304193.g0123abc…
  commit   4567def     🚧 Impure 1.3.0-pr123.1796304193.g0123abc…
HEAD is detached at 4567def. Build it and run `presswerk publish --impure HEAD`; never push this commit.
```

The commit holds nothing but the version files: no changelog, no notes, and no analysis, so it
works in a shallow clone. Its subject follows the declared analyzer, such as
`chore(impure): <version>` for Conventional Commits, and its trailer `Presswerk-Impure: <version>`
names the version. It takes the Git identity of the job like `prepare` does, and fails with a hint
if there is none. No branch moves: `HEAD` is detached at the new commit, and the version files in
the working tree and index match it. Local changes in a version file stop the run, as they stop
`prepare`.

The commit is for the build and `publish --impure` alone. Never push it. `plan`, `prepare`, and
`publish` without `--impure` refuse a `HEAD` that carries the trailer, so check out the branch
again, such as with `git switch -`, before you prepare a release.

A version file spelled in PEP 440 gets the spelling of `version describe --format pep440`, such as
`1.3.0.dev1796304193001194684`, so `prepare --impure` needs a version of the form
`<base>-<label>.<seconds>.g<sha>` that `version describe` gives. A profile whose version files are
all spelled in PEP 440 carries no SemVer version to publish, and `prepare --impure` refuses it.
Before `HEAD` moves, `prepare --impure` evaluates the profile at the new commit and requires it to
declare the prepared version. A PEP 440 development release defines no version in the flake, and
the flake does not read regex files, so a profile needs another version file the flake reads in
SemVer, such as a Cargo manifest or a TOML, JSON, or plain file.

Every impure flow runs `prepare --impure` before `publish --impure`, including a profile that only
publishes OCI images. `publish --impure` reads every version file of the profile at the published
commit and fails if one does not carry the published version in its spelling, so a build never
goes out under a version its files do not name. The check holds for every commit, including one
that was not made by `prepare --impure`.

## Options

These options are only valid with `--impure`:

- `--version <version>`: the version to publish, usually from `presswerk version describe`, which
  gives the same version for the same revision and a higher one for every later commit. It
  defaults to the version of a commit that `prepare --impure` made, and must match it if given.
  It may also be left out when an `--artifact` file already carries the version, such as an npm
  tarball, a crate, or a Helm chart, and must match them otherwise. OCI images and Python files
  carry no version Presswerk can use, so a profile with only those needs `--version` unless the
  commit was made by `prepare --impure`. A version must not start
  with an identifier that `prepare --pre` uses, and no release tag may carry it, in the tag format
  of the profile or of `presswerk.default`. That check reads the local tags, so CI fetches them, as
  `version describe` needs anyway.
- `--var <key>=<value>`: fills the placeholder `{var.<key>}`, so the alias `snapshot-{var.channel}`
  becomes `snapshot-nightly` with `--var channel=nightly`. Placeholders work in claims and in the
  fields a publisher allows them in, such as the tags and aliases of an OCI image; each publisher's
  reference names its fields. Anywhere else, such as in a repository, a registry, a credential, or
  a path, they fail the run, and so does a placeholder without a value or a value no placeholder
  uses. The result must still be a valid name for its publisher.
- `--artifact <publisher>=<path>`: publishes a file produced elsewhere, such as by a packaging job
  earlier in CI, instead of the store paths the profile declares for that publisher; repeat it for
  a publisher that takes several files. Presswerk reads only the version a file carries, and all
  versions must agree with each other and with `--version`. Otherwise the publisher treats the file
  like one of its store paths, checks included. Each publisher's reference says which files it
  takes and where it reads their version; a publisher that takes none fails the run. Presswerk
  copies every file into the Nix store first, so a retry with the same bytes changes nothing, even
  from another workspace, and other bytes under the same version fail.
  A [GitHub comment](/reference/publishers/github-comment/#files) takes named files instead, as
  `--artifact <publisher>=<file>=<path>`, such as
  `--artifact github-comment.scan=findings=./trivy.md`.

## Examples

Two complete setups show how profiles, options, and CI fit together.

### Pull-request builds

A profile `pr` publishes the image of a pull request under its version and moves the alias
`pr123` to it:

```nix title="flake.nix"
presswerk.pr = presswerk.lib.mkRelease ({ lib, ... }: {
  imports = [ release ];
  impure = true;
  publishers.github-release.default.enable = false;
  publishers.oci-image.app.aliases = lib.mkForce [ "pr{var.pr}" ];
});
```

The images come from the store paths of the flake, as for a release. Packages for other
repositories are often the point of such builds. Say the release also publishes a Python package
`lib` whose `pyproject.toml` is a version file spelled in PEP 440: a package carries its version
in its archive, so [`prepare --impure`](#version-files) writes the version of the run into the
version files before the flake builds anything. The profile needs nothing for the package, since
PyPI has no dist-tags. PEP 440 has no room for the label, so the wheel is `lib-1.3.0.dev….whl`,
without `pr123`:

```console
$ presswerk prepare --impure -p pr --version "$(presswerk version describe --label pr123 HEAD)"
$ presswerk publish --impure -p pr --var pr=123 HEAD
```

`publish --impure` takes the version from the commit, and the image and the wheel come from the
store paths of that commit, each with the version in its files. A wheel built elsewhere, such as
in an earlier job, still goes in with `--artifact`; it must carry the PEP 440 spelling of the
version.

Run the builds of one pull request one at a time, with its own concurrency group in CI. OCI aliases
and the npm dist-tag of the upload only move forward, but a concurrent run can still interleave
between reading and writing one, and the later write wins.

### A comment on the pull request

A [GitHub comment](/reference/publishers/github-comment/) tells the pull request what its build
published. Add it to the profile `pr`, not to the release: its number is a placeholder, and only
`--impure` fills one. This profile posts a pending comment before anything is written and turns
it into the report at the end:

```nix title="flake.nix"
presswerk.pr = presswerk.lib.mkRelease ({ lib, ... }: {
  imports = [ release ];
  impure = true;
  publishers.github-release.default.enable = false;
  publishers.oci-image.app.aliases = lib.mkForce [ "pr{var.pr}" ];
  publishers.github-comment.pending = {
    number = "{var.pr}";
    marker = "preview";
    after = [ ];
    before = [ "oci-image.app" "python.lib" ];
    body = "⏳ Publishing {{ version }} …";
  };
  publishers.github-comment.done = {
    number = "{var.pr}";
    marker = "preview";
    mode = "edit";
    body = ''
      ### Preview {{ version }}

      {{ report }}
    '';
  };
});
```

Both share the marker `preview`, so they write the same comment. `pending` runs before the image
and the wheel, and `done` after every publisher that is not a comment, its default, so after
`pending` too; without that order, module evaluation fails. With `mode = "edit"`, the report
replaces the pending note in place. Every later run of the pull request replaces the comment again,
except a build of an older commit that finishes last: it leaves the newer report alone. If the
image fails, `done` is skipped and the pending note stays.

The same `publish` command as above writes it. In GitHub Actions, `GITHUB_TOKEN` needs the
`pull-requests: write` and `issues: read` permissions.

### A repository that only publishes its main branch

Presswerk also fits a repository that never releases. This one keeps `latest` at the newest build
of its main branch:

```nix title="flake.nix"
presswerk.default = presswerk.lib.mkRelease {
  sourceRoot = self.outPath;
  versionFiles.cargo.app = { };
  analyzer.gitmoji.enable = true;
  impure = true;
  publishers.oci-image.app = {
    repository = "ghcr.io/owner/project";
    platforms."linux/amd64" = self.packages.x86_64-linux.image;
    tags = [ ];
    aliases = [ "latest" ];
    username.env = "GITHUB_ACTOR";
    password.env = "GITHUB_TOKEN";
  };
};
```

`impure = true` means nothing can release it, and without tags its publisher moves only its aliases.

Run it for every push to the main branch:

```console
$ presswerk prepare --impure --version "$(presswerk version describe --label main HEAD)"
$ presswerk publish --impure HEAD
```

`latest` moves to the newest build only: a build of an older commit that finishes later leaves it
alone.
