{
  lib,
  rustPlatform,
  hwdata,
}:
let
  manifest = lib.importTOML ../Cargo.toml;
in
rustPlatform.buildRustPackage {
  pname = manifest.package.name;
  inherit (manifest.package) version;

  # Only what the build reads: target/ is large and must not get into the store twice.
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../src
    ];
  };
  cargoLock.lockFile = ../Cargo.lock;

  # Names of graphics cards.
  env.POTOP_PCI_IDS = "${hwdata}/share/hwdata/pci.ids";

  meta = {
    inherit (manifest.package) description;
    license = lib.licenses.mit;
    mainProgram = "potop";
    platforms = lib.platforms.linux;
  };
}
