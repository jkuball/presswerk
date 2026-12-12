{
  flake.modules.presswerk.default =
    { lib, publisherLib, ... }:
    let
      inherit (lib) mkOption types;
      commentModule = { config, name, options, ... }: {
        imports = [
          (publisherLib.instance {
            type = "github-comment";
            afterDefault = builtins.filter (address: !(lib.hasPrefix "github-comment." address)) publisherLib.addresses;
            afterDefaultText = lib.literalMD "every publisher that is not a GitHub comment";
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
            description = "GitHub repository in owner/name form, inferred from tag.remote when unset.";
          };
          token = mkOption {
            type = publisherLib.credential { what = "GitHub API token"; secretOnly = true; };
            default = { env = "GITHUB_TOKEN"; };
            description = "The GitHub API token.";
          };
          number = mkOption {
            type = types.either types.ints.positive (types.strMatching "[{]var[.][A-Za-z0-9_-]+[}]");
            description = "Issue or pull request number, or a variable placeholder for one.";
          };
          marker = mkOption {
            type = types.strMatching "[^{}]+";
            default = name;
            defaultText = lib.literalMD "the instance name";
            description = "Hidden identifier of the comment on this issue or pull request.";
          };
          mode = mkOption {
            type = types.enum [ "repost" "edit" ];
            default = "repost";
            description = "Whether to repost the comment or edit it in place.";
          };
          body = mkOption {
            type = types.str;
            default = "{{ report }}";
            description = "MiniJinja template for the Markdown comment body.";
          };
          files = mkOption {
            type = types.attrsOf (types.either publisherLib.artifactFile (types.submodule { }));
            default = { };
            description = "Named template files from flake outputs or empty sets filled by --artifact.";
          };
        };

        config = {
          cycleHint = lib.mkIf
            (!options.after.isDefined || options.after.highestPrio >= 1500)
            (lib.mkDefault "github-comment.${name}.after defaults to every non-comment publisher; set it explicitly to change that");
          declaration = { inherit (config) apiUrl body token number marker mode files; }
            // lib.optionalAttrs (config.repository != null) { inherit (config) repository; };
          claims = [{
            destination = "${lib.removeSuffix "/" config.apiUrl}/repos/${if config.repository == null then "<tag.remote>" else lib.toLower config.repository}/issues/comments/${builtins.hashString "sha256" config.marker}";
            key = toString config.number;
          }];
        };
      };
    in
    {
      options.publishers.github-comment = mkOption {
        type = types.attrsOf (types.submodule commentModule);
        default = { };
        description = "GitHub issue and pull request comment publishers.";
      };
    };
}
