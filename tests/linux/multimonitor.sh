#!/usr/bin/env bash
# Multi-monitor capture check in a headless GNOME Wayland session.
#   multimonitor.sh BIN OUTDIR physical|logical left|above
#   multimonitor.sh BIN OUTDIR x11 single
# Two virtual monitors: Meta-1 1920x1080 at scale 2 (secondary) and Meta-0
# 1280x800 at scale 1 (primary), the secondary to the left of and above the
# primary, or straight above it. Every monitor shows pattern.py. Then:
#   --screen with the pointer on each monitor must save exactly that monitor;
#   a region inside the secondary, and across the seam in both drag directions,
#   must match the pattern pixel for pixel (verify.py);
#   each capture pasted from the clipboard must equal the saved PNG (same.py).
# The x11 form runs on Xvfb, which has a single output: one monitor, the same
# --screen and region checks, no seams.
# Prints PASS/FAIL lines; exit status is the number of failures.
set -u
BIN=$(readlink -f "$1"); OUT=$(mkdir -p "$2" && readlink -f "$2"); MODE=$3; ARR=$4
here=$(dirname "$(readlink -f "$0")")
export BIN OUT MODE ARR here
if [ "$MODE" = logical ]; then export LG_FRACTIONAL=1; fi
export LG_VMON="1280x800 1920x1080" SESSION=wayland
[ "$MODE" = x11 ] && SESSION=x11
# Stage geometry: Meta-1 is 1920x1080 physical, 960x540 logical.
case "$MODE/$ARR" in
  physical/left)  LAYOUT="Meta-1:0:0:2 Meta-0:1920:280:1:primary" ;;
  logical/left)   LAYOUT="Meta-1:0:0:2 Meta-0:960:140:1:primary" ;;
  physical/above) LAYOUT="Meta-1:0:0:2 Meta-0:300:1080:1:primary" ;;
  logical/above)  LAYOUT="Meta-1:0:0:2 Meta-0:200:540:1:primary" ;;
  *)              LAYOUT="" ;;
esac
export LAYOUT SESSION
bash "$here/session.sh" $SESSION bash -c '
fails=0
ctl() { python3 "$here/lgctl.py" "$@"; }
res() { echo "$1"; case "$1" in PASS*) ;; *) fails=$((fails+1)) ;; esac; }
[ -n "$LAYOUT" ] && { python3 "$here/monitors.py" apply $LAYOUT >/dev/null; sleep 1; }
python3 "$here/monitors.py" json > "$OUT/layout.json"
python3 "$here/pattern.py" "$OUT/info.json" > "$OUT/pattern.log" 2>&1 & sleep 8
export XDG_DATA_HOME="$OUT/data" XDG_CONFIG_HOME="$OUT/cfg" LEDGE_GRAB_LOG="$OUT/app.log"
mkdir -p "$OUT/cfg" "$OUT/pics"; echo "XDG_PICTURES_DIR=\"$OUT/pics\"" > "$OUT/cfg/user-dirs.dirs"
"$BIN" > "$OUT/stderr.log" 2>&1 & sleep 3
python3 "$here/grab.py" "$OUT/desktop.png"
# Stage rectangles of both monitors.
read -r SX SY SW SH PX PY PW PH < <(python3 -c "
import json; l={m[\"connector\"]: m for m in json.load(open(\"$OUT/layout.json\"))}
p=[m for m in l.values() if m[\"primary\"]][0]; s=l.get(\"Meta-1\", p); print(s[\"x\"],s[\"y\"],s[\"w\"],s[\"h\"],p[\"x\"],p[\"y\"],p[\"w\"],p[\"h\"])")
echo "layout $MODE/$ARR: secondary $SW x$SH at $SX,$SY; primary $PW x$PH at $PX,$PY"
echo "ledge: $(ctl rect "Ledge Grab")"
last() { find "$OUT/pics" -name "*.png" -newer "$OUT/mark" | sort | tail -1; }
paste_check() { # compare the clipboard with the file just saved
  rm -rf "$OUT/paste"; mkdir -p "$OUT/paste"
  python3 "$here/paste_target.py" "$OUT/paste" > /dev/null 2>&1 & t=$!; sleep 2
  ctl focus "Paste Target" > /dev/null; sleep 0.3; touch "$OUT/paste/req"; sleep 2
  kill $t 2>/dev/null; wait $t 2>/dev/null
  if [ -f "$OUT/paste/paste-1.png" ]; then res "$(python3 "$here/same.py" "$1" "$OUT/paste/paste-1.png" | sed "s/^\(....\)/\1 clipboard =/")"
  else res "FAIL clipboard: nothing pasted ($(cat "$OUT/paste/pastes.log" 2>/dev/null))"; fi
  sleep 1
}
check() { # name L T R B
  local f; f=$(last)
  if [ -z "$f" ]; then res "FAIL $1: no file"; return; fi
  cp "$f" "$OUT/$1.png"
  res "$(python3 "$here/verify.py" "$f" "$OUT/layout.json" "$OUT/info.json" $2 $3 $4 $5 2 | sed "s/^\(....\)/\1 $1:/")"
  paste_check "$f"
}
shoot() { touch "$OUT/mark"; sleep 1.1; "$BIN" "$@"; }
# --screen on each monitor.
if [ "$SESSION" = wayland ]; then
ctl move $((SX+SW/2)) $((SY+SH/2)); shoot --screen; sleep 3
check screen-secondary $SX $SY $((SX+SW)) $((SY+SH))
fi
ctl move $((PX+PW/2)) $((PY+PH/2)); shoot --screen; sleep 3
check screen-primary $PX $PY $((PX+PW)) $((PY+PH))
# Regions. A is on the secondary near the seam, B on the primary.
if [ "$ARR" = left ]; then
  AX=$((SX+SW-SW/6)); AY=$((PY+PH/8)); BX=$((PX+PW/5)); BY=$((PY+PH/3))
else
  AX=$((PX+PW/4)); AY=$((SY+SH-SH/6)); BX=$((PX+PW/2)); BY=$((PY+PH/5))
fi
IX0=$((SX+SW/5)); IY0=$((SY+SH/5)); IX1=$((SX+SW/2)); IY1=$((SY+SH/2))
region() { # name x0 y0 x1 y1
  shoot --region; sleep 2.5
  [ "$1" = seam-a-to-b ] && python3 "$here/grab.py" "$OUT/picker.png"
  ctl drag $2 $3 $4 $5; sleep 3
  local l t r b
  l=$(( $2<$4 ? $2 : $4 )); r=$(( $2<$4 ? $4 : $2 )); t=$(( $3<$5 ? $3 : $5 )); b=$(( $3<$5 ? $5 : $3 ))
  check "$1" $l $t $r $b
}
region inside-secondary $IX0 $IY0 $IX1 $IY1
if [ "$SESSION" = wayland ]; then
region seam-a-to-b $AX $AY $BX $BY
region seam-b-to-a $BX $BY $AX $AY
else
region region-b-to-a $((PX+PW*3/4)) $((PY+PH*3/4)) $((PX+PW/3)) $((PY+PH/3))
fi
# The multi-window picker closes all siblings but calls the ledge restore once.
count() { grep -c -- "$1" "$OUT/app.log" || true; }
wait_next() {
  local pattern=$1 old=$2
  for _ in $(seq 1 80); do
    [ "$(count "$pattern")" -gt "$old" ] && return 0
    sleep 0.1
  done
  return 1
}
cancel_picker() { # key, monitor point (focus a specific picker window, not a click)
  local key=$1 x=$2 y=$3 saves opens cancels busy windows pngs
  saves=$(count "^captured "); opens=$(count "region picker open")
  pngs=$(find "$OUT/pics" -type f -name "*.png" | wc -l)
  cancels=$(count "^region canceled"); busy=$(count "^capture already under way")
  "$BIN" --region
  wait_next "region picker open" "$opens" || { res "FAIL $key: picker did not open"; return; }
  sleep 0.3
  windows=$(ctl eval "global.get_window_actors().filter(a => a.meta_window.get_title() === \"Ledge Grab region\").length")
  if [ "$SESSION" = wayland ]; then
    [ "$windows" = 2 ] || res "FAIL $key: expected two picker windows, found $windows"
  fi
  "$BIN" --region
  wait_next "^capture already under way" "$busy" || res "FAIL $key: second trigger bypassed the busy guard"
  sleep 0.3
  if [ "$(ctl eval "const w = global.get_window_actors().map(a => a.meta_window).find(w => {const r=w.get_frame_rect(); return w.get_title() === \"Ledge Grab region\" && $x >= r.x && $x < r.x+r.width && $y >= r.y && $y < r.y+r.height}); if(w) w.activate(global.get_current_time()); !!w")" != True ]; then
    res "FAIL $key: no picker at the requested monitor"
  fi
  if [ "$key" = Escape ]; then
    ctl key Escape
  else
    ctl eval "K.notify_keyval(Clutter.CURRENT_TIME, Clutter.KEY_Alt_L, Clutter.KeyState.PRESSED); try { K.notify_keyval(Clutter.CURRENT_TIME, Clutter.KEY_F4, Clutter.KeyState.PRESSED); K.notify_keyval(Clutter.CURRENT_TIME, Clutter.KEY_F4, Clutter.KeyState.RELEASED); } finally { K.notify_keyval(Clutter.CURRENT_TIME, Clutter.KEY_Alt_L, Clutter.KeyState.RELEASED); } 1" >/dev/null
  fi
  wait_next "^region canceled" "$cancels" || { res "FAIL $key: no cancel callback"; return; }
  sleep 0.3
  if [ "$(count "^region canceled")" = "$((cancels+1))" ] &&
     [ "$(count "^captured ")" = "$saves" ] &&
     [ "$(find "$OUT/pics" -type f -name "*.png" | wc -l)" = "$pngs" ] &&
     [ -n "$(ctl rect "Ledge Grab")" ] &&
     [ "$(ctl eval "global.get_window_actors().filter(a => a.meta_window.get_title() === \"Ledge Grab region\").length")" = 0 ]; then
    res "PASS $key: one cancel, no capture, both picker and ledge restored"
  else
    res "FAIL $key: extra cancel, unexpected capture, or incorrect window state"
  fi
}
cancel_picker Escape $((PX+PW/2)) $((PY+PH/2))
cancel_picker Alt+F4 $((SX+SW/2)) $((SY+SH/2))
saves=$(count "^captured ")
"$BIN" --screen
if wait_next "^captured " "$saves" && [ "$(count "^captured ")" = "$((saves+1))" ]; then
  res "PASS capture works after picker cancellation"
else
  res "FAIL capture did not recover after picker cancellation"
fi
grep -E "screen:|region |captured" "$OUT/app.log" | sed "s/^/  log: /"
exit $fails
'
