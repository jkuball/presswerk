---
title: flake-parts module
description: Declare the release as a flake-parts module instead of calling lib.mkRelease.
sidebar:
  label: flake-parts module
---

A flake built with [flake-parts](https://flake.parts/) can declare its release as a module instead
of calling `lib.mkRelease`. Each profile is set under the top-level option `presswerk.<profile>`,
takes the same [release options](/reference/options/) as `mkRelease`, and becomes the declaration
`presswerk.<profile>` that the CLI reads, the same output that `mkRelease` produces. The
[declaration schema](/reference/declaration-schema/) describes that output.

## Set it up

Import the module and declare the release:

```nix title="flake.nix"
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-parts.url = "github:hercules-ci/flake-parts";
    flake-parts.inputs.nixpkgs-lib.follows = "nixpkgs";
    presswerk.url = "github:jkuball/presswerk/v{{presswerk.version}}";
  };

  outputs = inputs@{ flake-parts, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      imports = [ inputs.presswerk.flakeModules.default ];

      systems = [
        "aarch64-darwin"
        "x86_64-linux"
      ];

      presswerk.default = {
        versionFiles.cargo.YOUR-CRATE = { };
        publishers.github-release.default = { };
        analyzer.gitmoji.enable = true;
      };
    };
}
```

`sourceRoot` defaults to the source of your flake, so you only set it to read the version files
from somewhere else.

Several modules can contribute to the same profile, and their definitions merge like any other
module options. A module that keeps a publisher next to the package it publishes, for example,
adds `presswerk.default.publishers.*` there. Other modules read the evaluated profile through
`config`, such as the release version for a package:

```nix
{ config, ... }:
{
  perSystem = { pkgs, ... }: {
    packages.default = pkgs.rustPlatform.buildRustPackage {
      pname = "YOUR-CRATE";
      version = config.presswerk.default.version;
      src = ./.;
      cargoLock.lockFile = ./Cargo.lock;
    };
  };
}
```

## Reference packages

A profile is not per system: a release is published once, whatever system runs `presswerk`.
Publishers that take a package, such as an OCI image or a release asset, name the system of each
package through the flake's outputs:

```nix
{ self, ... }:
{
  presswerk.default.publishers.oci-image.default = {
    repository = "ghcr.io/YOUR-OWNER/YOUR-IMAGE";
    platforms."linux/amd64" = self.packages.x86_64-linux.image;
    tags = [ "{version}" ];
    username.env = "GITHUB_ACTOR";
    password.env = "GITHUB_TOKEN";
  };
}
```

## Switch from mkRelease

In a flake-parts flake that calls `mkRelease`, import the module, move the argument of `mkRelease`
into `presswerk.<profile>`, and drop `sourceRoot = self.outPath;`, which is now the default:

```diff lang="nix"
 flake-parts.lib.mkFlake { inherit inputs; } {
+  imports = [ inputs.presswerk.flakeModules.default ];
+
-  flake.presswerk.default = inputs.presswerk.lib.mkRelease {
-    sourceRoot = inputs.self.outPath;
+  presswerk.default = {
     versionFiles.cargo.YOUR-CRATE = { };
     publishers.github-release.default = { };
     analyzer.gitmoji.enable = true;
   };
 }
```

The rendered declaration stays the same, so reads of `self.presswerk.default.version` keep
working; inside the flake, `config.presswerk.default.version` reads it without going through
`self`. A profile can also stay on `mkRelease` as `flake.presswerk.<profile>` next to profiles
declared with the module.
