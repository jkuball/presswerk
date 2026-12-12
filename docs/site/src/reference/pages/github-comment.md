The GitHub comment publisher writes one comment on a GitHub issue or pull request, such as a
note on a pull request that lists the images and packages its build published. Declare it under
[`publishers.github-comment`](/reference/options/#publishers.github-comment), keyed by a name of
your choice:

```nix presswerk-module
{
  publishers.github-comment.preview.number = "{var.pr}";
}
```

`number` is all it needs: the body defaults to a report of the publishers the comment runs after.

`presswerk plan` shows the issue or pull request and the marker of the comment:

```console
publishers
  github-comment.preview  owner/project#123
    comment  preview
```

It writes through the issue comments of the GitHub API. Pull requests share their numbers with
issues, so `number` names either. Review comments on lines of code are not supported.

## Target

[`number`](/reference/options/#publishers.github-comment.name.number) is required and has no
default. It is either the number itself or a placeholder such as `"{var.pr}"`, which
[`publish --impure --var pr=123`](/guide/impure-publication/#options) fills; the value must be a
positive integer. A release has no `--var`, so a release writes the number literally: `plan`,
`prepare`, and `publish` without `--impure` refuse a declaration with a placeholder.

[`repository`](/reference/options/#publishers.github-comment.name.repository),
[`apiUrl`](/reference/options/#publishers.github-comment.name.apiUrl), and
[`token`](/reference/options/#publishers.github-comment.name.token) work as for the
[GitHub Release](/reference/publishers/github-release/#repository): without `repository`, the
publisher takes the repository from the URL of [`tag.remote`](/reference/options/#tag.remote), as
long as its host matches `apiUrl`.

A closed issue or a merged pull request is commented like an open one. A locked one fails the run
before any publisher writes.

## Marker and version

[`marker`](/reference/options/#publishers.github-comment.name.marker), the name of the instance by
default, identifies the comment. Presswerk writes it into the comment body as a hidden HTML
comment, together with the version of the run. The profile is not part of it, so a release and an
impure run with the same marker replace each other's comments. A marker takes no placeholders
and must not contain `{` or `}`.

A run replaces an existing comment with its marker only if its version is at least the version
recorded in that comment, in SemVer precedence. An older build that finishes after a newer one
leaves the newer comment alone, as aliases only move forward. A comment whose recorded version
cannot be read counts as older and is replaced.

Only comments written by the account or app that the token acts as count: Presswerk compares their
author with the GraphQL `viewer` of the token, which also resolves for `GITHUB_TOKEN` and other
GitHub App installation tokens. A comment by anyone else is never edited or deleted, even if it
carries the marker, so it cannot block later runs with a high version either. If the `viewer`
cannot be resolved, the run fails before it writes anything.

## Behavior

Presswerk first reads the own comments with the marker. If any of them records a newer version
than the run, the run writes nothing at all: it replaces no comment, deletes no duplicate, and
deletes nothing for an empty body. Everything below happens only when the run's version is equal
to or newer than every recorded one.

[`mode`](/reference/options/#publishers.github-comment.name.mode) decides how a comment replaces
the one before it:

- **`repost`**, the default: Presswerk posts the new comment first, then deletes the old one, so
  the newest state always appears at the end of the conversation and GitHub notifies about it.
- **`edit`**: Presswerk edits the oldest comment with the marker in place, so it keeps its place in
  the conversation. Without one, it posts a new comment.

In both modes, any further comment with the marker, such as one left by two runs that raced, is
deleted.

A rendered body that is empty or holds only whitespace deletes the comments with the marker and
posts nothing. A body longer than 65,536 characters, the marker included, fails without writing
the comment; Presswerk never shortens it. The body is rendered only after the publishers it runs
after, so they may already have written.

This publisher differs from the others on a retry. A comment is a message, not an artifact:

- with the same version and different content, it is replaced instead of failing the run, so a
  retry can report what changed since the first attempt;
- it always reports complete, so `plan` and `prepare` never wait for a comment, and a deleted
  comment never blocks the next release. They need no token for it.

## Ordering

A GitHub comment runs after every publisher that is not a GitHub comment by default, so its body
can report all of them. Defining its `after` option replaces that default entirely. If a
publisher it depends on fails, the comment is skipped.

A [GitHub Release](/reference/publishers/github-release/#ordering) runs after every other publisher
by default too, so a declaration with both forms a cycle, and module evaluation fails. Set `after`
on one of them explicitly, such as on the comment, to report the release as well:

```nix presswerk-module
{
  publishers.github-release.default = { };
  publishers.github-comment.release = {
    number = 42;
    after = [ "github-release.default" "oci-image.app" ];
  };
}
```

Two instances may share a marker on the same issue or pull request only if one runs after the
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
- `report`: a ready-made Markdown table of those publishers, without a heading, with the columns
  Publisher, Target, Status, and Artifacts.

It defaults to `{{ report }}`, the table alone. A custom template can add to it:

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

## Token

`token.env` names the environment variable that holds the GitHub API token, `GITHUB_TOKEN` by
default. The token never enters the declaration or the Nix store. In GitHub Actions, the token
needs the `issues: write` permission for issues and `pull-requests: write` for pull requests.

## Impure publication

The publisher works the same with and without
[`presswerk publish --impure`](/guide/impure-publication/); it needs no tag.

- **Placeholders:** `number` may use `{var.<key>}`, such as `"{var.pr}"`.
- **Artifacts:** `--artifact github-comment.<name>=<file>=<path>` replaces the named file `<file>`.
  Presswerk reads no version from it.

## Options

<!-- reference:options -->
