---
title: Impure publication
description: Publish builds that are no release with publish --impure and profiles.
sidebar:
  label: Impure publication
---

A release is determined by its commit: `prepare` writes the version and notes into a release
commit, and `publish` tags exactly that commit. Some things you want to publish are not releases,
such as a build of a branch, its documentation, or the newest build of the main branch.
`presswerk publish --impure` publishes them with the same publishers and the same checks, and
leaves your releases untouched.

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

An impure publication:

- pushes no Git tag, has no release commit, and never enters the release history, so `plan` and
  `prepare` never see it;
- needs a SemVer pre-release version that no release can take, such as
  `1.3.0-dev.1795962612.g0123abc…`: its first identifier is none of those `prepare --pre` uses,
  and no release tag carries it, in the tag format of the profile or of `presswerk.default`. The
  check reads the local tags, so CI must fetch them, as `version describe` needs anyway;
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
    publishers.npm.lib = {
      name = "@owner/lib";
      package = self.packages.x86_64-linux.lib-tarball;
      registry = "https://registry.npmjs.org";
      access = "public";
      tag = "presswerk";
      aliases = [ "latest" ];
      token.env = "NPM_TOKEN";
    };
  };
in
{
  presswerk.default = presswerk.lib.mkRelease release;

  presswerk.snapshot = presswerk.lib.mkRelease {
    imports = [ release ];
    impure = true;
    publishers.github-release.default.enable = false;
    publishers.oci-image.app.aliases = lib.mkForce [ "snapshot-{var.channel}" ];
    publishers.npm.lib.tag = lib.mkForce "snapshot";
    publishers.npm.lib.aliases = lib.mkForce [ ];
  };
}
```

`presswerk publish --impure -p snapshot --var channel=nightly` then publishes the image under its
version, moves the alias `snapshot-nightly` to it, and uploads the npm package with the dist-tag
`snapshot`.

Without `--profile`, `publish --impure` uses `presswerk.default`, like every other command.

The module system cannot remove what an import declares, so every publisher has
[`enable`](/reference/options/), `true` by default. A disabled publisher is left out of the
declaration, together with the `after` and `before` edges that name it.

[`impure = true`](/reference/options/#impure) marks a declaration as only for
`publish --impure`. Every other command refuses it, `plan` and `prepare` included, so a profile
can never produce a release by mistake.

## Options

These options are only valid with `--impure`:

- `--version <version>`: the version to publish, usually from `presswerk version describe`, which
  gives the same version for the same revision and a higher one for every later commit. It may be
  left out when an `--artifact` file already carries the version, such as an npm tarball, a crate,
  or a Helm chart, and must match them otherwise. OCI images and Python files carry no version
  Presswerk can use, so a profile with only those needs `--version`.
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

## Builds of a pull request

A profile `pr` publishes the image of a pull request under its version and moves the alias
`pr123` to it. Its npm package is uploaded with the dist-tag `pr` and moves no alias:

```nix title="flake.nix"
presswerk.pr = presswerk.lib.mkRelease {
  imports = [ release ];
  impure = true;
  publishers.github-release.default.enable = false;
  publishers.oci-image.app.aliases = lib.mkForce [ "pr{var.pr}" ];
  publishers.npm.lib.tag = lib.mkForce "pr";
  publishers.npm.lib.aliases = lib.mkForce [ ];
};
```

In CI, derive the version from the commit and publish:

```console
$ version=$(presswerk version describe --label pr123 HEAD)
$ presswerk publish --impure -p pr --var pr=123 --version "$version" HEAD
```

The images come from the store paths of the flake, as for a release. A package whose version is
part of its archive, such as an npm tarball, must carry that version, so build it with the version
in a job before and hand it over with `--artifact`:

```console
$ presswerk publish --impure -p pr --var pr=123 \
    --artifact npm.lib=./lib-1.3.0-pr123.1795962612.g0123abc.tgz \
    HEAD
```

Give each pull request its own concurrency group in CI; it is required. Aliases only move forward,
but between reading an alias and writing it, a concurrent run of the same pull request could still
interleave. The npm dist-tag `pr` does not move forward only: npm sets it with every upload, so it
is last writer wins, unlike the OCI alias `pr123`. Without the concurrency group, an older build
that finishes after a newer one moves it back.

## Documentation of a pull request

A profile can publish something the release does not publish at all, such as a container image of
the documentation site that a preview server pulls by its alias. The destination itself cannot
depend on the pull request: a placeholder in a repository fails, and there is no publisher for a
static site yet ([#37](https://github.com/jkuball/presswerk/issues/37)).

```nix title="flake.nix"
presswerk.docs = presswerk.lib.mkRelease {
  imports = [ release ];
  impure = true;
  publishers.github-release.default.enable = false;
  publishers.oci-image.app.enable = false;
  publishers.npm.lib.enable = false;
  publishers.oci-image.docs = {
    repository = "ghcr.io/owner/project-docs";
    platforms."linux/amd64" = self.packages.x86_64-linux.docs-image;
    aliases = [ "pr{var.pr}" ];
    username.env = "GITHUB_ACTOR";
    password.env = "GITHUB_TOKEN";
  };
};
```

```console
$ presswerk publish --impure -p docs --var pr=123 \
    --version "$(presswerk version describe --label pr123 HEAD)" HEAD
```

## Publish only the main branch

A repository that never releases, but keeps `latest` at the newest build of its main branch, needs
neither release commits nor tags. Its declaration is impure, so nothing can release it, and its OCI
image publisher declares no tags, so it moves nothing but its aliases:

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

Run it for every push to the main branch:

```console
$ presswerk publish --impure --version "$(presswerk version describe --label main HEAD)" HEAD
```

`latest` moves to the newest build only: a build of an older commit that finishes later leaves it
alone. Only a declaration with `impure = true` may declare an OCI image publisher without tags;
every other one needs at least one tag with `{version}`.
