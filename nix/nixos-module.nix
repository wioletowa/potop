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
    # Defaults for every user: a user's own ~/.config/potop/config replaces them.
    settings = settings.option;
  };

  # SMART data needs services.udisks2, ending other users' processes needs security.polkit.
  # Both are left as the system has them: without them potop only shows less.
  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];
    environment.etc."xdg/potop/config" = lib.mkIf (text != "") { inherit text; };
  };
}
