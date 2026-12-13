# How a release module is evaluated and rendered into the plain declaration that the CLI reads.
# `lib.mkRelease` and the flake-parts module share it, so both produce the same declaration.
{ lib, presswerkModule, self }:
let
  version = (builtins.fromTOML (builtins.readFile (self.outPath + "/Cargo.toml"))).package.version;
in
{
  # The arguments of the evaluation, for `lib.evalModules` and `types.submoduleWith` alike.
  evaluation = {
    class = "presswerk";
    modules = [ presswerkModule ];
    specialArgs.presswerk = { inherit version; };
  };

  render =
    releaseConfig:
    let
      failedAssertions = builtins.filter (assertion: !assertion.assertion) releaseConfig.assertions;
      assertionMessage = lib.concatMapStringsSep "\n" (assertion: "- ${assertion.message}") failedAssertions;
      # The default spelling stays out of the declaration, so that CLIs before the option still
      # read it.
      spelling = file: lib.optionalAttrs (file.spelling != "semver") { inherit (file) spelling; };
    in
    assert builtins.seq releaseConfig.sourceRoot true;
    assert lib.assertMsg (failedAssertions == [ ]) "Release module assertions failed:\n${assertionMessage}";
    {
      schemaVersion = 0;
      inherit (releaseConfig) version stable;

      versionFiles = lib.concatLists
        (lib.mapAttrsToList
          (
            _name: cargo:
              [
                {
                  path = cargo.cargoToml;
                  toml = "package.version";
                }
                {
                  path = cargo.cargoLock;
                  cargoLock = cargo.crate;
                }
              ]
          )
          releaseConfig.versionFiles.cargo)
      ++ lib.concatLists
        (lib.mapAttrsToList
          (
            _name: workspace:
              [
                {
                  path = workspace.cargoToml;
                  toml = "workspace.package.version";
                }
                {
                  path = workspace.cargoLock;
                  cargoWorkspace = workspace.cargoToml;
                }
              ]
          )
          releaseConfig.versionFiles.cargoWorkspace)
      ++ lib.mapAttrsToList
        (_name: file: {
          inherit (file) path;
          toml = file.key;
        } // spelling file)
        releaseConfig.versionFiles.toml
      ++ lib.mapAttrsToList
        (_name: file: {
          inherit (file) path;
          json = file.key;
        } // spelling file)
        releaseConfig.versionFiles.json
      ++ lib.mapAttrsToList
        (_name: file: {
          inherit (file) path;
          plain = { };
        } // spelling file)
        releaseConfig.versionFiles.plain
      ++ lib.mapAttrsToList
        (_name: file: {
          inherit (file) path;
          regex = file.pattern;
        } // spelling file)
        releaseConfig.versionFiles.regex
      ++ lib.mapAttrsToList
        (_name: badge: {
          inherit (badge) path;
          badge = { inherit (badge) colorScheme; };
        })
        releaseConfig.versionFiles.badge;

      inherit (releaseConfig) tag;
      analyzer =
        if releaseConfig.analyzer.conventional.enable then {
          convention = "conventional";
          conventional.catalog = lib.filterAttrs (_type: entry: entry != null) releaseConfig.analyzer.conventional.catalog;
        } else {
          convention = "gitmoji";
          gitmoji.catalog = lib.mapAttrs'
            (
              _identifier: entry:
                lib.nameValuePair entry.shortcode (builtins.removeAttrs entry [ "shortcode" ])
            )
            (lib.filterAttrs (_identifier: entry: entry != null) releaseConfig.analyzer.gitmoji.catalog);
        };
      changelog = releaseConfig.changelog;
      # Each type decides what its instances write into the declaration; `after` and `claims` are
      # shared.
      # A disabled publisher is left out.
      publishers = lib.mapAttrs
        (_type: instances: lib.mapAttrs (_name: publisher: publisher.declaration // { after = publisher.resolvedAfter; inherit (publisher) claims; })
          (lib.filterAttrs (_name: publisher: publisher.enable) instances))
        (builtins.removeAttrs releaseConfig.publishers releaseConfig.publisherAliases);
    }
    # Only a declared trust is written, so declarations without one keep their shape.
    // lib.optionalAttrs (releaseConfig.trustedPredecessor != null) {
      trustedPredecessor = { inherit (releaseConfig.trustedPredecessor) tag commit; };
    }
    # Likewise, only an impure-only declaration carries the flag.
    // lib.optionalAttrs releaseConfig.impure {
      impure = true;
    };
}
