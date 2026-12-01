# The Cargo workspace through crane: the Mac's `hypervisor` and `hypervisor-test`, the guest's
# `hypervisor-agent`, the scratch image, and the dev shell.
{
  self,
  lib,
  pkgs,
  crane,
  toolchain,
}:
let
  craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;
  inherit (pkgs.stdenv) hostPlatform;

  commonArgs = {
    src = craneLib.cleanCargoSource ../.;
    strictDeps = true;
    pname = "hypervisor";
    version = "0.1.0";
    buildInputs = lib.optionals hostPlatform.isDarwin [ pkgs.apple-sdk_27 ];
  };
  args = commonArgs // {
    cargoArtifacts = craneLib.buildDepsOnly commonArgs;
  };

  # The workspace member `pname`'s binaries.
  binary =
    pname:
    craneLib.buildPackage (
      args
      // {
        inherit pname;
        cargoExtraArgs = "-p ${pname}";
        doCheck = false;
        meta.mainProgram = pname;
      }
    );
  # Hypervisor.app and the program that installs and signs it.
  app = import ./app.nix {
    inherit lib pkgs;
    hypervisor = binary "hypervisor";
  };
in
{
  packages =
    lib.optionalAttrs hostPlatform.isDarwin {
      default = app.package;
      hypervisor = app.package;
      hypervisor-install = app.install;
      hypervisor-test = binary "hypervisor-test";
    }
    // lib.optionalAttrs hostPlatform.isLinux {
      hypervisor-agent = binary "hypervisor-agent";
      scratch = self.nixosConfigurations.scratch.config.system.build.image;
    };

  apps = lib.optionalAttrs hostPlatform.isDarwin {
    install = {
      type = "app";
      program = lib.getExe app.install;
    };
  };

  devShells.default = craneLib.devShell {
    inherit (commonArgs) buildInputs;
    packages = lib.optionals hostPlatform.isDarwin [ pkgs.rcodesign ];
    # Off the folder the Mac and the guest share, and one directory for every build and worktree.
    shellHook = ''
      export CARGO_TARGET_DIR="$HOME/.cache/hypervisor/target"
      export CARGO_BUILD_BUILD_DIR="$HOME/.cache/hypervisor/build"
    '';
  };
}
