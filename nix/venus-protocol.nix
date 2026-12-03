# Venus's protocol, which Mesa's guest driver and virglrenderer's renderer each take as the Meson
# subproject `subprojects/venus-protocol-1.1.3`.
{ fetchFromGitLab }:
fetchFromGitLab {
  domain = "gitlab.freedesktop.org";
  owner = "virgl";
  repo = "venus-protocol";
  rev = "v1.1.3";
  hash = "sha256-epSb26uLAbHYBDr+ju6rzFu4ozD/LUpRuou6hA/BFRM=";
}
