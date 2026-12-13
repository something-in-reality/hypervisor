{
  description = "Run Linux guests on a Mac through Virtualization.framework";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
      crane,
    }:
    let
      inherit (nixpkgs) lib;
      perSystem =
        system:
        import ./nix/workspace.nix {
          inherit self lib crane;
          pkgs = nixpkgs.legacyPackages.${system};
          toolchain =
            pkgs: (rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile ./rust-toolchain.toml;
        };
      systems = lib.genAttrs [
        "aarch64-darwin"
        "aarch64-linux"
      ] perSystem;
    in
    {
      packages = lib.mapAttrs (_: s: s.packages) systems;
      apps = lib.mapAttrs (_: s: s.apps) systems;
      devShells = lib.mapAttrs (_: s: s.devShells) systems;

      # The guest side: sshd, the home export and the agent, each on virtio-vsock.
      nixosModules.guest = import ./nix/guest.nix self;

      # The Mac's side, for nix-darwin: `services.hypervisor`, the app installed and signed,
      # `hypervisor` on the PATH, and the guests declared there applied.
      darwinModules.default = import ./nix/darwin.nix self;

      # Scratch guests for short runs on the Mac, headless, with a desktop and for GPU tests;
      # `config.system.build.image` is each one's raw disk image.
      nixosConfigurations = lib.genAttrs [ "scratch" "scratch-display" "gputest" ] (
        name:
        lib.nixosSystem {
          system = "aarch64-linux";
          modules = [
            self.nixosModules.guest
            ./nix/${name}.nix
          ];
        }
      );
    };
}
