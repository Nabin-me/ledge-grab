#!/usr/bin/env bash
# Build the GNOME release: LedgeGrab-<v>-linux-x64.tar.gz and ledge-grab_<v>_amd64.deb
#   packaging/linux-gnome/build.sh [OUT_DIR]
# Needs cargo, libgtk-4-dev and dpkg-deb. Build on Ubuntu 24.04 (GTK 4.14, glibc 2.39)
# so the binary runs there and on anything newer.
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
out="${1:-$root/dist}"
pkg="$root/packaging/linux-gnome"
v="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)"
UUID=ledge-grab@ledgegrab
APP=org.ledgegrab.LedgeGrab
mkdir -p "$out"
(cd "$root" && cargo build --release --locked)
bin="${CARGO_TARGET_DIR:-$root/target}/release/ledge-grab"

# Tarball: unpack anywhere, run ./ledge-grab-setup.
name="LedgeGrab-$v-linux-x64"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
t="$stage/$name"
mkdir -p "$t"
install -m755 "$bin" "$pkg/ledge-grab-setup" "$t/"
cp -r "$root/gnome/$UUID" "$t/"
install -m644 "$pkg/$APP.desktop" "$t/"
install -m644 "$root/assets/brand/ledge-grab.png" "$t/$APP.png"
install -m644 "$root/LICENSE" "$t/LICENSE.txt"
install -m644 "$root/assets/OFL.txt" "$t/LICENSE-FONT.txt"
sed "s/@VERSION@/$v/" "$pkg/README.txt" > "$t/README.txt"
tar -C "$stage" -czf "$out/$name.tar.gz" "$name"

# .deb: system-wide files; each user then runs ledge-grab-setup once.
d="$stage/deb"
install -Dm755 "$bin" "$d/usr/bin/ledge-grab"
install -Dm755 "$pkg/ledge-grab-setup" "$d/usr/bin/ledge-grab-setup"
install -Dm644 "$pkg/$APP.desktop" "$d/usr/share/applications/$APP.desktop"
install -Dm644 "$root/assets/brand/ledge-grab.png" "$d/usr/share/icons/hicolor/512x512/apps/$APP.png"
mkdir -p "$d/usr/share/gnome-shell/extensions"
cp -r "$root/gnome/$UUID" "$d/usr/share/gnome-shell/extensions/"
install -Dm644 "$root/LICENSE" "$d/usr/share/doc/ledge-grab/copyright"
sed "s/@VERSION@/$v/" "$pkg/README.txt" > "$d/usr/share/doc/ledge-grab/README.txt"
mkdir -p "$d/DEBIAN"
sed "s/@VERSION@/$v/" "$pkg/control" > "$d/DEBIAN/control"
dpkg-deb --root-owner-group --build "$d" "$out/ledge-grab_${v}_amd64.deb" >/dev/null
(cd "$out" && sha256sum "$name.tar.gz" "ledge-grab_${v}_amd64.deb" > SHA256SUMS-linux.txt)
ls -l "$out"
