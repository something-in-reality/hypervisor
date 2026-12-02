# Hypervisor.app, unsigned, and `install`, which places it in ~/Applications and signs it.
{
  lib,
  pkgs,
  hypervisor,
  # The Vulkan driver's manifest, which the loader finds in the bundle's
  # `Contents/Resources/vulkan/icd.d`.
  vulkanDriver,
}:
let
  plist = lib.generators.toPlist { escape = true; };

  info = pkgs.writeText "Info.plist" (plist {
    CFBundleIdentifier = "local.hypervisor";
    CFBundleExecutable = "hypervisor";
    CFBundleName = "Hypervisor";
    CFBundlePackageType = "APPL";
    CFBundleShortVersionString = hypervisor.version;
    CFBundleVersion = hypervisor.version;
    LSUIElement = true;
    LSMinimumSystemVersion = "27.0";
    NSMicrophoneUsageDescription = "Guests use the microphone.";
  });

  # The only entitlement the app uses.
  entitlements = pkgs.writeText "entitlements.plist" (plist {
    "com.apple.security.virtualization" = true;
  });

  package =
    pkgs.runCommand "hypervisor-${hypervisor.version}"
      {
        inherit (hypervisor) version;
        meta.mainProgram = "hypervisor";
      }
      ''
        contents=$out/Applications/Hypervisor.app/Contents
        install -D -m 0644 ${info} $contents/Info.plist
        install -D -m 0755 ${lib.getExe hypervisor} $contents/MacOS/hypervisor
        install -D -m 0644 ${vulkanDriver} $contents/Resources/vulkan/icd.d/$(basename ${vulkanDriver})
        mkdir -p $out/bin
        ln -s $contents/MacOS/hypervisor $out/bin/hypervisor
      '';
in
{
  inherit package;

  # `install [--identity <dir>] [--destination <dir>] [--identifier <id>]` places the bundle at
  # `<destination>/Hypervisor.app` (default ~/Applications), with bundle identifier `<id>`
  # (default `local.hypervisor`; scratch builds use `local.hypervisor.scratch`, so they never share
  # the owner's permissions), signed with the identity in `<dir>`
  # (default ~/Library/Application Support/hypervisor/identity: `key.pem` and `cert.pem`, a
  # self-signed code-signing certificate created there when missing). Without the hardened
  # runtime and with the one entitlement, so the designated requirement names the certificate
  # and is the same for every build signed with it. It asks nothing, and does
  # nothing when this build is already installed.
  install = pkgs.writeShellApplication {
    name = "hypervisor-install";
    runtimeInputs = [ pkgs.rcodesign ];
    text = ''
      identity="$HOME/Library/Application Support/hypervisor/identity"
      destination="$HOME/Applications"
      identifier=local.hypervisor
      while [ $# -gt 0 ]; do
        case $1 in
          --identity) identity=''${2:?}; shift 2 ;;
          --destination) destination=''${2:?}; shift 2 ;;
          --identifier) identifier=''${2:?}; shift 2 ;;
          *) echo "usage: hypervisor-install [--identity <dir>] [--destination <dir>] [--identifier <id>]" >&2; exit 2 ;;
        esac
      done

      if [ ! -e "$identity/key.pem" ]; then
        umask 077
        mkdir -p "$identity"
        work=$(mktemp -d)
        trap 'rm -rf "$work"' EXIT
        # Valid for ten years; the key is written to a file only.
        rcodesign generate-self-signed-certificate \
          --person-name Hypervisor \
          --validity-days 3650 \
          --pem-filename "$work/identity" >/dev/null
        mv "$work/identity.key" "$identity/key.pem"
        mv "$work/identity.crt" "$identity/cert.pem"
        chmod 0600 "$identity/key.pem"
        echo "created the signing identity in $identity"
      fi

      app=$destination/Hypervisor.app
      source=$app/Contents/Resources/source
      if [ "$(cat "$source" 2>/dev/null)" = "${package} $identifier" ] && /usr/bin/codesign --verify "$app" 2>/dev/null; then
        echo "$app"
        exit 0
      fi
      umask 022
      mkdir -p "$destination"
      rm -rf "$app.new"
      cp -R ${package}/Applications/Hypervisor.app "$app.new"
      chmod -R u+w "$app.new"
      mkdir -p "$app.new/Contents/Resources"
      echo "${package} $identifier" >"$app.new/Contents/Resources/source"
      /usr/bin/plutil -replace CFBundleIdentifier -string "$identifier" "$app.new/Contents/Info.plist"
      rcodesign sign \
        --pem-file "$identity/key.pem" \
        --pem-file "$identity/cert.pem" \
        --entitlements-xml-file ${entitlements} \
        --timestamp-url none \
        "$app.new" >/dev/null 2>&1
      rm -rf "$app"
      mv "$app.new" "$app"
      echo "$app"
    '';
  };
}
