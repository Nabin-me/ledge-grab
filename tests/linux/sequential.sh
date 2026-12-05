#!/usr/bin/env bash
# Sequential Copy order, proved by pixels. Inside a session:
#   session.sh wayland|x11 tests/linux/sequential.sh BIN OUTDIR
# Captures three different regions of pattern.py (A, B, C, oldest first), picks
# the three shelf tiles out of display order, starts Sequential Copy and pastes
# three times into another app. Each paste must be one whole capture, checked
# pixel by pixel with verify.py, in shelf display order (newest first: C, B, A),
# and the queue must end after the third. Prints PASS/FAIL lines.
set -u
bin="$1"; out="$2"; here="$(cd "$(dirname "$0")" && pwd)"
rm -rf "$out"; mkdir -p "$out/data" "$out/config" "$out/pics" "$out/paste"
ctl() { python3 "$here/lgctl.py" "$@"; }
shot() { python3 "$here/grab.py" "$out/$1.png"; }
fails=0
res() { echo "$1"; echo "$1" >> "$out/results.txt"; case "$1" in PASS*) ;; *) fails=$((fails+1)) ;; esac; }
wait_for() { for _ in $(seq 1 "${3:-80}"); do grep -q -- "$2" "$1" 2>/dev/null && return 0; sleep 0.1; done; return 1; }
spot() { awk -v b="$1" '$1==b {printf "%d %d\n", $2+$4/2, $3+$5/2}' "$out/spots"; }
ledge() { read -r lx ly lw lh _ < <(ctl rect "Ledge Grab"); }
click_spot() { ledge; local sx sy; read -r sx sy < <(spot "$1"); [ -n "${sx:-}" ] || return 1; ctl click $(( lx + sx )) $(( ly + sy )); sleep 0.35; }
hover() { ledge; ctl move $(( lx + lw / 2 )) $(( ly + 4 )); wait_for "$out/spots" "^view Shelf" 30; sleep 0.3; }
tiles() { awk '$1 ~ /^Tile/ {print $1}' "$out/spots"; }

python3 "$here/monitors.py" json > "$out/layout.json" 2>/dev/null || echo '[]' > "$out/layout.json"
python3 "$here/pattern.py" "$out/info.json" > "$out/pattern.log" 2>&1 & sleep 6
# X11 has no DisplayConfig layout here; describe the single screen from pattern.py.
python3 - "$out" <<'PY'
import json, sys
o = sys.argv[1]; lay = json.load(open(o + "/layout.json")); info = json.load(open(o + "/info.json"))
if not lay or {m["connector"] for m in lay} != {m["connector"] for m in info}:
    lay = [{"connector": m["connector"], "x": m["x"], "y": m["y"], "w": m["dw"], "h": m["dh"], "dev": 1.0, "scale": 1.0, "primary": i == 0} for i, m in enumerate(info)]
    json.dump(lay, open(o + "/layout.json", "w"))
PY
export XDG_DATA_HOME="$out/data" XDG_CONFIG_HOME="$out/config" LEDGE_GRAB_LOG="$out/app.log" LEDGE_GRAB_SPOTS="$out/spots"
echo "XDG_PICTURES_DIR=\"$out/pics\"" > "$out/config/user-dirs.dirs"
"$bin" > "$out/stderr.log" 2>&1 & sleep 3
# A, B, C: three regions with different sizes and places.
declare -A R=([A]="100 120 400 320" [B]="500 200 900 450" [C]="200 450 700 750")
n=0
for k in A B C; do
  n=$((n+1)); "$bin" --region
  for _ in $(seq 1 100); do [ -n "$(ctl rect "Ledge Grab region")" ] && break; sleep 0.1; done; sleep 0.8
  ctl drag ${R[$k]}; wait_for "$out/app.log" "captured .* as $n;" 60; sleep 1.2
done
sleep 1.5; shot 01-rest-three-dots
hover
mapfile -t T < <(tiles)
res "$( [ ${#T[@]} = 3 ] && echo PASS || echo FAIL ) shelf shows 3 tiles (${T[*]})"
shot 02-shelf
# Pick out of display order: third, first, second.
for i in 2 0 1; do click_spot "${T[$i]}"; done
shot 03-shelf-picked
click_spot Sequential
res "$(wait_for "$out/app.log" "^queue start" && echo PASS || echo FAIL) Sequential Copy starts ($(grep -o 'queue start .*' "$out/app.log"))"
sleep 0.5; shot 04-queue-1-of-3
python3 "$here/paste_target.py" "$out/paste" > "$out/target.log" 2>&1 & sleep 2
for i in 1 2 3; do
  ctl focus "Paste Target" > /dev/null; sleep 0.2; touch "$out/paste/req"; wait_for "$out/paste/pastes.log" "^$i " 60
done
res "$(wait_for "$out/app.log" "queue ended: finished" 30 && echo PASS || echo FAIL) queue ends after the third paste"
sleep 0.5; shot 05-after-queue
i=0
for k in C B A; do
  i=$((i+1)); f="$out/paste/paste-$i.png"
  if [ -f "$f" ]; then res "$(python3 "$here/verify.py" "$f" "$out/layout.json" "$out/info.json" ${R[$k]} 2 | sed "s/^\(....\)/\1 paste $i is $k:/")"
  else res "FAIL paste $i: nothing pasted"; fi
done
echo "pastes: $(tr '\n' ' ' < "$out/paste/pastes.log")"
grep -E "queue|copy" "$out/app.log" | sed 's/^/  log: /'
exit $fails
