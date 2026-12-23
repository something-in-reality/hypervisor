# Hypervisor.app, unsigned, and `install`, which places it in ~/Applications and signs it.
{
  lib,
  pkgs,
  hypervisor,
}:
let
  plist = lib.generators.toPlist { escape = true; };

  info = pkgs.writeText "Info.plist" (plist {
    CFBundleIdentifier = "local.hypervisor";
    CFBundleExecutable = "hypervisor";
    CFBundleName = "Hypervisor";
    CFBundleIconFile = "icon";
    CFBundlePackageType = "APPL";
    CFBundleShortVersionString = hypervisor.version;
    CFBundleVersion = hypervisor.version;
    LSMinimumSystemVersion = "27.0";
    NSMicrophoneUsageDescription = "Guests use the microphone.";
  });

  # The icon as one full, opaque square, which macOS rounds and scales.
  icon =
    pkgs.runCommand "icon.icns"
      {
        nativeBuildInputs = [
          pkgs.resvg
          pkgs.libicns
        ];
      }
      ''
        resvg --width 1024 --height 1024 ${./icon.svg} icon.png
        png2icns $out icon.png
      '';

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
        install -D -m 0644 ${icon} $contents/Resources/icon.icns
        install -D -m 0755 ${lib.getExe hypervisor} $contents/MacOS/hypervisor
        mkdir -p $out/bin
        ln -s $contents/MacOS/hypervisor $out/bin/hypervisor
      '';
in
{
  inherit package;

  # Places the bundle in `<destination>`, signed with the key and the self-signed certificate of the
  # PEM file `<identity>`, which is made if it is missing. `--test <name>` makes the test build
  # `Hypervisor <Name>.app`, bundle identifier `local.hypervisor.<name>`, whose guests are in `home`
  # beside it. Without the hardened runtime, the designated requirement is the same for every build
  # that one certificate signs.
  install = pkgs.writeShellApplication {
    name = "hypervisor-install";
    runtimeInputs = [ pkgs.rcodesign ];
    text = ''
      bundle=${package}/Applications/Hypervisor.app
      identity="$HOME/.hypervisor/identity.pem"
      destination="$HOME/Applications"
      name=Hypervisor
      identifier=local.hypervisor
      while [ $# -gt 0 ]; do
        case $1 in
          --app) bundle=''${2:?}; shift 2 ;;
          --identity) identity=''${2:?}; shift 2 ;;
          --destination) destination=''${2:?}; shift 2 ;;
          --test) name="Hypervisor ''${2^}"; identifier=local.hypervisor.$2; shift 2 ;;
          *) echo "usage: hypervisor-install [--app <bundle>] [--identity <file>] [--destination <dir>] [--test <name>]" >&2; exit 2 ;;
        esac
      done

      if [ ! -e "$identity" ]; then
        umask 077
        mkdir -p "$(dirname "$identity")"
        work=$(mktemp -d)
        trap 'rm -rf "$work"' EXIT
        # Valid for ten years; the key is written to a file only.
        rcodesign generate-self-signed-certificate \
          --person-name Hypervisor \
          --validity-days 3650 \
          --pem-filename "$work/identity" >/dev/null
        cat "$work/identity.key" "$work/identity.crt" > "$work/identity.pem"
        mv "$work/identity.pem" "$identity"
        echo "created the signing identity $identity"
      fi

      app=$destination/$name.app
      source=$app/Contents/Resources/source
      if [ "$(cat "$source" 2>/dev/null)" = "$bundle $identifier" ] && /usr/bin/codesign --verify "$app" 2>/dev/null; then
        echo "$app"
        exit 0
      fi
      umask 022
      mkdir -p "$destination"
      rm -rf "$app.new"
      cp -R "$bundle" "$app.new"
      chmod -R u+w "$app.new"
      mkdir -p "$app.new/Contents/Resources"
      echo "$bundle $identifier" >"$app.new/Contents/Resources/source"
      /usr/bin/plutil -replace CFBundleIdentifier -string "$identifier" "$app.new/Contents/Info.plist"
      /usr/bin/plutil -replace CFBundleName -string "$name" "$app.new/Contents/Info.plist"
      rcodesign sign \
        --pem-file "$identity" \
        --entitlements-xml-file ${entitlements} \
        --timestamp-url none \
        "$app.new" >/dev/null 2>&1
      rm -rf "$app"
      mv "$app.new" "$app"
      echo "$app"
    '';
  };
}
