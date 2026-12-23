# copy.sh <image> <directory> <file>: puts <image>/disk.raw at <file> of the Mac's <directory>, unless it is
# there, and removes all but the two images used last. The flake of the Mac's `source` has its zstd.
set -eu
image=$1 directory=$2 file=$3
mac() { locket run laptop "cd $directory && mkdir -p image && $1"; }
mac "touch -c $file && [ -e $file ]" </dev/null && exit 0
unpack=$(mac 'nix build --no-link --print-out-paths --inputs-from path:$PWD/source nixpkgs#zstd.bin' </dev/null)
[ -n "$unpack" ]
nix shell --inputs-from "${FLAKE:-.}" nixpkgs#zstd -c zstd -3 -T4 -q -c "$image/disk.raw" |
  mac "$unpack/bin/zstd -d -q -f --sparse -o $file.part && mv $file.part $file && ls -t image/*.raw | tail -n +3 | xargs rm -f"
