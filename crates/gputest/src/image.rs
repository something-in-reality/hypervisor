//! The test guest's image on the Mac: a `gputest-image` output, built on `build` and kept there
//! by a garbage-collector root, copied once per store path to [`MAC`]`/image/<hash>.raw`.

use std::process::Command;

use crate::session::{Error, MAC, mac, run};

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
        .ok_or_else(|| Error::Failed {
            command: format!("place {installable}"),
            output: format!("{output} is not a store path"),
        })?;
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
    run(
        "nix",
        &["copy", "--derivation", "--to", "ssh-ng://build", &drv],
        b"",
    )?;
    let name = drv
        .trim_start_matches("/nix/store/")
        .trim_end_matches(".drv");
    let script = format!(
        "set -e; mkdir -p ~/{ROOTS}; nix-store --realise {drv} --add-root ~/{ROOTS}/{name} --quiet >/dev/null; readlink -f ~/{ROOTS}/{name}; cd ~/{ROOTS} && ls -t | tail -n +5 | xargs rm -f"
    );
    let built = stdout(run("ssh", &["build", &script], b"")?);
    built
        .lines()
        .next()
        .map(str::to_owned)
        .ok_or_else(|| Error::Failed {
            command: format!("nix-store --realise {drv}"),
            output: "no output path".into(),
        })
}

/// Streams `output`'s `disk.raw` from `build` to `file` on the Mac, compressed on the way to dev
/// and written under `taskpolicy -b`; a file not of the image's size is not kept. The Mac keeps
/// the two images used last.
fn copy(output: &str, file: &str) -> Result<(), Error> {
    let size = String::from_utf8_lossy(
        &run(
            "ssh",
            &["build", &format!("stat -c %s {output}/disk.raw")],
            b"",
        )?
        .stdout,
    )
    .trim()
    .to_owned();
    let receive = format!(
        "set -e; mkdir -p {MAC}/image; taskpolicy -b sh -c \"cat > {file}.part\"; [ $(stat -f %z {file}.part) = {size} ] || {{ rm -f {file}.part; echo not {size} bytes >&2; exit 1; }}; mv {file}.part {file}; cd {MAC}/image && ls -t *.raw | tail -n +3 | xargs rm -f"
    );
    let pipeline = format!(
        "set -o pipefail; ssh build zstd -T0 -1 -q -c {output}/disk.raw | zstd -d -q -c | belmont ssh laptop -- sh -c '{receive}'"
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
        Err(Error::Failed {
            command: format!("copy {output} to the Mac"),
            output: status.to_string(),
        })
    }
}

/// A command's standard output, trimmed.
fn stdout(output: std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}
