# The Mac's side of the GPU: virglrenderer with Venus, linked to the Vulkan loader so that
# `VK_DRIVER_FILES` picks the driver (Mesa's KosmicKrisp or MoltenVK).
#
# The renderer is the macOS fork libkrun ships (nixpkgs' `libkrun-efi`): it exports each
# host-visible Vulkan allocation as a host pointer (`VIRGL_RENDERER_BLOB_FD_TYPE_APPLE`,
# `virgl_renderer_resource_get_map_ptr`), which the device maps into its shared memory region.
#
#   nix build --impure --expr 'with (builtins.getFlake "github:nixos/nixpkgs/<pin>").legacyPackages.aarch64-darwin; callPackage ./nix/gpu-host.nix { }'
{
  lib,
  stdenv,
  fetchurl,
  buildPackages,
  meson,
  ninja,
  pkg-config,
  libepoxy,
  vulkan-headers,
  vulkan-loader,
  vulkan-tools,
  mesa,
  moltenvk,
  symlinkJoin,
  writeShellScriptBin,
}:
let
  virglrenderer = stdenv.mkDerivation (finalAttrs: {
    pname = "virglrenderer";
    version = "0.10.4d-krunkit";

    src = fetchurl {
      url = "https://gitlab.freedesktop.org/slp/virglrenderer/-/archive/${finalAttrs.version}/virglrenderer-${finalAttrs.version}.tar.bz2";
      hash = "sha256-M/buj97QUeY6CYeW0VICD5F6FBPi9ATPGHpNA48xL3o=";
    };

    postPatch = ''
      substituteInPlace meson.build \
        --replace-fail "add_project_link_arguments('-lMoltenVK', language : 'c')" \
                       "add_project_link_arguments('-lvulkan', language : 'c')"
    '';

    nativeBuildInputs = [
      meson
      ninja
      pkg-config
      (buildPackages.python3.withPackages (ps: [ ps.pyyaml ]))
    ];
    buildInputs = [
      libepoxy
      vulkan-headers
      vulkan-loader
    ];

    mesonFlags = [
      (lib.mesonBool "render-server" false)
      (lib.mesonBool "venus" true)
      (lib.mesonEnable "drm" false)
    ];
  });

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
  passthru = { inherit virglrenderer icd; };
}
