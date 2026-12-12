{ config, lib, self, ... }:
let
  repositoryUrl = "https://github.com/jkuball/presswerk";
  sourceRevision = self.rev or "main";
  sourcePrefix = "${toString self.outPath}/";

  releaseOptions = (lib.evalModules {
    class = "presswerk";
    modules = [ config.flake.modules.presswerk.default ];
  }).options;

  # Follow a documented location like `publishers.github-release.<name>.repository` into submodules.
  optionAt = node: loc:
    if loc == [ ] then node
    else if lib.isOption node then
      optionAt (node.type.getSubOptions [ ]) (if lib.elem (lib.head loc) [ "<name>" "*" ] then lib.tail loc else loc)
    else optionAt node.${lib.head loc} (lib.tail loc);

  literal = value:
    if value == null then null
    else {
      kind = if value._type == "literalMD" then "markdown" else "nix";
      inherit (value) text;
    };

  sourceLink = position:
    let path = lib.removePrefix sourcePrefix position.file;
    in {
      inherit path;
      inherit (position) line;
      url = "${repositoryUrl}/blob/${sourceRevision}/${path}#L${toString position.line}";
    };

  # The JSON behind the options reference: every visible, non-internal release option.
  optionsReference = map
    (doc:
      let option = optionAt releaseOptions doc.loc;
      in {
        inherit (doc) name loc description readOnly type;
        anchor = lib.concatMapStringsSep "." (part: if part == "<name>" then "name" else part) doc.loc;
        default = if option ? default || option ? defaultText then literal doc.default else null;
        example = literal (doc.example or null);
        declarations = map sourceLink option.declarationPositions;
      })
    (lib.filter
      (doc: doc.visible == true && !doc.internal && lib.head doc.loc != "_module")
      (lib.optionAttrSetToDocList releaseOptions));

  # Presswerk's own declaration, evaluated with this revision's mkRelease, as the schema example.
  schemaExample = config.flake.lib.mkRelease {
    sourceRoot = self.outPath;
    versionFiles.cargo.presswerk = { };
    versionFiles.badge.default = { };
    publishers.github-release.default.repository = "jkuball/presswerk";
    analyzer.gitmoji.enable = true;
  };
in
{
  flake.tests.docs-reference = {
    "test internal options are omitted" = {
      expr = lib.filter (name: lib.hasPrefix "_module" name || lib.hasPrefix "assertions" name) (map (option: option.name) optionsReference);
      expected = [ ];
    };

    "test submodule options resolve with defaults and source links" = {
      expr = lib.removeAttrs (lib.findFirst (option: option.name == "publishers.github-release.<name>.token") null optionsReference) [ "description" "declarations" ];
      expected = {
        name = "publishers.github-release.<name>.token";
        loc = [ "publishers" "github-release" "<name>" "token" ];
        anchor = "publishers.github-release.name.token";
        readOnly = false;
        type = "attribute-tagged union with choices: env";
        default = {
          kind = "nix";
          text = ''
            {
              env = "GITHUB_TOKEN";
            }'';
        };
        example = {
          kind = "nix";
          text = ''
            {
              env = "PRESSWERK_GITHUB_TOKEN";
            }'';
        };
      };
    };

    "test options without a declared default have none" = {
      expr = (lib.findFirst (option: option.name == "analyzer.gitmoji.catalog.<name>.semver") null optionsReference).default;
      expected = null;
    };

    "test the GitHub Release dependency default is documented" = {
      expr = (lib.findFirst (option: option.name == "publishers.github-release.<name>.after") null optionsReference).default;
      expected = {
        kind = "markdown";
        text = "every publisher except GitHub Release and GitHub comment publishers";
      };
    };

    "test publisher cycle hints stay internal" = {
      expr = lib.any (option: lib.hasSuffix ".cycleHint" option.name) optionsReference;
      expected = false;
    };

    "test declarations link to repository paths" = {
      expr = map (declaration: declaration.path) (lib.findFirst (option: option.name == "tag.format") null optionsReference).declarations;
      expected = [ "modules/release/declaration-module.nix" ];
    };
  };

  perSystem =
    { lib
    , pkgs
    , self'
    , ...
    }:
    let
      site = lib.fileset.toSource {
        root = ../docs/site;
        fileset = ../docs/site;
      };
    in
    {
      # Generated data behind the reference pages and the documented version; the site reads it from
      # $PRESSWERK_REFERENCE.
      packages.docs-reference = pkgs.runCommand "presswerk-docs-reference" { } ''
        mkdir -p $out
        cp ${self'.packages.presswerk}/share/presswerk/cli.json $out/cli.json
        cp ${pkgs.writeText "options.json" (builtins.toJSON optionsReference)} $out/options.json
        cp ${pkgs.writeText "declaration.json" (builtins.toJSON schemaExample)} $out/declaration.json
        cp ${./release/gitmoji/catalog.json} $out/gitmoji.json
        cp ${./release/gitmoji/LICENSE} $out/gitmoji-license.txt
        cp ${./release/conventional/catalog.json} $out/conventional.json
        printf '%s' ${lib.escapeShellArg self.presswerk.default.version} > $out/version
      '';

      packages.docs = pkgs.stdenvNoCC.mkDerivation (finalAttrs: {
        pname = "presswerk-docs";
        version = self.presswerk.default.version;
        src = site;
        ASTRO_TELEMETRY_DISABLED = "1";
        PRESSWERK_REFERENCE = self'.packages.docs-reference;

        pnpmDeps = pkgs.fetchPnpmDeps {
          inherit (finalAttrs) pname version src;
          fetcherVersion = 5;
          hash = "sha256-qd4L9vGdG2/H1p0+7pNh3EsWfJsenJEyeBwyntDmBsI=";
        };

        nativeBuildInputs = [
          pkgs.nodejs
          pkgs.pnpm
          pkgs.pnpmConfigHook
        ];

        buildPhase = ''
          runHook preBuild
          pnpm build
          runHook postBuild
        '';

        installPhase = ''
          runHook preInstall
          mkdir -p $out
          cp -r dist/. $out/
          cp ${../.github/presswerk-badge-light.svg} $out/version-badge-light.svg
          cp ${../.github/presswerk-badge-dark.svg} $out/version-badge-dark.svg
          runHook postInstall
        '';
      });

      checks.docs-reference = pkgs.runCommand "docs-reference-check" { nativeBuildInputs = [ pkgs.gnugrep ]; } ''
        site=${self'.packages.docs}
        pages="
          404
          agents
          badges
          guide
          guide/adoption
          guide/ci-integration
          guide/github-actions
          guide/impure-publication
          guide/model
          guide/nixci
          guide/recovery
          guide/release-modes
          guide/walkthrough
          index
          reference/analyzers
          reference/analyzers/conventional-commits
          reference/analyzers/gitmoji
          reference/changelog
          reference/cli
          reference/declaration-schema
          reference/options
          reference/publishers
          reference/publishers/cargo
          reference/publishers/github-release
          reference/publishers/npm
          reference/publishers/oci-helm
          reference/publishers/oci-image
          reference/publishers/python
          reference/version-files
        "
        for page in $pages; do
          test -s "$site/$page.md" || { echo "missing Markdown page $page.md" >&2; exit 1; }
        done
        for page in options changelog declaration-schema cli publishers publishers/cargo publishers/github-release publishers/npm publishers/oci-helm publishers/oci-image publishers/python analyzers analyzers/gitmoji analyzers/conventional-commits; do
          test -s "$site/reference/$page/index.html" || { echo "missing reference page $page" >&2; exit 1; }
        done
        # Keep the published OCI image routes working after the page rename.
        grep -Fq 'http-equiv="refresh" content="0;url=/reference/publishers/oci-image/"' "$site/reference/publishers/oci/index.html"
        grep -Fq 'rel="canonical" href="https://presswerk.dev/reference/publishers/oci-image/"' "$site/reference/publishers/oci/index.html"
        cmp "$site/reference/publishers/oci.md" "$site/reference/publishers/oci-image.md"
        test -s "$site/llms.txt"
        grep -Fxq "Sitemap: https://presswerk.dev/sitemap-index.xml" "$site/robots.txt"
        test ! -e "$site/llms-full.txt"
        for page in $pages; do
          test "$page" = 404 || grep -Fq "(https://presswerk.dev/$page.md)" "$site/llms.txt"
        done
        grep -Fq 'rel="alternate" type="text/markdown" href="/index.md"' "$site/index.html"
        grep -Fq 'rel="describedby" href="/llms.txt"' "$site/index.html"
        grep -Fq 'rel="alternate" type="text/markdown" href="/guide/walkthrough.md"' "$site/guide/walkthrough/index.html"
        grep -q 'id="stable"' "$site/reference/options/index.html"
        grep -q 'id="tag.format"' "$site/reference/options/index.html"
        # Release options in Nix examples link to the options reference, filtered to the option.
        grep -q 'href="/reference/options/?filter=versionFiles.cargo" class="pw-code-link"' "$site/index.html"
        grep -q 'href="/reference/options/?filter=publishers.oci-image.%3Cname%3E.platforms" class="pw-code-link"' "$site/reference/publishers/oci-image/index.html"
        grep -q 'href="/reference/options/?filter=publishers.oci-helm.%3Cname%3E.chart" class="pw-code-link"' "$site/reference/publishers/oci-helm/index.html"
        grep -q 'href="/reference/options/?filter=publishers.python.%3Cname%3E.distributions" class="pw-code-link"' "$site/reference/publishers/python/index.html"
        # A release module passed to mkRelease by name, the guide's `let release = { … }`, links its options too.
        grep -q 'href="/reference/options/?filter=publishers.github-release.%3Cname%3E.repository" class="pw-code-link"' "$site/guide/impure-publication/index.html"
        # Options inside a function module, such as `mkRelease ({ lib, ... }: { … })`, link too.
        grep -q 'href="/reference/options/?filter=publishers.github-release.%3Cname%3E.enable" class="pw-code-link"' "$site/guide/impure-publication/index.html"
        grep -q 'id="publishers.github-release.name.token.env"' "$site/reference/options/index.html"
        ! grep -q 'id="publishers.oci"' "$site/reference/options/index.html"
        grep -q '^# Reproducible releases for Nix flakes$' "$site/index.md"
        grep -q '^# Walkthrough: release automatically from GitHub Actions$' "$site/guide/walkthrough.md"
        grep -Fq '](/reference/options.md#versionFiles.cargo)' "$site/reference/version-files.md"
        grep -q '^### `tag.format`$' "$site/reference/options.md"
        grep -q '^### presswerk publish$' "$site/reference/cli.md"
        grep -A20 '^### Minor$' "$site/reference/analyzers/gitmoji.md" | grep -q '`:sparkles:`'
        grep -Fxq '| `feat` | `minor` | Features |' "$site/reference/analyzers/conventional-commits.md"
        grep -q 'id="analyzer.conventional.enable"' "$site/reference/options/index.html"
        # The vendored catalog is MIT licensed; its notice must travel with the published copy.
        for copy in "$site/reference/analyzers/gitmoji.md" "$site/reference/analyzers/gitmoji/index.html"; do
          grep -q 'Copyright (c) 2016-2022 Carlos Cuesta' "$copy"
          grep -q 'copies or substantial portions of the Software' "$copy"
        done
        if grep -R -n -E '\{\{presswerk\.version\}\}|@@pw-options|<!-- reference:|^:::' "$site" --include='*.md' --include='llms.txt'; then
          echo "unresolved documentation placeholder" >&2
          exit 1
        fi
        if grep -q 'assertions' "$site/reference/options.md"; then
          echo "internal options leaked into the reference" >&2
          exit 1
        fi
        touch $out
      '';

      checks.docs-version =
        assert lib.assertMsg
          (self'.packages.docs.version == self.presswerk.default.version)
          "packages.docs.version must match presswerk.default.version";
        pkgs.runCommand "docs-version-check" { } "touch $out";
    };
}
