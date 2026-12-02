# niri on virtio-gpu's cursor plane. Linux shows a para-virtualized driver's cursor plane only to
# clients that set `DRM_CLIENT_CAP_CURSOR_PLANE_HOTSPOT` and the plane's hotspot, which Smithay
# does with this patch; the driver hands the image and hotspot to the Mac, whose own cursor then
# is the guest's pointer.
{
  niri,
  runCommand,
  patch,
}:
niri.overrideAttrs (old: {
  patches = (old.patches or [ ]) ++ [ ./niri-cursor-hotspot.patch ];
  cargoDeps = runCommand "${old.cargoDeps.name}-cursor-hotspot" { nativeBuildInputs = [ patch ]; } ''
    cp -r ${old.cargoDeps} $out
    chmod -R u+w $out
    patch -d $out/source-git-*/smithay-[0-9]* -p1 < ${./smithay-cursor-hotspot.patch}
  '';
  doCheck = false;
})
