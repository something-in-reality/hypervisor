# The Mac's side of the GPU: virglrenderer, built for Venus alone, on the Vulkan loader. Venus contexts
# run in the render server, a process of its own with one worker process per context: a fault in the
# driver ends that context, not the hypervisor.
{
  lib,
  stdenv,
  fetchFromGitLab,
  buildPackages,
  meson,
  ninja,
  pkg-config,
  vulkan-loader,
  callPackage,
  makeWrapper,
}:
let
  kosmickrisp = callPackage ./kosmickrisp.nix { };
in
stdenv.mkDerivation {
  pname = "virglrenderer";
  version = "1.3.0-unstable-2026-12-01";

  src = fetchFromGitLab {
    domain = "gitlab.freedesktop.org";
    owner = "virgl";
    repo = "virglrenderer";
    rev = "7b0f9d6ad3a8aca067f086fd9999a37a167d3a6e";
    hash = "sha256-HMfT9q/Ka4PsNnEF1FEHqaNZfZExeXWUeVw9vwLhxR4=";
  };

  # The render server spawned without the VMM's descriptors, and a dead worker's fences
  # retired, on macOS; the guest's dma-buf, DRM format modifier and foreign queue family
  # extensions emulated on host memory; and the threads a guest waits on at user-interactive
  # QoS.
  patches = [
    ./virglrenderer-proxy-fences.patch
    ./virglrenderer-proxy-spawn.patch
    ./virglrenderer-venus-emulation.patch
    ./virglrenderer-latency-qos.patch
  ];

  # Venus's protocol as the Meson subproject its wrap names, and the Vulkan loader, which
  # Venus loads at run time, by its store path.
  postPatch = ''
    cp -r ${callPackage ./venus-protocol.nix { }} subprojects/venus-protocol-1.1.3
    chmod -R u+w subprojects/venus-protocol-1.1.3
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
  # Optimised, without assertions.
  mesonBuildType = "release";

  mesonFlags = [
    (lib.mesonBool "vrend" false)
    (lib.mesonBool "venus" true)
  ];

  # The render server and its workers, which the renderer spawns from this path, load
  # KosmicKrisp unless `VK_DRIVER_FILES` names another driver, with its custom border colours
  # (still opt-in upstream), which zink counts among its base requirements.
  postInstall = ''
    wrapProgram $out/libexec/virgl_render_server \
      --set-default VK_DRIVER_FILES ${kosmickrisp}/share/vulkan/icd.d/kosmickrisp_mesa_icd.aarch64.json \
      --set-default MESA_KK_EXPERIMENTAL custom_border
  '';
}
