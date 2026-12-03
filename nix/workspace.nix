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

  # The guest agent's source: the workspace's dummy (crane's, which changes only with the
  # manifests) with the real root manifest, `agent` and `core` over it, so the agent and the guest
  # images follow the guest's code alone, not the Mac's crates or gputest.
  agentSrc =
    let
      real = lib.fileset.toSource {
        root = ../.;
        fileset = lib.fileset.unions [
          ../Cargo.toml
          ../Cargo.lock
          (craneLib.fileset.commonCargoSources ../crates/agent)
          (craneLib.fileset.commonCargoSources ../crates/core)
        ];
      };
    in
    pkgs.runCommand "hypervisor-agent-source" { } ''
      cp -r ${craneLib.mkDummySrc { inherit (commonArgs) src; }} $out
      chmod -R u+w $out
      rm -rf $out/crates/agent $out/crates/core
      cp -r ${real}/. $out/
    '';

  # The workspace member `pname`'s binaries.
  binary =
    pname:
    craneLib.buildPackage (
      args
      // lib.optionalAttrs (pname == "hypervisor-agent") {
        src = agentSrc;
        cargoVendorDir = craneLib.vendorCargoDeps { inherit (commonArgs) src; };
      }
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
  # The Mac's native GPU checks without a guest, which gputest builds and then runs.
  gpu-check = pkgs.callPackage ./gpu-check.nix { };
  gpu-replay = pkgs.callPackage ./gpu-replay.nix { };
in
{
  packages =
    lib.optionalAttrs hostPlatform.isDarwin {
      default = app.package;
      hypervisor = app.package;
      hypervisor-install = app.install;
      inherit gpu-check gpu-replay;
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
    gpu-check = {
      type = "app";
      program = lib.getExe gpu-check;
    };
    gpu-replay = {
      type = "app";
      program = lib.getExe gpu-replay;
    };
  };

  devShells.default = craneLib.devShell {
    inherit (commonArgs) buildInputs nativeBuildInputs;
    packages = lib.optionals hostPlatform.isDarwin [ pkgs.rcodesign ];
  };
}
