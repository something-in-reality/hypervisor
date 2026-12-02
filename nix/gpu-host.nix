# The Mac's side of the GPU, as UTM ships it: virglrenderer's virgl (OpenGL ES) on ANGLE's Metal
# backend, and Venus on the Vulkan loader, whose driver `VK_DRIVER_FILES` names (KosmicKrisp, from
# ./kosmickrisp.nix, by default). Venus contexts run in the render server, a process of its own
# with one worker process per context: a fault in the driver ends that context, not the
# hypervisor.
#
#   nix build --impure --expr 'with (builtins.getFlake "github:nixos/nixpkgs/<pin>").legacyPackages.aarch64-darwin; callPackage ./nix/gpu-host.nix { }'
{
  lib,
  stdenv,
  fetchFromGitHub,
  angle,
  buildPackages,
  meson,
  ninja,
  pkg-config,
  vulkan-headers,
  vulkan-loader,
  vulkan-tools,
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

  # EGL and GLES on Metal: Chromium's ANGLE.
  angleLib = "${lib.getLib angle}/lib";

  # libepoxy with EGL on macOS, loading ANGLE (UTM's fork: ANGLE's extension headers, EGL on
  # Apple platforms).
  epoxy = stdenv.mkDerivation {
    pname = "libepoxy";
    version = "1.5.10-utm";
    src = fetchFromGitHub {
      owner = "utmapp";
      repo = "libepoxy";
      rev = "bf98587477fe68d07b93319ece7b40a7d0e2eabe";
      hash = "sha256-S+tcnL0UojdU4U3qqMQOiOwO8/6Ic2ghI3YUcUUK7DM=";
    };
    postPatch = ''
      substituteInPlace src/dispatch_common.c \
        --replace-fail '"EGL.framework/Versions/Current/EGL"' '"${angleLib}/libEGL.dylib"' \
        --replace-fail '"GLESv1_CM.framework/Versions/Current/GLESv1_CM"' '"${angleLib}/libGLESv1_CM.dylib"' \
        --replace-fail '"GLESv2.framework/Versions/Current/GLESv2"' '"${angleLib}/libGLESv2.dylib"'
    '';
    nativeBuildInputs = [
      meson
      ninja
      pkg-config
      buildPackages.python3
    ];
    buildInputs = [ angle ];
    mesonBuildType = "release";
    mesonFlags = [
      (lib.mesonOption "egl" "yes")
      (lib.mesonOption "glx" "no")
      (lib.mesonBool "x11" false)
      (lib.mesonBool "tests" false)
    ];
  };

  # virglrenderer as UTM ships it: virgl (OpenGL) on ANGLE, whose resources the host shows as
  # Metal textures, and Venus.
  virglrenderer = stdenv.mkDerivation {
    pname = "virglrenderer";
    version = "1.3.0-utm-2026-11-10";

    src = fetchFromGitHub {
      owner = "utmapp";
      repo = "virglrenderer";
      rev = "dd0652b13e589c4c124ea79123a3adcd85173f4f";
      hash = "sha256-aeG65V8KwSsy2dnxJ87f6dAXHBzmJNBXNoSEsumgpqg=";
    };

    # The address of a resource's mapping, which the device maps into the guest; virgl on an
    # EGL display of its own where there is no GBM (ANGLE's Metal backend, here), as the device
    # gives the renderer no GL callbacks; Venus importing the shm blobs it shares as dma-bufs,
    # on memory types host memory can back; the threads a guest waits on at user-interactive
    # QoS; and a Venus fence ordered after the ring submitted by the ring thread as it gets there.
    patches = [
      ./virglrenderer.patch
      # Texture uploads gather the guest's data into a pixel unpack buffer, which ANGLE copies
      # to the texture on the GPU from a buffer it reuses; without one each upload wrote the
      # data twice into newly allocated memory. The BGRA swizzle uses NEON.
      ./virglrenderer-upload.patch
      ./virglrenderer-venus-shm-import.patch
      ./virglrenderer-venus-host-import-type.patch
      ./virglrenderer-latency-qos.patch
      # vrend's fence thread starts where there is no eventfd, with a pipe as its poll
      # descriptor: without it no fence of a virgl context or of the device itself retires.
      ./virglrenderer-fence-pipe.patch
      ./virglrenderer-venus-ring-fence.patch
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
      epoxy
      angle
      vulkan-headers
      vulkan-loader
    ];

    # Optimised, without assertions: every guest GL command is decoded on the CPU.
    mesonBuildType = "release";

    mesonFlags = [
      (lib.mesonOption "platforms" "egl")
      (lib.mesonBool "venus" true)
      (lib.mesonBool "check-gl-errors" false)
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
  passthru = { inherit virglrenderer epoxy kosmickrisp icd; };
}
