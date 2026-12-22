The OCI image publisher pushes container images built with Nix to any registry that speaks the
[OCI distribution API](https://github.com/opencontainers/distribution-spec), such as GitHub
Container Registry, Google Artifact Registry, or Docker Hub. Declare it under
[`publishers.oci-image`](/reference/options/#publishers.oci-image), keyed by a name of your choice,
with the image for each platform. The Nix option `publishers.oci` is an alias for
`publishers.oci-image`.

```nix presswerk-module
{
  publishers.oci-image.default = {
    repository = "ghcr.io/owner/project";
    platforms."linux/amd64" = self.packages.x86_64-linux.image;
    platforms."linux/arm64" = self.packages.aarch64-linux.image;
    tags = [ "{version}" ];
    aliases = [ "latest" "{major}.{minor}" ];
    public = true;
    username.env = "GITHUB_ACTOR";
    password.env = "GITHUB_TOKEN";
  };
}
```

`repository` starts with the registry host and an optional port, and must not contain credentials
such as `user:token@`, a query, or a fragment. Loopback registries such as `localhost:5000/project`
are reached over plain HTTP, every other registry over HTTPS.

Helm charts use [OCI: Helm Chart](/reference/publishers/oci-helm/), which shares this
publisher's registry authentication but has chart-specific version and repository checks.

`presswerk plan` lists the publisher with its platforms and the tags it will push:

```console
publishers
  oci-image.default  ghcr.io/owner/project
    image    linux/amd64
    image    linux/arm64
    tag      1.2.0
    alias    latest
    alias    1.2
```

## Images

Each image is a Docker image archive in the layout `dockerTools` writes, which may be compressed
with gzip or zstd, such as the output of `dockerTools.buildImage` or
`dockerTools.buildLayeredImage`, or an executable that writes an uncompressed archive to stdout,
such as the output of `dockerTools.streamLayeredImage`. Each layer is compressed and uploaded as it
is read. A streamed image keeps the image out of the Nix store and binary caches, but does not make
`publish` faster, since every layer is still read and compressed.

The platform key, such as `linux/amd64` or `linux/arm/v7`, must match the operating system,
architecture, and variant in the image's config, so an image cannot end up under the wrong
platform. Presswerk checks this only while it pushes the image, after the Git tag is already
pushed. A wrong key therefore leaves the version tagged in Git but without images, and only a new
version can fix it. The image's name and tag inside the archive are ignored.

Presswerk compresses every layer and writes the OCI manifests itself. Layers are compressed with
gzip, which every client can pull. With `compression.zstd.enable = true;` they are compressed with
zstd instead, which is smaller and faster to unpack, but needs Docker 23, containerd 1.5, or a
similarly recent client to pull.

The images of all platforms form one OCI image index, even if there is only one. An index lists one
manifest per platform behind a single tag, and a client pulls the manifest for its own platform.
The index is annotated with the version as `org.opencontainers.image.version`, and each of its
manifests with the store path of its image as `dev.presswerk.origin`. The store path stands for
everything the image was built from, so a later run recognizes the release's index by its store
paths, without reading the images again.

## Tags and aliases

A release's images are pushed under its `tags`, such as `{version}` for `1.2.0` or
`v{version}-alpine` for `v1.2.0-alpine`. Every tag must contain `{version}`, so every release has
tags of its own, and a tag is never moved once it is pushed. By default, a release is tagged with
its version alone.

`aliases` are what is often called floating or rolling tags, such as `latest`, `1`, or `1.2`. They
must not contain `{version}` and follow the highest final version, so they move from release to
release. Presswerk keeps them apart from tags because it treats them differently: a tag belongs to
its release, while an alias is only moved when it should be, and a failure to move it does not
fail the release. There are no aliases by default.

Both are templates: `{version}` is replaced by the release version, and `{major}`, `{minor}`, and
`{patch}` by its parts. Several publishers may push to the same repository, as long as they share no
tag or alias.

Presswerk moves an alias only to a higher final version than the one it points to, as read from
the version annotation of that index. This also keeps `{major}` and `{major}.{minor}` within
their line: after `2.0.0`, a maintenance release `1.4.1` moves `1` and `1.4`, while `latest`
stays at `2.0.0`. A tagged pre-release moves no alias, and an alias that points to a manifest
without a version annotation was pushed by something else and stays as well. An alias left alone is
reported as `kept`.

The one exception is the first release after [adopting a project](/guide/adoption/#oci-image-aliases): if
its release commit trusts a predecessor, an alias without a version annotation moves when it points
to the same digest as one of the predecessor's `tags` in the same repository. It is reported as
`taken over`. `plan` and `prepare` read the aliases of the next release beforehand and warn about
each one that `publish` will keep this way, or note that it will be taken over.

A version with SemVer build metadata such as `1.2.0+build.5` cannot be published yet, since OCI
tags do not allow `+`.

## Behavior

Before anything is written, Presswerk compares every image tag, from `tags` and `aliases` alike,
with this release. An image tag matches the release when it points to the same version, built from
the same store paths; the pushed bytes themselves are not compared. Each image tag is then in one
of four states:

- **Missing:** the image tag does not exist, an alias points to a lower version, or an alias is
  taken over from a trusted predecessor. Presswerk pushes it.
- **Matching:** the image tag already points to an index of this release. It is left as it is.
- **Conflicting:** one of the `tags`, or an alias for the same version, points to an index with
  other images. Presswerk stops before the Git tag is pushed and never overwrites it.
- **Unknown:** the registry does not answer whether one of the `tags` exists, such as with a server
  error. Presswerk stops.

Aliases are written last and are best effort, as described under [mutable
aliases](https://github.com/jkuball/presswerk/blob/main/docs/conception/publication.md#mutable-aliases).
An alias that cannot be read or moved does not fail the release.

When an image tag is missing and no other image tag points to an index of this release yet,
Presswerk reads each image, uploads every layer and config the registry does not have yet, and puts
each platform's manifest and the index by digest. While it compresses the next layer, up to six
earlier layers upload concurrently. Platforms of one image are still pushed one after another. It
then points the `tags` and finally the aliases at the index. After each alias and at the end, it
waits a few seconds for the registry to show what it accepted before it reports it as missing.

A release's images are complete once all of its `tags` point to an index whose
`org.opencontainers.image.version` annotation is the release version. Aliases do not count. Before
`plan` and `prepare` start the next release, they check this for every OCI image publisher of the
previous release, without fetching images or comparing digests; a missing image tag or a different
annotation stops them, so a release whose `publish` broke off is rerun first.

A rerun of a complete release only inspects the image tags and reports `already pushed`, without
reading its images. An image tag that was deleted is restored on the next run, pointing at the index
the other image tags still point to, or without uploading layers the registry still has. GitHub
Container Registry restores a deleted version together with its image tags as soon as its index is
pushed again.

## Credentials

`username.env` and `password.env` name the environment variables that hold the
registry username and password or token. Neither enters the declaration or the Nix store; Presswerk
reads them at run time, stops if one is unset or empty, and never prints them. They answer the registry's
authentication challenge, either with HTTP basic authentication or with the bearer token flow that
most registries use.

A username that is no secret can be given as `username.value` instead, such as
`oauth2accesstoken` for Google Artifact Registry. It is written into the declaration like any
other option. The password is always a secret.

`publish` always needs the credentials. By default, `plan` and `prepare` need them too, as soon as a
previous release declared this publisher, since they read that release's tags. With
`public = true;`, they read the tags anonymously instead, with pull access only, and never read the
credential variables. If the registry refuses the anonymous read, Presswerk stops and reports that
the repository does not seem to be publicly readable. They read the aliases of the next release
the same way, but never stop for them: if the repository is not public and its credential
variables are unset, they warn and try an anonymous read, and a failed read is a warning too.

Common registries take these credentials:

- **GitHub Container Registry:** `GITHUB_ACTOR` and `GITHUB_TOKEN` in GitHub Actions. The workflow
  needs the `packages: write` permission.
- **Google Artifact Registry:** `username.value = "oauth2accesstoken";` and an access token, such
  as from `gcloud auth print-access-token`.

## Impure publication

Under [`presswerk publish --impure`](/guide/impure-publication/), the pre-release moves the aliases
of its profile by the same rule, so an older build that finishes after a newer one leaves an alias
at the newer one. An alias that uses `{major}`, `{minor}`, or `{patch}` fails the run.

- **Placeholders:** `tags` and `aliases` may use `{var.<key>}`, such as `snapshot-{var.channel}`.
- **Artifacts:** `--artifact oci-image.<name>=<path>` takes one Docker image archive, gzip- or
  zstd-compressed or not, for a publisher with exactly one platform; the declared platform must
  match the image. Presswerk reads no version from it and annotates the index with the version of
  the run. The copy in the store is never executable, so an image executable such as the output of
  `streamLayeredImage` cannot be given this way.
- **Aliases only:** a declaration with [`impure = true`](/reference/options/#impure) may set
  `tags = [ ]`, so the publisher pushes nothing but its aliases, such as `latest` for every build
  of the main branch. The publication is complete once every alias points to it or stays at a
  higher version.

## Options

<!-- reference:options -->
