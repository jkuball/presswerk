{ config, lib, self, ... }:
let
  release = import ./_release.nix {
    inherit lib self;
    presswerkModule = config.flake.modules.presswerk.default;
  };
in
{
  flake.lib.mkRelease =
    releaseModule:
    release.render (lib.evalModules (release.evaluation // {
      modules = release.evaluation.modules ++ [ releaseModule ];
    })).config;
}
