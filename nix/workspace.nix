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
    ];
  };
  args = commonArgs // {
    cargoArtifacts = craneLib.buildDepsOnly commonArgs;
  };

  # The workspace's source with only `crates` real: the workspace's dummy (crane's, which changes
  # only with the manifests) with the real root manifest and those crates over it, so what is
  # built from it follows their code alone.
  only =
    name: crates:
    let
      real = lib.fileset.toSource {
        root = ../.;
        fileset = lib.fileset.unions (
          [
            ../Cargo.toml
            ../Cargo.lock
          ]
          ++ map craneLib.fileset.commonCargoSources crates
        );
      };
    in
    pkgs.runCommand "hypervisor-${name}-source" { } ''
      cp -r ${craneLib.mkDummySrc { inherit (commonArgs) src; }} $out
      chmod -R u+w $out
      rm -rf ${lib.concatMapStringsSep " " (crate: "$out/crates/${baseNameOf crate}") crates}
      cp -r ${real}/. $out/
    '';
  # The guest agent and the guest images follow the guest's code, not the Mac's crates or
  # gputest; the `devices` crate's tests follow that crate.
  agentSrc = only "agent" [
    ../crates/agent
    ../crates/core
  ];
  devicesSrc = only "devices" [ ../crates/devices ];
  vendored = craneLib.vendorCargoDeps { inherit (commonArgs) src; };

  # The workspace member `pname`'s binaries.
  binary =
    pname:
    craneLib.buildPackage (
      args
      // lib.optionalAttrs (pname == "hypervisor-agent") {
        src = agentSrc;
        cargoVendorDir = vendored;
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
  # The `devices` crate's tests as a program, for the one that runs the Mac's render server.
  devices-test = craneLib.mkCargoDerivation (
    args
    // {
      pname = "hypervisor-devices-test";
      src = devicesSrc;
      cargoVendorDir = vendored;
      nativeBuildInputs = commonArgs.nativeBuildInputs ++ [ pkgs.jq ];
      buildPhaseCargoCommand = ''
        cargo test --profile release --locked -p hypervisor-devices --features gpu --no-run \
          --message-format json-render-diagnostics > test.json
      '';
      doInstallCargoArtifacts = false;
      installPhaseCommand = ''
        install -D "$(jq -r 'select(.profile.test == true) | .executable' test.json)" \
          $out/bin/hypervisor-devices-test
      '';
      meta.mainProgram = "hypervisor-devices-test";
    }
  );
  # The Mac's native GPU checks without a guest, which gputest builds and then runs.
  gpu-check = pkgs.callPackage ./gpu-check.nix { inherit devices-test; };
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

  # On Linux the Mac's crates are type-checked for the darwin target, where rutabaga's build
  # script asks pkg-config for virglrenderer's version and nothing is linked: the shell answers
  # for that target with the version of ./gpu-host.nix's.
  devShells.default = craneLib.devShell (
    {
      inherit (commonArgs) buildInputs;
      packages = [ pkgs.pkg-config ] ++ lib.optionals hostPlatform.isDarwin [ pkgs.rcodesign ];
    }
    // lib.optionalAttrs hostPlatform.isLinux {
      PKG_CONFIG_ALLOW_CROSS_aarch64_apple_darwin = "1";
      PKG_CONFIG_PATH_aarch64_apple_darwin =
        pkgs.writeTextDir "virglrenderer.pc" ''
          Name: virglrenderer
          Description: virglrenderer's version, for type-checking the Mac's crates
          Version: ${gpu.virglrenderer.version}
          Libs: -lvirglrenderer
        '';
    }
  );
}
