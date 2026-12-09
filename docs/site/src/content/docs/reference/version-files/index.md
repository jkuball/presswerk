---
title: Version files
description: The files in your repository that carry the version, and how Presswerk reads and writes them.
---

A version file is a file in your repository that carries the project's version, such as
`Cargo.toml`. Presswerk uses version files in two directions:

- **Reading.** Each version file that the flake can read defines the release's
  [`version`](/reference/options/#version) with the version it carries. The module system merges
  these definitions like any others, so every version file must carry the same version: if two
  disagree, their definitions conflict and the flake fails to evaluate, naming both files. The
  flake cannot read two kinds of files: the `Cargo.lock` of a [Cargo workspace](#cargo) and
  [regex](#regex) files. The CLI checks them instead: `plan` and `prepare` refuse to go on, and
  `publish` refuses a new release, if one of them disagrees.
- **Writing.** `prepare` writes the new version into every version file and commits them together in
  the release commit.

A [badge](#badge) is the exception: Presswerk only writes it and never reads it.

Because the version comes from committed files, it is an ordinary input of your flake. Read it
from the release instead of parsing a version file again, so every package uses the version that
all version files agree on:

```nix
version = self.presswerk.default.version;
```

In a flake-parts module, use `config.flake.presswerk.default.version`.

:::caution[Every release rebuilds what reads the version]
A derivation that reads the version is rebuilt for every release, and so is everything that depends
on it. Where an artifact carries the version, such as `--version` output or package metadata, that
rebuild is what makes it match the release. Elsewhere, keep the version out, especially out of
derivations that much of your build depends on.
:::

## Cargo

[`versionFiles.cargo`](/reference/options/#versionFiles.cargo) declares one entry per
crate. The flake reads `package.version` from the crate's `Cargo.toml` and the version of the
crate's package entry in `Cargo.lock`: the `[[package]]` whose `name` is the `crate` and that has no
`source`. Both define the version, so a stale lock file fails evaluation like any other version file
that disagrees. Presswerk writes both.

```nix presswerk-module
versionFiles.cargo.my-crate = { };
versionFiles.cargo.my-other-crate.cargoToml = "crates/other/Cargo.toml";
```

For a workspace whose members inherit one version,
[`versionFiles.cargoWorkspace`](/reference/options/#versionFiles.cargoWorkspace) declares one
entry per workspace. Its name is only a label. The flake reads `workspace.package.version` from the
workspace root's `Cargo.toml`. Presswerk writes that field, resolves `workspace.members`
(including globs, whose matches `workspace.exclude` removes), and writes the `Cargo.lock` package
entry of every member with `version.workspace = true`, including a root package. Rebuilding this
member list in Nix is out of reach, so the flake does not read the workspace's `Cargo.lock`; the CLI
checks that the local entries of these members, those without a `source`, carry the same version.
Dependencies and members with their own version keep theirs. Presswerk does not add the members that Cargo adds implicitly through path
dependencies; list them in `workspace.members`. Unless `cargoLock` says otherwise, the
`Cargo.lock` next to `cargoToml` is written.

```nix presswerk-module
versionFiles.cargoWorkspace.my-workspace = { };
versionFiles.cargoWorkspace.backend.cargoToml = "backend/Cargo.toml";
```

Members with their own version are not part of the workspace entry; declare them with
`versionFiles.cargo` if they are released too. `versionFiles.cargo` never treats a workspace root
specially: its name is always a crate name.

`Cargo.lock` can also hold an external package with the same name as a local one, such as a
registry crate. If another package depends on that name, Cargo refers to it with name and version,
and Presswerk does not rewrite such references. `prepare` therefore refuses to change the version
in that case, for example for a crate `itoa`:

```text
cannot change itoa to 0.2.0 in Cargo.lock: dependency references to itoa may need updating because an external package has the same name
```

Reading the version and writing the same version again still work.

## TOML and JSON

[`versionFiles.toml`](/reference/options/#versionFiles.toml) and
[`versionFiles.json`](/reference/options/#versionFiles.json) declare a version string under a
dotted `key`. The flake reads the key, and Presswerk replaces only that string, so comments,
indentation, and key order stay as they are.

```nix presswerk-module
versionFiles.toml.pyproject = {
  path = "pyproject.toml";
  key = "project.version";
};
versionFiles.json.package = {
  path = "package.json";
  key = "version";
};
```

`key` follows the [TOML 1.0 dotted-key syntax](https://toml.io/en/v1.0.0#keys), for JSON files
too, and the flake and the CLI parse it as TOML. Bare segments consist of `A-Za-z0-9_-`; quote any
other segment with `"…"` (TOML 1.0 escapes allowed) or `'…'`,
such as `dependencies."@scope/pkg".version`, `a.'x.y'.b`, or `"q\"z"`. npm's `package-lock.json`
repeats the root package version under the empty key in `packages`:

```nix presswerk-module
versionFiles.json.package-lock = {
  path = "package-lock.json";
  key = "version";
};
versionFiles.json.package-lock-root = {
  path = "package-lock.json";
  key = ''packages."".version'';
};
```

## Plain

[`versionFiles.plain`](/reference/options/#versionFiles.plain) declares a file that contains
nothing but the version, optionally followed by a line break. It defaults to `VERSION`. This is the
simplest way to give a project without a manifest a version: read the file in your flake with
`lib.fileContents ./VERSION`.

```nix presswerk-module
versionFiles.plain.default = { };
```

## Regex

[`versionFiles.regex`](/reference/options/#versionFiles.regex) covers any other text file. Its
`pattern` is a [Rust regular expression](https://docs.rs/regex/latest/regex/#syntax) with a capture
group named `version`, and `^` and `$` match at line boundaries. The pattern must match the file
exactly once, and Presswerk replaces only the `version` group.

```nix presswerk-module
versionFiles.regex.chart = {
  path = "chart/Chart.yaml";
  pattern = ''^version: (?<version>\S+)$'';
};
```

Nix cannot evaluate this pattern, so the flake does not read a regex file. Like the `Cargo.lock` of
a [Cargo workspace](#cargo), the CLI checks that it carries the same version, and a release needs
another version file that the flake reads.

## Badge

[`versionFiles.badge`](/reference/options/#versionFiles.badge) declares a version badge: a small
SVG with the Presswerk icon and the version, in the style of the [badges](/badges/). By default,
the badge follows the viewer's system colour scheme; set `colorScheme` to `"light"` or `"dark"` for
a badge made for one scheme, for example to choose between two with `<picture>`.

```nix presswerk-module
versionFiles.badge.default = { };
```

<p>
  <img class="dark:sl-hidden" alt="Version badge" src="/version-badge-light.svg" height="20">
  <img class="light:sl-hidden" alt="Version badge" src="/version-badge-dark.svg" height="20">
</p>

`prepare` generates the badge at `.github/presswerk-badge.svg`; set `path` to put it elsewhere.
Presswerk only writes it: the badge does not carry the version, so a release needs another version
file, and editing or deleting the badge never blocks a release.

## Spelling

A [TOML, JSON](#toml-and-json), [plain](#plain), or [regex](#regex) file spells the version in
SemVer, such as `1.4.0-rc.1`, unless its `spelling` says otherwise. For `pyproject.toml` and any
other file that a Python build reads, the [PEP 440](https://peps.python.org/pep-0440/) spelling,
such as `1.4.0rc1`, is recommended, for the reasons under
[PEP 440 for Python files](#pep-440-for-python-files):

```nix presswerk-module
versionFiles.toml.pyproject = {
  path = "pyproject.toml";
  key = "project.version";
  spelling = "pep440";
};
```

There is no general conversion from SemVer to PEP 440, so `"pep440"` spells only these versions:

| SemVer | PEP 440 |
| --- | --- |
| `1.4.0` | `1.4.0` |
| `1.4.0-alpha.1` | `1.4.0a1` |
| `1.4.0-beta.1` | `1.4.0b1` |
| `1.4.0-rc.1` | `1.4.0rc1` |

`prepare` fails for any other version, such as `1.4.0-dev.1`, `1.4.0-c.1`, or one with build
metadata, instead of guessing a spelling, so two SemVer versions never share one Python version. A file spelled in PEP 440 must hold exactly the spelling from the table;
the flake and the CLI refuse other forms that PEP 440 would normalize, such as `1.4.0-rc.1` or
`1.4.0.0`.

[`prepare --impure`](/guide/impure-publication/#version-files) writes a development release
instead, the spelling of `version describe --format pep440`, such as
`1.4.1.dev1796304193001194684`. A file that holds one defines no version in the flake, so the
declaration needs another version file in SemVer spelling.

The flake and the CLI read the spelling back through the same table, `1.4.0rc1` as `1.4.0-rc.1`,
and compare it with the other version files like any version. `plan` and `prepare` show each
file's versions in its spelling, such as `pyproject.toml  1.3.0 -> 1.4.0rc1`.

### PEP 440 for Python files

The PEP 440 spelling is recommended for Python files, not required. The build backends
hatchling, poetry-core, setuptools, flit, and pdm-backend accept `1.4.0-rc.1` in `pyproject.toml`
and normalize it to `1.4.0rc1`, silently except for flit, which warns. The
[Python publisher](/reference/publishers/python/) compares versions by PEP 440 and accepts the
built distributions either way. A SemVer spelling there is therefore no bug, but the
PEP 440 spelling avoids three problems:

- The file holds the same version as the built distributions and PyPI. The
  [`pyproject.toml` specification](https://packaging.python.org/en/latest/specifications/pyproject-toml/)
  says that users should prefer to specify already-normalized versions.
- `uv version 1.4.0rc1` and `uv version --bump` rewrite `pyproject.toml` in the normalized form, so
  a SemVer spelling leads to churn and to files that mix both spellings.
- SemVer labels outside the alpha, beta, and rc pre-releases change their meaning or order under
  [PEP 440 normalization](https://packaging.python.org/en/latest/specifications/version-specifiers/),
  or are invalid. A file spelled in SemVer passes such a version, such as a hand-made
  `1.4.0-dev.1`, on to the build, while the `"pep440"` spelling makes `prepare` fail first.

## Other formats

Declaring version files for other formats, such as YAML, in the flake itself is planned. Until
then, a [regex](#regex) covers most of them.
