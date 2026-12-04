//! The test guest's image on the Mac: a `gputest-image` output, built on `build` and kept there
//! by a garbage-collector root, copied once per store path to [`MAC`]`/image/<hash>.raw`.

use std::process::Command;

use crate::session::{Error, MAC, mac, on, run};

/// The builder's directory of roots, one per image built for gputest; the newest four are kept.
const ROOTS: &str = "gputest-images";

/// The Mac's path of the image `installable` names: a flake output such as
/// `/home/dyl/code/hypervisor#gputest-image`, or an image's store path on `build`. Built and
/// rooted on `build`, and copied to the Mac at background priority unless it is there.
pub fn place(installable: &str) -> Result<String, Error> {
    let output = if installable.starts_with("/nix/store/") {
        installable.to_owned()
    } else {
        realise(installable)?
    };
    let hash = output
        .strip_prefix("/nix/store/")
        .and_then(|name| name.get(..32))
        .ok_or_else(|| Error::NotStorePath(output.clone()))?;
    let file = format!("{MAC}/image/{hash}.raw");
    let present = mac(&format!(
        "[ -e {file} ] && touch {file} && echo present || true"
    ))?;
    if String::from_utf8_lossy(&present).trim() != "present" {
        copy(&output, &file)?;
    }
    Ok(file)
}

/// Builds the image `installable` names on `build` with a root there; its store path.
fn realise(installable: &str) -> Result<String, Error> {
    let drv = stdout(run(
        "nix",
        &["eval", "--raw", &format!("{installable}.drvPath")],
        b"",
    )?);
    // `build` is reached through `locket ssh` alone: the derivation's closure goes over it as an
    // export, which the builder imports as a trusted user.
    let export = format!(
        "set -o pipefail; nix-store --export $(nix-store -qR {drv}) | locket ssh build -- nix-store --import >/dev/null"
    );
    run("bash", &["-c", &export], b"")?;
    let name = drv
        .trim_start_matches("/nix/store/")
        .trim_end_matches(".drv");
    let script = format!(
        "set -e; mkdir -p ~/{ROOTS}; nix-store --realise {drv} --add-root ~/{ROOTS}/{name} --quiet >/dev/null; readlink -f ~/{ROOTS}/{name}; cd ~/{ROOTS} && ls -t | tail -n +5 | xargs rm -f"
    );
    let built = stdout(on("build", &["sh", "-c", &script], b"")?);
    built
        .lines()
        .next()
        .map(str::to_owned)
        .ok_or(Error::NotBuilt(drv))
}

/// Streams `output`'s `disk.raw` from `build` to `file` on the Mac, compressed on the way to dev
/// and written under `taskpolicy -b`; a file not of the image's size is not kept. The Mac keeps
/// the two images used last.
fn copy(output: &str, file: &str) -> Result<(), Error> {
    let disk = format!("{output}/disk.raw");
    let size = stdout(on("build", &["stat", "-c", "%s", &disk], b"")?);
    let receive = format!(
        "set -e; mkdir -p {MAC}/image; taskpolicy -b sh -c \"cat > {file}.part\"; [ $(stat -f %z {file}.part) = {size} ] || {{ rm -f {file}.part; echo not {size} bytes >&2; exit 1; }}; mv {file}.part {file}; cd {MAC}/image && ls -t *.raw | tail -n +3 | xargs rm -f"
    );
    let pipeline = format!(
        "set -o pipefail; locket ssh build -- zstd -T0 -1 -q -c {disk} | zstd -d -q -c | locket ssh laptop -- sh -c '{receive}'"
    );
    let status = Command::new("bash")
        .args(["-c", &pipeline])
        .status()
        .map_err(|source| Error::Spawn {
            command: pipeline.clone(),
            source,
        })?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::Copy {
            image: output.to_owned(),
            status,
        })
    }
}

/// A command's standard output, trimmed.
fn stdout(output: std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}
