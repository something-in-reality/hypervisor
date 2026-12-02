# The Mac's side of the GPU, as UTM ships it: virglrenderer's virgl (OpenGL ES) on ANGLE's Metal
# backend, and Venus loading the Vulkan loader so that `VK_DRIVER_FILES` (or the app bundle's
# `vulkan/icd.d`) picks the driver, Mesa's KosmicKrisp. Venus contexts run in its render server, a
# thread of the hypervisor.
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
  mesa,
  moltenvk,
  symlinkJoin,
  writeShellScriptBin,
}:
let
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

    # The address of a resource's mapping, which the device maps into the guest; and virgl on
    # an EGL display of its own where there is no GBM (ANGLE's Metal backend, here), as the
    # device gives the renderer no GL callbacks.
    patches = [
      ./virglrenderer.patch
      # Texture uploads gather the guest's data into a pixel unpack buffer, which ANGLE copies
      # to the texture on the GPU from a buffer it reuses; without one each upload wrote the
      # data twice into newly allocated memory. The BGRA swizzle is vectorized.
      ./virglrenderer-upload.patch
    ];

    postPatch = ''
      substituteInPlace src/venus/vkr_library.c \
        --replace-fail '"libvulkan.dylib"' '"${lib.getLib vulkan-loader}/lib/libvulkan.dylib"'
    '';

    nativeBuildInputs = [
      meson
      ninja
      pkg-config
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
      # Venus contexts run in the render server, here a thread of the hypervisor.
      (lib.mesonOption "render-server-mode" "thread")
    ];
  };

  icd = {
    kosmickrisp = "${mesa}/share/vulkan/icd.d/kosmickrisp_mesa_icd.aarch64.json";
    moltenvk = "${moltenvk}/share/vulkan/icd.d/MoltenVK_icd.json";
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
  passthru = { inherit virglrenderer epoxy icd; };
}
