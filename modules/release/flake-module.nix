{ config, lib, self, ... }:
let
  # Bound here, so the module evaluates the release options of Presswerk, not those of the flake
  # that imports it.
  release = import ./_release.nix {
    inherit lib self;
    presswerkModule = config.flake.modules.presswerk.default;
  };

  # The key carries this file's store path, so the module system deduplicates the same Presswerk
  # imported twice, such as directly and through another flake module, while two different
  # revisions both declare `presswerk` and fail loudly instead of one winning by import order. The
  # path alone is the key of this file itself, which import-tree loads.
  flakeModule = {
    key = "${toString ./flake-module.nix}#flakeModules.default";
    _file = ./flake-module.nix;
    imports = [ releaseOptions ];
  };

  releaseOptions =
    { config, flake-parts-lib, lib, self, ... }:
    let
      inherit (lib) mkOption types;
    in
    {
      options.presswerk = mkOption {
        type = types.attrsOf (types.submoduleWith (release.evaluation // {
          modules = release.evaluation.modules ++ [
            { sourceRoot = lib.mkDefault self.outPath; }
          ];
        }));
        default = { };
        example = lib.literalExpression ''
          {
            default = {
              versionFiles.cargo.my-crate = { };
              publishers.github-release.default.repository = "owner/project";
              analyzer.gitmoji.enable = true;
            };
          }
        '';
        description = "Release profiles, each declared with the release options and rendered to `flake.presswerk.<profile>`. `sourceRoot` defaults to the source of the flake.";
      };

      options.flake = flake-parts-lib.mkSubmoduleOptions {
        presswerk = mkOption {
          type = types.lazyAttrsOf types.raw;
          default = { };
          description = "The declarations that the presswerk CLI reads, one per profile.";
        };
      };

      config.flake.presswerk = lib.mapAttrs (_profile: release.render) config.presswerk;
    };
in
{
  # Presswerk declares its own release with this module.
  imports = [ flakeModule ];

  flake.modules.flake.presswerk = flakeModule;
  flake.flakeModules.default = config.flake.modules.flake.presswerk;
}
