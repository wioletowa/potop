# The `settings` option shared by the NixOS and Home Manager modules, and the file it turns into.
{ lib }:
let
  inherit (lib) mkOption types;

  # null leaves the line out, so potop uses its own default.
  optional =
    type: description:
    mkOption {
      type = types.nullOr type;
      default = null;
      inherit description;
    };
  flag = optional types.bool;

  boxes = [
    "cpu"
    "memory"
    "network"
    "processes"
    "gpu"
    "disks"
  ];
  columns = [
    "pid"
    "cpu"
    "memory"
    "disk"
    "gpu"
  ];

  value =
    v:
    if lib.isBool v then
      lib.boolToString v
    else if lib.isList v then
      lib.concatStringsSep ", " v
    else
      toString v;
in
{
  option = mkOption {
    default = { };
    example = lib.literalExpression ''{ theme = "grey"; interval_ms = 500; hide = [ "net-eth0" ]; }'';
    description = "Settings of potop, as in its settings menu.";
    type = types.submodule {
      options = {
        theme = optional (types.enum [
          "black"
          "grey"
          "matugen"
          "tty"
        ]) "Colour theme.";
        graph = optional (types.enum [
          "line"
          "dots"
          "blocks"
        ]) "Graph style.";
        layout = optional (types.enum [
          "all"
          "right"
          "below"
        ]) "Layout of the overview.";
        interval_ms = optional (types.ints.between 100 10000) "Update interval in milliseconds.";
        sidebar = flag "Show the device panel.";
        info = flag "The `info` switch of the settings menu.";
        cores = flag "The `cores` switch of the settings menu.";
        cpu_per_core = flag "Process CPU as a share of one core instead of the whole machine.";
        memory_percent = flag "Show memory in percent.";
        boxes = optional (types.listOf (types.enum boxes)) "Boxes of the `all` layout.";
        columns = optional (types.listOf (types.enum columns)) "Columns of the process list after the name.";
        hide = optional (types.listOf types.str) "Devices to hide, for example `bat-BAT0`.";
        show = optional (types.listOf types.str) "Devices to show.";
      };
    };
  };

  toText =
    settings:
    let
      set = lib.filterAttrs (_: v: v != null) settings;
      # potop ignores interval_ms in a file without a layout line.
      full = set // lib.optionalAttrs (set ? interval_ms && !(set ? layout)) { layout = "all"; };
    in
    lib.concatStrings (lib.mapAttrsToList (k: v: "${k} = ${value v}\n") full);
}
