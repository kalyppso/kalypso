#!/bin/sh
# Installs kalypso-tui, KALYPSO's terminal app:
#   curl -fsSL https://raw.githubusercontent.com/kalyppso/kalypso/main/install.sh | sh
# KALYPSO_VERSION=v0.4.0-beta picks a release; KALYPSO_INSTALL_DIR picks the folder (~/.local/bin).
set -eu

repo=kalyppso/kalypso
dir=${KALYPSO_INSTALL_DIR:-$HOME/.local/bin}

case "$(uname -s)" in
  Linux) os=linux ;;
  Darwin) os=macos ;;
  *) echo "kalypso-tui runs on Linux and macOS; on Windows, use WSL." >&2; exit 1 ;;
esac
case "$(uname -m)" in
  x86_64 | amd64) arch=x86_64 ;;
  arm64 | aarch64) arch=arm64 ;;
  *) echo "No kalypso-tui build for $(uname -m)." >&2; exit 1 ;;
esac

# The newest release, betas included (GitHub's "latest" skips pre-releases).
tag=${KALYPSO_VERSION:-$(curl -fsSL "https://api.github.com/repos/$repo/releases?per_page=1" | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -n 1)}
[ -n "$tag" ] || { echo "Could not find a KALYPSO release." >&2; exit 1; }

name="kalypso-tui-$os-$arch.tar.gz"
url="https://github.com/$repo/releases/download/$tag/$name"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

echo "Downloading kalypso-tui $tag for $os-$arch"
curl -fsSL "$url" -o "$tmp/$name"
curl -fsSL "$url.sha256" -o "$tmp/$name.sha256"
want=$(cut -d ' ' -f 1 "$tmp/$name.sha256")
if command -v sha256sum >/dev/null 2>&1; then got=$(sha256sum "$tmp/$name" | cut -d ' ' -f 1); else got=$(shasum -a 256 "$tmp/$name" | cut -d ' ' -f 1); fi
[ "$want" = "$got" ] || { echo "Checksum mismatch for $name; not installing." >&2; exit 1; }

tar -xzf "$tmp/$name" -C "$tmp"
mkdir -p "$dir"
install -m 0755 "$tmp/kalypso-tui" "$dir/kalypso-tui"
echo "Installed $dir/kalypso-tui"
case ":$PATH:" in
  *":$dir:"*) ;;
  *) echo "Add $dir to your PATH, e.g.: echo 'export PATH=\"$dir:\$PATH\"' >> ~/.profile" ;;
esac
echo "Run: kalypso-tui"
