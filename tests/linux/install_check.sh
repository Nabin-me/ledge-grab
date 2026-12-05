#!/usr/bin/env bash
# Install, set up, sign in, remove: checks a Ledge Grab Linux package end to end.
#   sudo tests/linux/install_check.sh deb ledge-grab_X_amd64.deb OUTDIR
#   sudo tests/linux/install_check.sh tar LedgeGrab-X-linux-x64.tar.gz OUTDIR
# Runs as root (apt needs it); every user step runs as TEST_USER (default
# SUDO_USER) with a fresh HOME under OUTDIR, so it starts from a clean account.
# "Sign-in" is a new headless GNOME Shell session reading that user's settings:
# Wayland first, then X11. It checks the extension is active, starts the app
# the way the autostart entry says, and takes a screenshot with no prompt.
# Keyboard shortcuts are checked as configured, not pressed: there is no
# gnome-settings-daemon in a headless session.
# Prints PASS/FAIL lines; exit status is the number of failures.
set -u
kind=$1; pkg=$(readlink -f "$2"); out=$(mkdir -p "$3" && readlink -f "$3")
user=${TEST_USER:-${SUDO_USER:-}}
here=$(dirname "$(readlink -f "$0")")
[ "$(id -u)" = 0 ] && [ -n "$user" ] || { echo "run as root, with TEST_USER set or through sudo"; exit 2; }
UUID=ledge-grab@ledgegrab; APP=org.ledgegrab.LedgeGrab
K=org.gnome.settings-daemon.plugins.media-keys
KP=/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings
H="$out/home"; rm -rf "$out"; mkdir -p "$H"; chown -R "$user": "$out"
uid=$(id -u "$user")
fails=0
res() { echo "$1"; echo "$1" >> "$out/results.txt"; case "$1" in PASS*) ;; *) fails=$((fails+1)) ;; esac; }
ok() { if eval "$2"; then res "PASS $1"; else res "FAIL $1"; fi; }
as_user() {
  runuser -u "$user" -- env -i HOME="$H" USER="$user" LANG=C.UTF-8 \
    PATH="$H/.local/bin:/usr/local/bin:/usr/bin:/bin" XDG_RUNTIME_DIR="/run/user/$uid" "$@"
}
# gsettings through a private D-Bus session; dconf keeps the values in ~/.config/dconf.
gs() { as_user dbus-run-session -- gsettings "$@" 2>/dev/null; }
has() { python3 "$here/listedit.py" "$1" has "$2"; }

# ── 1. Install ──────────────────────────────────────────────────────────────
if [ "$kind" = deb ]; then
  DEBIAN_FRONTEND=noninteractive apt-get install -y "$pkg" > "$out/apt-install.log" 2>&1; rc=$?
  ok "deb: apt installs the package" '[ $rc = 0 ] && dpkg -s ledge-grab 2>/dev/null | grep -q "^Status: install ok installed"'
  ok "deb: binary, setup, launcher, icon and extension are in /usr" \
    '[ -x /usr/bin/ledge-grab ] && [ -x /usr/bin/ledge-grab-setup ] && [ -f /usr/share/applications/$APP.desktop ] && [ -f /usr/share/icons/hicolor/512x512/apps/$APP.png ] && [ -f /usr/share/gnome-shell/extensions/$UUID/metadata.json ]'
  setup_cmd=/usr/bin/ledge-grab-setup; bin=/usr/bin/ledge-grab; installed_setup=/usr/bin/ledge-grab-setup
else
  as_user mkdir -p "$H/Downloads"; as_user tar -xzf "$pkg" -C "$H/Downloads"
  dir=$(ls -d "$H"/Downloads/LedgeGrab-*-linux-x64 2>/dev/null | head -1)
  ok "tar: unpacks ledge-grab, ledge-grab-setup and the extension" '[ -x "$dir/ledge-grab" ] && [ -x "$dir/ledge-grab-setup" ] && [ -d "$dir/$UUID" ]'
  setup_cmd="$dir/ledge-grab-setup"; bin="$H/.local/bin/ledge-grab"; installed_setup="$H/.local/bin/ledge-grab-setup"
fi

# ── 2. Per-user setup ───────────────────────────────────────────────────────
as_user env LEDGE_GRAB_SETUP_NO_LAUNCH=1 dbus-run-session -- "$setup_cmd" > "$out/setup.log" 2>&1; rc=$?
ok "setup exits cleanly" '[ $rc = 0 ]'
ext=$(gs get org.gnome.shell enabled-extensions); keys=$(gs get $K custom-keybindings)
rb=$(gs get "$K.custom-keybinding:$KP/ledge-grab-region/" binding); rc_=$(gs get "$K.custom-keybinding:$KP/ledge-grab-region/" command)
sb=$(gs get "$K.custom-keybinding:$KP/ledge-grab-screen/" binding); sc=$(gs get "$K.custom-keybinding:$KP/ledge-grab-screen/" command)
ok "setup enables the extension: $ext" 'has "$ext" $UUID'
ok "setup adds Region $rb -> $rc_" 'has "$keys" $KP/ledge-grab-region/ && [ "$rb" = "'"'<Control><Shift>s'"'" ] && [ "$rc_" = "'"'$bin --region'"'" ]'
ok "setup adds Screen $sb -> $sc" 'has "$keys" $KP/ledge-grab-screen/ && [ "$sb" = "'"'<Control>Print'"'" ] && [ "$sc" = "'"'$bin --screen'"'" ]'
auto="$H/.config/autostart/$APP.desktop"
ok "setup adds an autostart entry for $bin" '[ -f "$auto" ] && grep -qx "Exec=$bin" "$auto"'
grep -q "^TryExec=" "$auto" 2>/dev/null || echo "INFO the autostart entry has no TryExec (packages before 0.1.4)" | tee -a "$out/results.txt"
if [ "$kind" = tar ]; then
  ok "tar: setup installs binary, extension, launcher and icon into ~/.local" \
    '[ -x "$bin" ] && [ -f "$H/.local/share/gnome-shell/extensions/$UUID/metadata.json" ] && grep -qx "Exec=$bin" "$H/.local/share/applications/$APP.desktop" && [ -f "$H/.local/share/icons/hicolor/512x512/apps/$APP.png" ]'
fi

# ── 3. Sign in twice: Wayland, then X11 ─────────────────────────────────────
helper="$H/.local/share/gnome-shell/extensions/lg-test-helper@ledgegrab"
mkdir -p "$helper"; cp -r "$here/lg-test-helper@ledgegrab/." "$helper/"; chown -R "$user": "$H"
signin() { # signin wayland|x11 N
  local m=$1 n=$2 log="$out/signin-$1.log" st ledge shots
  as_user env LG_KEEP_EXTENSIONS=1 TEST_BIN="$bin" AUTO="$auto" OUT="$out" HERE="$here" UUID="$UUID" \
    timeout 150 bash "$here/session.sh" "$m" bash "$here/install_signin.sh" > "$log" 2>&1
  st=$(sed -n 's/^ext-state //p' "$log"); epath=$(sed -n 's/^ext-path //p' "$log" | sed "s|$H|~|"); ledge=$(sed -n 's/^ledge //p' "$log"); shots=$(sed -n 's/^shots //p' "$log")
  ok "$m sign-in $n: extension running from ${epath:-?} (Shell state ${st:-unknown}; 1 = enabled)" '[ "$st" = 1 ]'
  ok "$m sign-in $n: the autostart command opens the ledge (${ledge:-no window})" '[ -n "$ledge" ]'
  ok "$m sign-in $n: screenshot with no prompt; ${shots:-0} kept" '[ "${shots:-0}" -ge '"$n"' ] && grep -q "^log captured" "$log" && ! grep -q "^log .*using the portal" "$log"'
}
signin wayland 1
signin x11 2
rm -rf "$helper"

# ── 4. Remove ───────────────────────────────────────────────────────────────
as_user dbus-run-session -- "$installed_setup" --remove > "$out/remove.log" 2>&1; rc=$?
ok "setup --remove exits cleanly" '[ $rc = 0 ]'
ext=$(gs get org.gnome.shell enabled-extensions); keys=$(gs get $K custom-keybindings)
rb=$(gs get "$K.custom-keybinding:$KP/ledge-grab-region/" binding)
ok "--remove disables the extension: $ext" '! has "$ext" $UUID'
ok "--remove deletes both shortcuts: $keys" '! has "$keys" $KP/ledge-grab-region/ && ! has "$keys" $KP/ledge-grab-screen/ && [ "$rb" = "'"''"'" ]'
ok "--remove deletes the autostart entry" '[ ! -e "$auto" ]'
ok "--remove keeps the screenshots in Pictures/Ledge Grab" '[ "$(find "$H/Pictures/Ledge Grab" -name "*.png" 2>/dev/null | wc -l)" -ge 2 ]'
if [ "$kind" = deb ]; then
  DEBIAN_FRONTEND=noninteractive apt-get purge -y ledge-grab > "$out/apt-purge.log" 2>&1
  ok "deb: apt purge removes the package" '! dpkg -s ledge-grab > /dev/null 2>&1'
  left=$(find /usr /etc /opt \( -iname "*ledge*grab*" -o -iname "*ledgegrab*" \) 2>/dev/null | head -5 | tr '\n' ' ')
  ok "deb: nothing left in /usr, /etc or /opt (${left:-none})" '[ -z "$left" ]'
else
  left=$(find "$H/.local/bin" "$H/.local/share/gnome-shell" "$H/.local/share/applications" "$H/.local/share/icons" "$H/.config/autostart" \
    \( -iname "*ledge*grab*" -o -iname "*ledgegrab*" \) 2>/dev/null | head -5 | tr '\n' ' ')
  ok "tar: no binary, extension, launcher, icon or autostart left (${left:-none})" '[ -z "$left" ]'
fi
kept=$(find "$H" -path "$H/Downloads" -prune -o -path "$H/Pictures" -prune -o \( -iname "*ledge*grab*" -o -iname "*ledgegrab*" \) -print 2>/dev/null | sed "s|$H|~|" | tr '\n' ' ')
echo "INFO still in the home folder besides Pictures and Downloads: ${kept:-nothing}" | tee -a "$out/results.txt"
exit $fails
