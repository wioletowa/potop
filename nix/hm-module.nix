self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.potop;
  settings = import ./settings.nix { inherit lib; };
  text = settings.toText cfg.settings;
in
{
  options.programs.potop = {
    enable = lib.mkEnableOption "potop, a system monitor for the terminal";
    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "potop.packages.\${system}.default";
      description = "The potop package to install.";
    };
    # The file becomes read-only: changes made in potop's menu then last until it quits.
    settings = settings.option;
  };

  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];
    xdg.configFile."potop/config" = lib.mkIf (text != "") { inherit text; };
  };
}
