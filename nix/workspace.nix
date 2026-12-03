# The Cargo workspace through crane: the Mac's `hypervisor`, the guest's `hypervisor-agent`, the
# scratch guest's image, and the dev shell.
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

  # The Mac's side of the GPU: the renderer the `vz/gpu` feature links, with its render server.
  gpu = pkgs.callPackage ./gpu-host.nix { };
  gpuFeature = lib.optionalString hostPlatform.isDarwin " --features vz/gpu";

  commonArgs = {
    src = craneLib.cleanCargoSource ../.;
    strictDeps = true;
    pname = "hypervisor";
    version = "0.1.0";
    # On the Mac the workspace builds with the GPU device.
    cargoExtraArgs = "--locked" + gpuFeature;
    nativeBuildInputs = lib.optionals hostPlatform.isDarwin [ pkgs.pkg-config ];
    buildInputs = lib.optionals hostPlatform.isDarwin [
      pkgs.apple-sdk_27
      gpu.virglrenderer
      pkgs.libepoxy
    ];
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
        cargoExtraArgs = "--locked -p ${pname}" + lib.optionalString (pname == "hypervisor") gpuFeature;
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
    }
    // lib.optionalAttrs hostPlatform.isLinux {
      hypervisor-agent = binary "hypervisor-agent";
      scratch = self.nixosConfigurations.scratch.config.system.build.image;
      scratch-display = self.nixosConfigurations.scratch-display.config.system.build.image;
      gputest-image = self.nixosConfigurations.gputest.config.system.build.image;
    };

  apps = lib.optionalAttrs hostPlatform.isDarwin {
    install = {
      type = "app";
      program = lib.getExe app.install;
    };
  };

  devShells.default = craneLib.devShell {
    inherit (commonArgs) buildInputs nativeBuildInputs;
    packages = lib.optionals hostPlatform.isDarwin [ pkgs.rcodesign ];
  };
}
