---
title: Release lines
description: Release maintenance versions of an older line, such as 1.2.6 after 1.3.0, from a release branch.
---

Releases come from `main`. To fix an older version after `main` has moved on, such as `1.2.6` after
`1.3.0`, start a **release line**: a branch such as `release/v1.2.x` that starts at the release tag
it maintains. Presswerk prepares and publishes on it as on `main`, and the branch name is only a
convention.

## Start a line

Branch off the tag of the release you maintain and push the branch:

```console
$ git switch --create release/v1.2.x v1.2.6
$ git push --set-upstream origin release/v1.2.x
```

The line needs what every release needs: the tag exists, the version committed at the tagged
commit matches it, and the commit has the release declaration. For a release made before you
adopted Presswerk, add the declaration in the first commit on the line, as described under
[adoption](../adoption/).

Start a line only once `main` has released past it, such as `1.3.0` for `release/v1.2.x`. Then
fixes land on the line, usually picked from `main`:

```console
$ git cherry-pick 3f2a9c1
$ nix run --inputs-from . presswerk -- plan
commit             8d41e07c2b1f5a9e3d6c4b7a8f0e1d2c3b4a5968
previous release   v1.2.6 (c0ffee1d2e3f4a5b6c7d8e9f0a1b2c3d4e5f6a7b)
analyzed commits   1
  1 patch
*p 8d41e07  🐛 Refuse path traversal
next version       1.2.7
...
```

The previous release is the line's own, `v1.2.6`, even though `main` has released `v1.3.0` since.
A release on a line is never merged back to `main`.

Each line keeps its own changelog: releases on `release/v1.2.x` add their sections to the
changelog on the line, and the changelog on `main` lists only the releases of `main`. When a
picked commit adds a line under `## [Unreleased]`, Git may report a conflict in the changelog,
because the line's changelog differs from the one on `main`. Keep the line under the line's own
`## [Unreleased]` section.

## What stays on the line

A line takes only versions below the next release of another line. With `v1.3.0` released on
`main`, a feature on `release/v1.2.x` would make `1.3.0`, so `plan` and `prepare` stop before they
commit anything:

```text
error: next version 1.3.0 reaches release tag v1.3.0 of another line, which is not reachable from 8d41e07; this line takes only versions below 1.3.0
```

A pre-release of `main`, such as `v1.3.0-rc.1`, counts the same way. Without a `1.3.0`, a feature
on the line makes `1.3.0` like anywhere else; a line such as `release/v1.x` that maintains a major
version relies on that. Pre-releases work on a line as on `main`, for example `prepare --pre rc`
for `1.2.7-rc.1`.

Presswerk compares versions with the release tags in your checkout, including those of other
branches, so fetch all tags before `plan` and `prepare`. Both CI setups below do.

Publishing a maintenance release leaves the pointers to the newest release alone: the latest
[GitHub Release](/reference/publishers/github-release/#latest-release), the npm dist-tag
[`latest`](/reference/publishers/npm/), and the OCI tag
[`latest`](/reference/publishers/oci-image/). Aliases of the line's own version range, such as
`1.2`, move as usual.

### A line started too early

If a line releases a version that `main` would take next, `main` stops with the same error, such
as for `1.2.1` once `release/v1.2.x` has tagged it.

As long as the line's release commit has no tag, nothing is used up: revert it on the line as
described under [candidate checks fail](../recovery/#candidate-checks-fail), and `main` can take
`1.2.1` again. Once the tag exists, the version is released. Merge the line into `main` instead;
its release then becomes the previous release of `main`, which continues with `1.2.2`:

```console
$ git switch main
$ git merge release/v1.2.x
```

## CI on release lines

A line needs the same CI as `main`, with the line's branch in place of `main`.

### GitHub Actions

Extend the workflow from [GitHub Actions](../github-actions/) like this:

```diff lang="yaml" title=".github/workflows/ci.yml"
 on:
   push:
-    branches: [main]
+    branches: [main, 'release/v*']

-concurrency: presswerk-release
+concurrency: presswerk-release-${{ github.ref_name }}

       - name: Prepare release
         if: github.event_name == 'push'
         run: |
           nix run --inputs-from . presswerk -- prepare
           if test "$(git rev-parse HEAD)" != "$GITHUB_SHA"; then
-            git push origin HEAD:main
-            gh workflow run ci.yml --ref main -f candidate="$(git rev-parse HEAD)"
+            git push origin HEAD:"$GITHUB_REF_NAME"
+            gh workflow run ci.yml --ref "$GITHUB_REF_NAME" -f candidate="$(git rev-parse HEAD)"
           fi
```

Each branch gets its own concurrency group, so a release on a line never cancels a waiting run on
`main`. The candidate run is dispatched on the line, so it shares the line's group.

GitHub runs the workflow file of the branch it runs on. A line starts with the workflow of the
release it maintains, so commit these changes to the line as well as to `main`. With a
[protected main](../github-actions/#protected-main), protect the lines the same way and add the app
as a bypass actor there too.

### NixCI

The [NixCI deploy script](../nixci/#the-deploy-package) fetches all tags already. Let the deploy job
run on the lines as well, and have the script compare with and push to the branch of the commit
instead of `main`. Like the NixCI setup itself, this is not tested yet.
