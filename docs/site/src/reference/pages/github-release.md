The GitHub Release publisher creates one GitHub Release for the release tag, with the frozen
release notes from the changelog as its body. Declare it under
[`publishers.github-release`](/reference/options/#publishers.github-release), keyed by a name of
your choice:

```nix presswerk-module
{
  publishers.github-release.default.repository = "owner/project";
}
```

## Repository

[`repository`](/reference/options/#publishers.github-release.name.repository) names the GitHub
repository in `owner/name` form. Without it, the publisher takes the repository from the URL of
[`tag.remote`](/reference/options/#tag.remote) when it runs. A declared URL is taken as it is. For
a remote name, it is the first configured fetch URL, `remote.<name>.url`, before Git rewrites it
with `insteadOf`, so an SSH alias or a mirror changes only how Git connects, not which repository
`plan` shows and the publisher writes to. A `pushurl` is not taken into account; if it points to
another repository, set `repository`. The URL may be `https://github.com/owner/project`, `git@github.com:owner/project`, or
`ssh://git@github.com/owner/project`, each with or without `.git`.

```nix presswerk-module
{
  publishers.github-release.default = { };
}
```

Taking the repository from the URL works only when the URL's host matches `apiUrl`: `github.com`
for `https://api.github.com`, or the same host for GitHub Enterprise. Otherwise the publisher stops before it writes anything and
asks for `repository`. The error names only the hosts, never the full URL, which may contain
credentials:

```text
error: cannot infer the GitHub repository from tag.remote: host gitlab.com does not match apiUrl host api.github.com (expected github.com); set publishers.github-release.default.repository explicitly
```

`plan` shows the repository either way, declared or taken from the URL:

```console
publishers
  github-release.default  owner/project
    release  v1.2.0
```

Presswerk does not check that `repository` names the repository of `tag.remote`, so the releases
can live in a separate repository.

## Behavior

Presswerk looks up the release for the tag. GitHub finds only published releases by tag, so when
there is none, Presswerk also searches every page of the repository's release listing for a draft
with exactly that tag. Then it acts on what it finds:

- **Missing:** it creates the release as a draft that targets the release commit, then
  publishes the draft, so the release never appears without its notes. It reports `published`.
- **Draft:** a previous run stopped between the two steps, so it publishes the existing draft
  instead of creating another one. It reports `draft completed`.
- **Published:** the release is complete, and it is left as it is. It reports `already published`.
- **Conflicting:** a draft's body does not match the declared body template, the release's
  prerelease flag does not match the version, or there are several releases for the tag. Presswerk
  stops before anything is written and never changes them.

An existing release is never edited; at most a draft is published. So a retry of the same candidate
completes missing state and keeps everything that already matches. After publishing, Presswerk
reads every release back and fails unless it is published.

## Latest release

A new final release becomes the repository's latest release unless the latest release has a higher
version. So a maintenance release such as `1.2.7` from a [release line](/guide/release-lines/)
leaves `2.0.0` as the latest release. A latest release whose tag does not match
[`tag.format`](/reference/options/#tag.format), such as one of another project in the same
repository, does not count. GitHub never marks a pre-release as latest.

Presswerk decides this only when it publishes the draft. It does not check the mark later, so
choosing another latest release by hand leaves the release complete.

## Ordering

A GitHub Release runs after every publisher by default, except other GitHub Releases and
[GitHub comments](/reference/publishers/github-comment/#ordering), so it does not announce a
release whose images or charts are still missing, and a comment can report it. Defining its
`after` option replaces that default entirely. Set it to `[ ]` to remove the ordering, or declare
the exact dependencies you need.

## Body

[`body`](/reference/options/#publishers.github-release.name.body) is a MiniJinja string. Its context
contains:

- `notes`: the committed changelog section for the release version.
- `version`: the release version as a string.
- `tag`: the rendered release tag.

It defaults to `{{ notes }}`, the changelog section. A custom template can append
publisher-specific instructions:

````nix presswerk-module
{
  publishers.github-release.default = {
    repository = "owner/project";
    body = ''
      {{ notes }}

      ### Install
      ```console
      helm install project oci://ghcr.io/owner/charts/project --version {{ version }}
      ```
    '';
  };
}
````

Read longer templates with `builtins.readFile ./github-release.md.j2`. A retry of a draft uses the
same body.

GitHub rejects release bodies longer than 125,000 characters. When the rendered body is longer,
for example for a first release that covers a long history, Presswerk uses a short body instead
that links to the changelog file at the release tag, so the release can still be created.

## Assets

`assets` attaches files to the release, keyed by asset name. Each value is a file in a flake
output: a string built from a derivation, such as `"${pkg}/bin/tool"`, or a derivation whose
output is a single file, such as a tarball. A directory is rejected.

```nix presswerk-module
{
  publishers.github-release.default = {
    repository = "owner/project";
    assets = {
      "tool-x86_64-linux" = "${self.packages.x86_64-linux.default}/bin/tool";
      "tool-aarch64-darwin" = "${self.packages.aarch64-darwin.default}/bin/tool";
    };
  };
}
```

Presswerk attaches the file as it is. A binary that links libraries from `/nix/store` runs only
where those libraries exist; build a static or bundled binary if the asset must run elsewhere.

Each asset has its own state, compared by the SHA-256 digest that GitHub reports:

- **Missing:** no asset with that name. Presswerk uploads it, into the draft before the release is
  published, or to the published release on a retry.
- **Matching:** the same name and digest. It is left as it is.
- **Conflicting:** the same name with another digest, or without a digest. Presswerk stops and
  never replaces it.

Assets on the release that the declaration does not name are ignored. Because a missing asset is
uploaded on any retry, an asset that was deleted can be restored later by publishing the release
again.

## Token

`token.env` names the environment variable that holds the GitHub API token, `GITHUB_TOKEN`
by default, as in `token = { env = "PRESSWERK_GITHUB_TOKEN"; };`. The token never enters
the declaration or the Nix store; Presswerk reads it at run time and stops if the variable is unset
or empty.

`presswerk publish` needs the token whenever it publishes or retries a release commit. On an
ordinary commit it reports that there is nothing to publish without reading the token. Once a
previous release declared a GitHub Release publisher, `presswerk plan` and `presswerk prepare` need
it too: they check that the previous release's GitHub Release is complete before planning the next
one. The very first release, and a release whose predecessor declared no GitHub Release publisher,
can be planned and prepared without it. In GitHub Actions, the token needs the
`contents: write` permission to publish.

## Impure publication

A GitHub Release needs a Git tag, which
[`presswerk publish --impure`](/guide/impure-publication/) never pushes, so a GitHub Release
publisher fails such a run before anything is written. Disable it in a profile with
`enable = false`. It takes no `{var.<key>}` placeholders and no `--artifact`.

## Options

<!-- reference:options -->
