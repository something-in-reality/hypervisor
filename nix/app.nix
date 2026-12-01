# Hypervisor.app, unsigned, and `install`, which places it in ~/Applications and signs it.
{
  lib,
  pkgs,
  hypervisor,
}:
{
  package = hypervisor;
  install = pkgs.writeShellApplication {
    name = "install";
    text = ''
      echo "not implemented" >&2
      exit 1
    '';
  };
}
