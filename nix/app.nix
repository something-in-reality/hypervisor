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
    CFBundlePackageType = "APPL";
    CFBundleShortVersionString = hypervisor.version;
    CFBundleVersion = hypervisor.version;
    LSUIElement = true;
    LSMinimumSystemVersion = "27.0";
    NSMicrophoneUsageDescription = "Guests use the microphone.";
  });

  # The only entitlement the app uses (SPEC R2.3).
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
        mkdir -p $out/bin
        ln -s $contents/MacOS/hypervisor $out/bin/hypervisor
      '';
in
{
  inherit package;

  # `install --key <pem> --cert <pem> [--destination <dir>]` copies the bundle to
  # `<dir>/Hypervisor.app` (default ~/Applications) and signs it with that identity, without the
  # hardened runtime, so its designated requirement names the certificate (SPEC R2.1, R2.3).
  # `install identity <dir>` writes a new self-signed code-signing identity to `<dir>/key.pem` and
  # `<dir>/cert.pem`.
  install = pkgs.writeShellApplication {
    name = "install";
    runtimeInputs = [ pkgs.rcodesign ];
    text = ''
      usage() {
        echo "usage: install --key <pem> --cert <pem> [--destination <dir>]" >&2
        echo "       install identity <dir>" >&2
        exit 2
      }

      if [ "''${1:-}" = identity ]; then
        [ $# -eq 2 ] || usage
        directory=$2
        if [ -e "$directory/key.pem" ]; then
          echo "install: \`$directory/key.pem\` exists" >&2
          exit 1
        fi
        umask 077
        mkdir -p "$directory"
        work=$(mktemp -d)
        trap 'rm -rf "$work"' EXIT
        # Valid for ten years; the key is written to a file only.
        rcodesign generate-self-signed-certificate \
          --person-name Hypervisor \
          --validity-days 3650 \
          --pem-filename "$work/identity" >/dev/null
        mv "$work/identity.key" "$directory/key.pem"
        mv "$work/identity.crt" "$directory/cert.pem"
        chmod 0600 "$directory/key.pem"
        chmod 0644 "$directory/cert.pem"
        echo "$directory/cert.pem"
        exit 0
      fi

      key=""
      cert=""
      destination="$HOME/Applications"
      while [ $# -gt 0 ]; do
        case $1 in
          --key) key=''${2:?}; shift 2 ;;
          --cert) cert=''${2:?}; shift 2 ;;
          --destination) destination=''${2:?}; shift 2 ;;
          *) usage ;;
        esac
      done
      [ -n "$key" ] && [ -n "$cert" ] || usage

      app=$destination/Hypervisor.app
      mkdir -p "$destination"
      rm -rf "$app"
      cp -R ${package}/Applications/Hypervisor.app "$app"
      chmod -R u+w "$app"
      rcodesign sign \
        --pem-file "$key" \
        --pem-file "$cert" \
        --entitlements-xml-file ${entitlements} \
        --timestamp-url none \
        "$app"
      echo "$app"
    '';
  };
}
