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
            description = "GitHub repository of the issue or pull request in owner/name form. If unset, the CLI takes it from `tag.remote` when its HTTPS or SSH URL points to the host of `apiUrl` (github.com for api.github.com).";
          };
          token = mkOption {
            type = publisherLib.credential { what = "GitHub API token"; secretOnly = true; };
            default = { env = "GITHUB_TOKEN"; };
            description = "The GitHub API token: `{ env = \"NAME\"; }` reads it from an environment variable at run time. Only comments written by the account or app this token acts as are edited or deleted.";
          };
          number = mkOption {
            type = types.either types.ints.positive (types.strMatching "[{]var[.][A-Za-z0-9_-]+[}]");
            description = "Number of the issue or pull request to comment on, or a placeholder such as `\"{var.pr}\"` that `publish --impure --var` fills with a positive integer.";
          };
          marker = mkOption {
            type = types.strMatching "[^{}]+";
            default = name;
            defaultText = lib.literalMD "the instance name";
            description = "Identifies the comment on the issue or pull request: a run replaces only earlier comments with the same marker. The marker is hidden in the comment and must not contain `{` or `}`, so it takes no placeholders. Instances may share a marker on one target only if one runs after the other.";
          };
          mode = mkOption {
            type = types.enum [ "repost" "edit" ];
            default = "repost";
            description = "How a run replaces an earlier comment with the same marker: `repost` posts a new comment and then deletes the old one, `edit` changes the oldest one in place.";
          };
          body = mkOption {
            type = types.str;
            default = "{{ report }}";
            description = "MiniJinja template for the Markdown body of the comment. The context contains `version`, `commit`, `tag`, `notes`, `var`, `files`, `publishers`, and `report`, a Markdown list of what the publishers this comment runs after wrote, in the words of `presswerk publish`. A body that renders empty deletes the comment.";
          };
          files = mkOption {
            type = types.attrsOf (types.either publisherLib.artifactFile (types.submodule { }));
            default = { };
            description = "Files whose contents the body template reads as `files.<name>`. Each is a file in a flake output, or `{ }` for a file that `publish --impure --artifact github-comment.<instance>=<name>=<path>` must give.";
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
        description = "GitHub comment publishers for issues and pull requests.";
      };
    };
}
