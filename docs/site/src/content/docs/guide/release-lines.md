---
title: Release lines
description: Release maintenance versions of an older line, such as 1.2.7 after 1.3.0, from a release branch.
---

Presswerk releases from whichever branch you run it on, usually the default branch. To fix an
older version after that branch has moved on, such as `1.2.7` after `1.3.0`, start a
**release line**: a branch such as `release/v1.2.x` that starts at the release tag it maintains.
Presswerk prepares and publishes on it like on any other branch, and the branch name is only a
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

Start a line only once the default branch has released past it, such as `1.3.0` for
`release/v1.2.x`. Then fixes land on the line, usually picked from the default branch:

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

The previous release is the line's own, `v1.2.6`, even though the default branch has released
`v1.3.0` since. A release on a line is never merged back.

Each line keeps its own changelog: releases on `release/v1.2.x` add their sections to the
changelog on the line, and the changelog on the default branch lists only its own releases. When a
picked commit adds a line under `## [Unreleased]`, Git may report a conflict in the changelog,
because the line's changelog differs. Keep the line under the line's own `## [Unreleased]`
section.

## What stays on the line

A line takes only versions below the next release of another line. With `v1.3.0` released on the
default branch, a feature on `release/v1.2.x` would make `1.3.0`, so `plan` and `prepare` stop
before they commit anything:

```text
error: next version 1.3.0 reaches release tag v1.3.0 of another line, which is not reachable from 8d41e07; this line takes only versions below 1.3.0
```

A pre-release such as `v1.3.0-rc.1` counts the same way. Without a `1.3.0`, a feature on the line
makes `1.3.0` like anywhere else; a line such as `release/v1.x` that maintains a major version
relies on that. Pre-releases work on a line as anywhere else, for example `prepare --pre rc` for
`1.2.7-rc.1`.

Presswerk compares versions with the release tags in your checkout, including those of other
branches, so fetch all tags before `plan` and `prepare`. The GitHub Actions workflow below does
with `fetch-depth: 0`.

Publishing a maintenance release leaves the pointers to the newest release alone: the latest
[GitHub Release](/reference/publishers/github-release/#latest-release), the npm dist-tag
[`latest`](/reference/publishers/npm/), and the OCI tag
[`latest`](/reference/publishers/oci-image/). Aliases of the line's own version range, such as
`1.2`, move as usual.

## CI on release lines

A line needs the same CI as the branch you release from, with the line's branch in its place. For
the workflow from [GitHub Actions](../github-actions/):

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
another branch. The candidate run is dispatched on the line, so it shares the line's group.

GitHub runs the workflow file of the branch it runs on. A line starts with the workflow of the
release it maintains, so commit these changes to the line as well as to the default branch. With a
[protected main](../github-actions/#protected-main), protect the lines the same way and add the app
as a bypass actor there too.

## What to do if a line was started too early

If a line releases a version that the default branch would take next, the default branch stops
with the error above, such as for `1.2.1` once `release/v1.2.x` has tagged it.

As long as the line's release commit has no tag, nothing is used up: revert it on the line as
described under [candidate checks fail](../recovery/#candidate-checks-fail), and the default branch
can take `1.2.1` again.

Once the tag exists, the version is released. Merge the line into the default branch instead; the
line's release then becomes its previous release, and it continues with `1.2.2`:

```console
$ git switch main
$ git merge release/v1.2.x
```
