The GitHub comment publisher lets a build tell an issue or pull request what it did. A
pull-request build can list the preview images and packages it published, ready to pull and try;
a Nix check can post its coverage report, and another CI step the findings of its security scan.
Every run replaces the comment of the run before, so the pull request keeps one comment that is
up to date, however often you push.

Declare it under [`publishers.github-comment`](/reference/options/#publishers.github-comment),
keyed by a name of your choice, with the number of the issue or pull request:

```nix presswerk-module
{
  publishers.github-comment.preview.number = 123;
}
```

After the other publishers of the run, the comment on pull request 123 lists what they published.
For a build that pushed a container image, and whose npm package an earlier attempt had already
published, it reads:

> - **npm.pkg** already published
>   - package already published `@owner/project@1.3.0-pr123.1796304193.g0123abc…`
>   - tag already set `@owner/project@pr123`
> - **oci-image.app** published
>   - image pushed `linux/amd64`
>   - image pushed `linux/arm64`
>   - tag pushed `ghcr.io/owner/project:1.3.0-pr123.1796304193.g0123abc…`
>   - alias set `ghcr.io/owner/project:pr123`

It says what `presswerk publish` prints, in the same words: each publisher with its status, sorted
by publisher address, and below it each artifact with what happened to it. A best-effort step that
failed reads like _alias not moved `ghcr.io/owner/project:latest`_; the reasons that `publish`
appends to a kept or unmoved artifact are left out. This list is the default [body](#body). A
template of your own can add a heading, a pull command, or the contents of [files](#files) such as
a scan report.

In CI, the number of the pull request comes from the run: with `number = "{var.pr}"`,
`presswerk publish --impure --var pr=123` comments on pull request 123.
[A comment on the pull request](/guide/impure-publication/#a-comment-on-the-pull-request) in the
guide shows a complete setup.

## Target

[`number`](/reference/options/#publishers.github-comment.name.number) is required and has no
default. It is either the number itself or a placeholder such as `"{var.pr}"`, which
[`publish --impure --var pr=123`](/guide/impure-publication/#options) fills; the value must be a
positive integer. Pull requests share their numbers with issues, so `number` names either. The
comment goes into the conversation; review comments on lines of code are not supported.

[`repository`](/reference/options/#publishers.github-comment.name.repository),
[`apiUrl`](/reference/options/#publishers.github-comment.name.apiUrl), and
[`token`](/reference/options/#publishers.github-comment.name.token) work as for the
[GitHub Release](/reference/publishers/github-release/#repository): without `repository`, the
publisher takes the repository from the URL of [`tag.remote`](/reference/options/#tag.remote), as
long as its host matches `apiUrl`.

A closed issue or a merged pull request is commented like an open one. A locked one fails the run
before any publisher writes.

## Body

[`body`](/reference/options/#publishers.github-comment.name.body) is a MiniJinja string. Its
context contains:

- `version`: the published version as a string.
- `commit`: the published commit.
- `tag`: the rendered release tag, or `none` under `--impure`.
- `notes`: the committed changelog section for the release version, or `none` under `--impure`.
- `var`: the `--var` values, such as `var.pr`.
- `files`: the contents of each of [`files`](#files) as a string, such as `files.findings`.
- `publishers`: every publisher this comment runs after, directly or through others, keyed by its
  address, such as `publishers["oci-image.app"]`. Each has `target`, where it writes; `status`,
  `published` if this run wrote it or completed it, or `complete` if it was complete already; and
  `artifacts`, a list of what it wrote, each with `kind`, `name`, and `step`: `created`,
  `existing`, or `warning` for a best-effort step that failed, such as an alias that could not
  move. A warning carries no reason, and `report` shows it too.
- `report`: a ready-made nested Markdown list of those publishers, without a heading, like the
  example at the top of this page.

It defaults to `{{ report }}`, the list alone. A custom template can add to it:

````nix presswerk-module
{
  publishers.github-comment.preview = {
    number = "{var.pr}";
    body = ''
      ### Preview {{ version }}

      {{ report }}

      ```console
      docker pull ghcr.io/owner/project:pr{{ var.pr }}
      ```
    '';
  };
}
````

Read longer templates with `builtins.readFile ./comment.md.j2`.

## Files

[`files`](/reference/options/#publishers.github-comment.name.files) gives the template the
contents of named files, such as a scan report. Each value is a file in a flake output, which
`publish` fetches without building like any other artifact, or `{ }` for a file that only the run
provides:

```nix presswerk-module
{
  publishers.github-comment.scan = {
    number = "{var.pr}";
    files.findings = { };
    body = ''
      ### Scan of {{ version }}

      {{ files.findings }}
    '';
  };
}
```

`publish --impure` fills a file with `--artifact <address>=<file>=<path>`, such as
`--artifact github-comment.scan=findings=./trivy.md`. Presswerk copies it into the Nix store
like every `--artifact` file. A `{ }` file without `--artifact` fails the run before anything is
written. `--artifact` exists only under `--impure`, so a release needs a file from a flake output.

## Ordering

A GitHub comment runs after every publisher that is not a GitHub comment by default, the GitHub
Release included, so its body can report all of them. Defining its `after` option replaces that
default entirely. If a publisher it depends on fails, the comment is skipped.

Two instances may share a [marker](#replacing-the-comment) on the same issue or pull request only if one runs after the
other, directly or through other publishers. Otherwise they could write the same comment at the
same time, and module evaluation fails with a duplicate claim. This allows a comment that is posted
first and replaced by the report at the end:

```nix presswerk-module
{
  publishers.github-comment.pending = {
    number = "{var.pr}";
    marker = "preview";
    after = [ ];
    before = [ "oci-image.app" "npm.pkg" ];
    body = "⏳ Publishing {{ version }} …";
  };
  publishers.github-comment.done = {
    number = "{var.pr}";
    marker = "preview";
    mode = "edit";
  };
}
```

`pending` runs before the image and the package, and `done` after them by default, so `done` runs
after `pending`. With `mode = "edit"`, `done` turns the pending comment into the report in place.

## Replacing the comment

[`marker`](/reference/options/#publishers.github-comment.name.marker), the name of the instance by
default, identifies the comment. A run replaces the comment with its marker on the same issue or
pull request, whether the run is a release or an impure run of any profile. The marker is hidden
in the comment, so readers do not see it. It takes no placeholders and must not contain `{` or
`}`.

[`mode`](/reference/options/#publishers.github-comment.name.mode) decides how a comment replaces
the one before it:

- **`repost`**, the default: Presswerk posts the new comment first, then deletes the old one, so
  the newest state always appears at the end of the conversation and GitHub notifies about it.
- **`edit`**: Presswerk edits the oldest comment with the marker in place, so it keeps its place in
  the conversation. Without one, it posts a new comment.

In both modes, one comment of the run remains. Any further one with the marker, such as one left
by two runs that raced, is deleted.

Beyond that, you can rely on three things:

- **A comment never goes back to an older build.** Each comment records the version of its run.
  A run with an older version, in SemVer precedence, such as a build of an earlier commit that
  finishes last, writes nothing at all: it replaces no comment, deletes no duplicate, and deletes
  nothing for an empty body. A comment whose recorded version cannot be read counts as older.
- **Only comments of the token are touched.** Presswerk edits and deletes only comments written
  by the account or app that the token acts as, `GITHUB_TOKEN` and other GitHub App installation
  tokens included. A comment by anyone else stays as it is, even if it carries the marker, so it
  cannot hold back later runs either. If Presswerk cannot find out whom the token acts as, the run
  fails before it writes anything.
- **A retry reports the retry.** With the same version and different content, a run replaces the
  comment instead of failing, so it can report what changed since the first attempt. A comment
  always counts as complete, so `plan` and `prepare` never wait for one and need no token for it,
  and a deleted comment never blocks the next release.

A rendered body that is empty or holds only whitespace deletes the comments with the marker and
posts nothing. A body longer than 65,536 characters, the marker included, fails without writing
the comment; Presswerk never shortens it. The body is rendered only after the publishers it runs
after, so they may already have written.

`presswerk publish` lists the comment as `comment <marker>`, `published` when it posted or edited
it and `already published` when it left it as it was, also because a newer one exists. In the
`publishers` of a later comment, that step is `created` or `existing`, and its `report` shows
`comment published` or `comment already published`. A deletion reports no step.

## Token

`token.env` names the environment variable that holds the GitHub API token, `GITHUB_TOKEN` by
default. The token never enters the declaration or the Nix store. Before it writes, the publisher
reads the issue or pull request through GitHub's issues API, which a token with pull request
permissions alone cannot read. On an issue, the token needs `issues: write`; on a pull request,
`pull-requests: write` and `issues: read`. The names are those of the `permissions` of a GitHub
Actions workflow; a GitHub App needs the repository permissions Issues and Pull requests at the
same levels, and so does an installation token narrowed to fewer permissions.

## Impure publication

The publisher works the same with and without
[`presswerk publish --impure`](/guide/impure-publication/); it needs no tag.

- **Placeholders:** `number` may use `{var.<key>}`, such as `"{var.pr}"`.
- **Artifacts:** `--artifact github-comment.<name>=<file>=<path>` replaces the named file `<file>`.
  Presswerk reads no version from it.

## Options

<!-- reference:options -->
