//! The test guest's image on the Mac: a `gputest-image` output, built here and copied once per store path
//! to `image/<hash>.raw` of the Mac's directory ([`MAC`]).

use crate::session::{Error, MAC, run};

/// The Mac's file, below [`MAC`], of the image that `installable` names: a flake output such as
/// `.#gputest-image`, or an image's store path. The Mac keeps the one used last.
pub fn place(installable: &str) -> Result<String, Error> {
    let built = run(
        "nix",
        &["build", "--no-link", "--print-out-paths", installable],
        b"",
    )?;
    let output = String::from_utf8_lossy(&built.stdout).trim().to_owned();
    let hash = output
        .strip_prefix("/nix/store/")
        .and_then(|name| name.get(..32))
        .ok_or_else(|| Error::NotStorePath(output.clone()))?;
    let file = format!("image/{hash}.raw");
    let shell = include_str!("../mac/copy.sh");
    run("sh", &["-c", shell, "copy.sh", &output, MAC, &file], b"")?;
    Ok(file)
}
