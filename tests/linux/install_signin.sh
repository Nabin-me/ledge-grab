#!/usr/bin/env bash
# One sign-in for install_check.sh; runs inside session.sh as the test user.
# Needs TEST_BIN, AUTO (the autostart entry), OUT, HERE and UUID.
# org.gnome.Shell.Extensions state: 1 enabled (running), 2 disabled, 3 error,
# 4 out of date, 6 initialized but not running.
info=$(gdbus call --session --dest org.gnome.Shell --object-path /org/gnome/Shell   --method org.gnome.Shell.Extensions.GetExtensionInfo "$UUID" 2>/dev/null)
st=$(echo "$info" | grep -o "'state': <[0-9]*" | grep -o "[0-9]*$")
echo "ext-path $(echo "$info" | grep -o "'path': <'[^']*" | sed "s/.*<'//")"
echo "ext-state $st"
exec_line=$(sed -n 's/^Exec=//p' "$AUTO")
export LEDGE_GRAB_LOG="$OUT/app-$LG_MODE.log"
setsid $exec_line > /dev/null 2>&1 < /dev/null &
for _ in $(seq 1 80); do
  [ -n "$(python3 "$HERE/lgctl.py" rect "Ledge Grab")" ] && break
  sleep 0.1
done
echo "ledge $(python3 "$HERE/lgctl.py" rect "Ledge Grab")"
"$TEST_BIN" --screen
sleep 3
grep -E "captured|using the portal|failed" "$LEDGE_GRAB_LOG" | tail -2 | sed 's/^/log /'
echo "shots $(find "$HOME/Pictures/Ledge Grab" -name '*.png' 2>/dev/null | wc -l)"
"$TEST_BIN" --quit
sleep 1
