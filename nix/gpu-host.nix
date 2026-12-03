# The Mac's side of the GPU: virglrenderer's Venus on the Vulkan loader, whose driver
# `VK_DRIVER_FILES` names (KosmicKrisp, from ./kosmickrisp.nix, by default). Venus contexts run in
# the render server, a process of its own with one worker process per context: a fault in the
# driver ends that context, not the hypervisor.
#
#   nix build --impure --expr 'with (builtins.getFlake "github:nixos/nixpkgs/<pin>").legacyPackages.aarch64-darwin; callPackage ./nix/gpu-host.nix { }'
{
  lib,
  stdenv,
  fetchFromGitHub,
  buildPackages,
  meson,
  ninja,
  pkg-config,
  vulkan-headers,
  vulkan-loader,
  vulkan-tools,
  libepoxy,
  callPackage,
  makeWrapper,
  moltenvk,
  symlinkJoin,
  writeShellScriptBin,
}:
let
  kosmickrisp = callPackage ./kosmickrisp.nix { };

  icd = {
    kosmickrisp = "${kosmickrisp}/share/vulkan/icd.d/kosmickrisp_mesa_icd.aarch64.json";
    moltenvk = "${moltenvk}/share/vulkan/icd.d/MoltenVK_icd.json";
  };

  # UTM's virglrenderer (its macOS port), built for Venus alone: no window system for virgl,
  # whose sources still compile against libepoxy's headers.
  virglrenderer = stdenv.mkDerivation {
    pname = "virglrenderer";
    version = "1.3.0-utm-2026-11-10";

    src = fetchFromGitHub {
      owner = "utmapp";
      repo = "virglrenderer";
      rev = "dd0652b13e589c4c124ea79123a3adcd85173f4f";
      hash = "sha256-aeG65V8KwSsy2dnxJ87f6dAXHBzmJNBXNoSEsumgpqg=";
    };

    # The address of a resource's mapping, which the device maps into the guest; Venus
    # importing the shm blobs it shares as dma-bufs, on memory types host memory can back; and
    # the threads a guest waits on at user-interactive QoS.
    patches = [
      ./virglrenderer.patch
      ./virglrenderer-venus-shm-import.patch
      ./virglrenderer-venus-host-import-type.patch
      ./virglrenderer-ring-priority.patch
      ./virglrenderer-latency-qos.patch
    ];

    postPatch = ''
      substituteInPlace src/venus/vkr_library.c \
        --replace-fail '"libvulkan.dylib"' '"${lib.getLib vulkan-loader}/lib/libvulkan.dylib"'
    '';

    nativeBuildInputs = [
      meson
      ninja
      pkg-config
      makeWrapper
      (buildPackages.python3.withPackages (ps: [
        ps.pyyaml
        ps.mako
      ]))
    ];
    buildInputs = [
      libepoxy
      vulkan-headers
      vulkan-loader
    ];

    # Optimised, without assertions.
    mesonBuildType = "release";

    mesonFlags = [
      (lib.mesonOption "platforms" "")
      (lib.mesonBool "venus" true)
    ];

    # The render server and its workers, which the renderer spawns from this path, load
    # KosmicKrisp unless `VK_DRIVER_FILES` names another driver, with its custom border colours
    # (still opt-in upstream), which zink counts among its base requirements.
    postInstall = ''
      wrapProgram $out/libexec/virgl_render_server \
        --set-default VK_DRIVER_FILES ${icd.kosmickrisp} \
        --set-default MESA_KK_EXPERIMENTAL custom_border
    '';
  };

  # `gpu-env <kosmickrisp|moltenvk> <command…>`: runs a command on that Vulkan driver.
  env = writeShellScriptBin "gpu-env" ''
    case "$1" in
      kosmickrisp) driver=${icd.kosmickrisp} ;;
      moltenvk) driver=${icd.moltenvk} ;;
      *) echo "usage: gpu-env kosmickrisp|moltenvk <command…>" >&2; exit 2 ;;
    esac
    shift
    export VK_DRIVER_FILES=$driver
    export DYLD_LIBRARY_PATH=${lib.makeLibraryPath [ vulkan-loader ]}
    exec "$@"
  '';
in
symlinkJoin {
  name = "gpu-host";
  paths = [
    virglrenderer
    vulkan-tools
    vulkan-loader
    env
  ];
  passthru = { inherit virglrenderer kosmickrisp icd; };
}
