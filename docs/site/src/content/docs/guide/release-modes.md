---
title: Release modes
description: Release automatically from CI or manually from any machine; Presswerk needs only a flake and a Git repository.
---

Presswerk is not tied to a CI system. It needs a flake that declares the release and a Git
repository with a [remote for the release tags](#the-tag-remote). Who runs the commands is up to
you.

Every release takes the same two steps, whatever runs them:

1. `prepare` creates a release commit with the new version and frozen notes on top of the current
   branch tip. You push that commit. It needs the history since the previous release, and read
   access to the remote's tags and, once a previous release exists, to the publishers, because it
   checks that the previous release is complete.
2. Once the release commit is ready, for example when your CI has run all its checks on it,
   `publish` tags it and publishes it. It needs the same history, push access for the tag, and
   credentials that let the publishers create releases.

## The tag remote

[`tag.remote`](/reference/options/#tag.remote) names where the release tags live: a remote name or
a URL, anything that Git accepts as a remote. It defaults to `"origin"`. `plan`, `prepare`, and
`publish` read the tags from it, and `publish` pushes the release tag there.

```nix presswerk-module
tag.remote = "https://github.com/owner/project.git";
```

Git's [`url.<base>.insteadOf`](https://git-scm.com/docs/git-config#Documentation/git-config.txt-urlltbasegtinsteadOf)
and `url.<base>.pushInsteadOf` rewrite such a URL on your machine, so the declaration can name the
HTTPS URL while you read a private repository or publish locally over SSH:

```console
$ git config --global url."git@github.com:".insteadOf "https://github.com/"
```

For a public repository, reading the tags needs no sign-in, and the push of the tag usually
happens in CI anyway. Once a previous release exists, `plan` also checks its publishers, so a GitHub
Release publisher needs its token even for a public repository.

Keep credentials out of the URL in the declaration, because it is committed; let Git's credential
helpers or `insteadOf` supply them. Error messages redact credentials in remote URLs.

Presswerk accesses `tag.remote` like an automated transport that you did not start yourself, under
Git's [`protocol.allow`](https://git-scm.com/docs/git-config#Documentation/git-config.txt-protocolallow)
policy for such transports. HTTPS, SSH, and the Git protocol work, while an unknown remote helper,
such as `foo::…`, is refused. Local paths are allowed by default; an explicit `protocol.file.allow`
or `protocol.allow` takes precedence. The release commit's declaration chooses the remote, so run
`publish` only on commits you trust.

## What every mode must ensure

Presswerk takes care of the release itself; whatever runs it takes care of the surroundings.

- **Presswerk** prepares only once the previous release is complete, publishes exactly the commit
  it is given, and can safely run again: matching state is kept, and conflicting state fails the
  run.
- **You or your CI** run one release at a time, provide the publishers' credentials, may push the
  release commit to the release branch, and decide what has to pass before `publish`.

## Automatic releases

With Presswerk, releasing can be a side effect of merging: no decision, no ceremony, no release
day. CI runs `prepare` on every push to the release branch, the branch you release from, usually
`main`. When the new commits contain a release-worthy change, a release commit appears, and once it
is green, CI publishes it. Nobody decides when to release; the commit history does. Presswerk
releases itself this way.

[CI integration](../ci-integration/) describes what a CI setup has to provide and how to build one.

### Continuous release candidates

CI can prepare a release candidate instead of a final release. It runs `prepare --pre rc` on every
push to the release branch and publishes each candidate, such as `1.4.0-rc.1` and `1.4.0-rc.2`. A
person promotes the series to its final release by running `prepare` without `--pre`, from CI on
demand or from their machine. The final release's notes cover everything since the last final
release. [Pre-releases](../model/#pre-releases) describes how the version is chosen.

## Manual releases

A person decides when to release. The steps are the same; only the trigger changes.

### On demand from CI

Keep the workflow, but run preparation only when someone asks for it, for example from a
`workflow_dispatch` button. [GitHub Actions](../github-actions/#release-on-demand) shows how.

### From your machine

Run the commands yourself:

```console
$ presswerk plan            # check the version and notes
$ presswerk prepare         # create the release commit
$ git push                  # push it to the release branch
$ presswerk publish HEAD    # tag and publish it
```

`publish HEAD` publishes the commit you prepared, as long as you have not moved `HEAD` since. You
can also pass its SHA. If the push is rejected because the branch moved, nothing has been
released yet: drop the release commit and prepare again on the new tip.
