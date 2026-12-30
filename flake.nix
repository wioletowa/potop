{
  description = "potop: system monitor for the terminal, laid out like Mission Center";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAll = f: lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAll (pkgs: rec {
        potop = pkgs.callPackage ./nix/package.nix { };
        default = potop;
      });

      overlays.default = final: _prev: {
        potop = final.callPackage ./nix/package.nix { };
      };

      nixosModules.default =
        {
          config,
          lib,
          pkgs,
          ...
        }:
        let
          cfg = config.programs.potop;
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
          };
          # SMART data needs services.udisks2, ending other users' processes needs security.polkit.
          # Both are left as the system has them: without them potop only shows less.
          config = lib.mkIf cfg.enable { environment.systemPackages = [ cfg.package ]; };
        };

      checks = forAll (pkgs: {
        inherit (self.packages.${pkgs.stdenv.hostPlatform.system}) potop;
      });

      devShells = forAll (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            rustc
            clippy
            rustfmt
          ];
        };
      });
    };
}
