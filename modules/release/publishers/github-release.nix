{
  flake.modules.presswerk.default =
    { config, lib, publisherLib, ... }:
    let
      inherit (lib) mkOption types;
      tagFormat = config.tag.format;

      githubReleaseModule = { config, name, options, ... }: {
        imports = [
          (publisherLib.instance {
            type = "github-release";
            afterDefault = builtins.filter
              (address: !(lib.hasPrefix "github-release." address || lib.hasPrefix "github-comment." address))
              publisherLib.addresses;
            afterDefaultText = lib.literalMD "every publisher except GitHub Release and GitHub comment publishers";
          })
        ];

        options = {
          apiUrl = mkOption {
            type = types.nonEmptyStr;
            default = "https://api.github.com";
            description = "Base URL of the GitHub API.";
          };

          repository = mkOption {
            type = types.nullOr (types.strMatching "[^/]+/[^/]+");
            default = null;
            example = "owner/project";
            description = "GitHub repository in owner/name form. If unset, the CLI takes it from `tag.remote` when its HTTPS or SSH URL points to the host of `apiUrl` (github.com for api.github.com). An explicit repository may differ from the tag remote.";
          };

          body = mkOption {
            type = types.str;
            default = "{{ notes }}";
            example = lib.literalExpression ''
              builtins.readFile ./github-release.md.j2
            '';
            description = "MiniJinja template for the GitHub Release body. The context contains `notes`, the committed changelog section; `version`, the release version; and `tag`, the release tag.";
          };

          token = mkOption {
            type = publisherLib.credential { what = "GitHub API token"; secretOnly = true; };
            default = { env = "GITHUB_TOKEN"; };
            example = { env = "PRESSWERK_GITHUB_TOKEN"; };
            description = "The GitHub API token: `{ env = \"NAME\"; }` reads it from an environment variable at run time.";
          };

          assets = mkOption {
            type = types.attrsOf publisherLib.artifactFile;
            default = { };
            example = lib.literalExpression ''
              {
                "my-tool-x86_64-linux" = "''${self.packages.x86_64-linux.default}/bin/my-tool";
                "my-tool-aarch64-darwin" = "''${self.packages.aarch64-darwin.default}/bin/my-tool";
              }
            '';
            description = "Files attached to the release, keyed by asset name. Each is a file in a flake output, which `publish` fetches from the local store or a substituter without building.";
          };
        };

        config = {
          cycleHint = lib.mkIf
            (!options.after.isDefined || options.after.highestPrio >= 1500)
            (lib.mkDefault "github-release.${name}.after defaults to every publisher except GitHub Release and GitHub comment publishers; set it explicitly to change that");
          declaration = { inherit (config) apiUrl body token assets; }
            // lib.optionalAttrs (config.repository != null) { inherit (config) repository; };
          # One repository has one release per tag.
          claims = [{
            # GitHub names are case-insensitive, so `Owner/Project` is `owner/project`.
            destination = "${lib.removeSuffix "/" config.apiUrl}/repos/${if config.repository == null then "<tag.remote>" else lib.toLower config.repository}";
            key = tagFormat;
          }];
        };
      };
    in
    {
      options.publishers.github-release = mkOption {
        type = types.attrsOf (types.submodule githubReleaseModule);
        default = { };
        example = lib.literalExpression ''
          {
            default.repository = "owner/project";
          }
        '';
        description = "GitHub Release publishers.";
      };
    };
}
