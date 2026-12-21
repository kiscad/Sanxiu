#!/usr/bin/env bash
# Run a native Wayland client on a throwaway Xvfb-hosted Sway compositor.
# The application, IME and screenshot client never receive an X display.
set -euo pipefail
umask 077
binary=$(realpath "${1:-target/release/writer}")
test -x "$binary"
work=$(mktemp -d /tmp/writer-wayland.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
revision=$(git rev-parse --short HEAD)
hash=$(sha256sum "$binary" | cut -d' ' -f1)
mkdir -p "artifacts/$revision"
out=$(mktemp -d "$PWD/artifacts/$revision/wayland-${hash:0:8}.XXXXXX")
echo "Wayland evidence $out"
mkdir "$work"/{home,vault,tmp,data,state,cache,config,runtime}
cp "$binary" "$work/writer"
sha256sum "$work/writer" | grep -q "^$hash "
printf '%s\n' "$hash" >"$out/writer.sha256"
if ! env -i PATH="${WAYLAND_TEST_PATH:-/usr/bin:/bin}" LD_LIBRARY_PATH="${WAYLAND_TEST_LIB:-}" \
    HOME="$work/home" SANXIU_PROFILE=daily WRITER_DATA_DIR="$work/vault" TMPDIR="$work/tmp" \
    XDG_DATA_HOME="$work/data" XDG_CONFIG_HOME="$work/config" XDG_CACHE_HOME="$work/cache" \
    XDG_STATE_HOME="$work/state" XDG_RUNTIME_DIR="$work/runtime" \
    XDG_SESSION_TYPE=wayland XDG_CURRENT_DESKTOP=sway LANG=C.UTF-8 \
    VK_DRIVER_FILES="${WAYLAND_TEST_ICD:-/usr/share/vulkan/icd.d/lvp_icd.json}" \
    WAYLAND_TEST_CANDIDATES="${WAYLAND_TEST_CANDIDATES:-0}" \
    LIBGL_ALWAYS_SOFTWARE=1 WORK="$work" EVIDENCE="$out" \
    dbus-run-session -- bash --noprofile --norc -seu 2>"$work/session.log" <<'SMOKE'
set -o pipefail
cd "$WORK"
for tool in Xvfb sway swaymsg xdotool fcitx5 fcitx5-remote grim python3; do
    command -v "$tool" >/dev/null || { echo "Missing $tool" >&2; exit 1; }
done
cat > sway.conf <<'EOS'
xwayland disable
default_border none
focus_follows_mouse no
output * scale 1
# Cold loading of Fcitx's pinyin helper can delay the first key release.
input type:keyboard repeat_delay 30000
EOS
mkdir -p "$XDG_CONFIG_HOME/fcitx5"
cat > "$XDG_CONFIG_HOME/fcitx5/profile" <<'PROFILE'
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=pinyin

[Groups/0/Items/0]
Name=keyboard-us
Layout=

[Groups/0/Items/1]
Name=pinyin
Layout=

[GroupOrder]
0=Default
PROFILE
Xvfb -displayfd 3 -screen 0 1600x1000x24 -nolisten tcp 3>display >xvfb.log 2>&1 &
xvpid=$!
cleanup() {
    for id in ${app:-} ${fcitx:-} ${swaypid:-} "$xvpid"; do
        kill "$id" 2>/dev/null || true
        wait "$id" 2>/dev/null || true
    done
}
trap cleanup EXIT
for i in {1..60}; do [ -s display ] && break || sleep .1; done
outer=:$(cat display)
[[ "$outer" =~ ^:[0-9]+$ ]] && kill -0 "$xvpid" || exit 1
env DISPLAY="$outer" WLR_BACKENDS=x11 WLR_X11_OUTPUTS=1 WLR_RENDERER=pixman \
    sway -d -c "$WORK/sway.conf" >sway.log 2>&1 &
swaypid=$!
for i in {1..60}; do [ -S "$XDG_RUNTIME_DIR/wayland-1" ] && break || sleep .1; done
WAYLAND_DISPLAY=$(find "$XDG_RUNTIME_DIR" -type s -name 'wayland-*' -printf '%f' | head -1)
SWAYSOCK=$(find "$XDG_RUNTIME_DIR" -type s -name 'sway-ipc*' | head -1)
export WAYLAND_DISPLAY SWAYSOCK
test -n "$WAYLAND_DISPLAY" && test -S "$SWAYSOCK" || exit 1
outer_input() { kill -0 "$xvpid"; env DISPLAY="$outer" xdotool "$@"; }
window=$(outer_input search --onlyvisible --name '.*' | tail -1)
outer_input windowsize "$window" 1360 840
outer_input windowfocus "$window"
output=$(swaymsg -t get_outputs -r | python3 -c 'import json,sys;print(json.load(sys.stdin)[0]["name"])')
env WAYLAND_DEBUG=1 fcitx5 --disable=cloudpinyin >fcitx.log 2>&1 &
fcitx=$!
sleep .5
launch_writer() {
    env WAYLAND_DEBUG=1 ./writer >"$1.log" 2>&1 &
    app=$!
    for i in {1..100}; do
        swaymsg -t get_tree -r >tree.json
        grep -q '"shell": "xdg_shell"' tree.json && break || sleep .1
    done
    grep -q '"shell": "xdg_shell"' tree.json
    sleep 1
    grep -Fq 'set_app_id("io.github.kiscad.Sanxiu")' "$1.log"
    grep -Fq 'set_title("Sanxiu")' "$1.log"
}
key() { outer_input key "$@"; }
type_text() { outer_input type --delay 90 "$1"; }
check_shortcut() {
    python3 - "$keys" "$1" <<'PY'
import json,pathlib,stat,sys
path=pathlib.Path(sys.argv[1])
overrides={'search.quick_open':sys.argv[2]} if sys.argv[2] else {}
assert stat.S_IMODE(path.stat().st_mode)==0o600
assert json.loads(path.read_text())=={'version':1,'overrides':overrides}
PY
}
close_writer() {
    key ctrl+w
    for i in {1..70}; do kill -0 "$app" 2>/dev/null || break; sleep .1; done
    if kill -0 "$app" 2>/dev/null; then echo 'close timeout' >&2; exit 1; fi
    wait "$app"
    app=
}
snapshot() {
    sleep .4
    grim "$EVIDENCE/$1.png"
    if [[ $1 == *pre || $1 == preedit ]]; then
        # Older compositors can omit the popup's relative cursor rectangle.
        echo "$1" >>"$EVIDENCE/rects.txt"
        grep -F 'set_cursor_rectangle(' writer.log | tail -1 >>"$EVIDENCE/rects.txt"
        grep -F 'text_input_rectangle(' fcitx.log | tail -1 >>"$EVIDENCE/rects.txt" || true
        grep -E 'wl_surface[@#][0-9]+[.]damage[(]' fcitx.log | tail -1 >>"$EVIDENCE/rects.txt" || true
    fi
    python3 - "$1" "$2" "$3" <<'PY'
import json,os,sqlite3,sys
label,expected_revision,expected_text=sys.argv[1:]
with sqlite3.connect('file:vault/library.sqlite?mode=ro',uri=True) as db:
    rows=db.execute("SELECT s.head_rev,c.source,c.objects_json FROM sheets s JOIN checkpoints c ON c.sheet_id=s.id AND c.rev=s.head_rev WHERE s.head_rev>0").fetchall()
assert len(rows)==1,label
revision,body,objects=rows[0]
assert (revision,body)==(int(expected_revision),expected_text),(label,revision)
payloads=[o['kind'] for o in json.loads(objects)]
if revision>=8:
    assert payloads[0]['Footnote']['body']['source']=='你好',label
if revision>=12:
    assert [c['text'] for c in payloads[1]['Table']['rows'][0][:2]]==['中文','x'],label
with open(os.environ['EVIDENCE']+'/checks.tsv','a') as log:
    print(label,revision,len(payloads),'ok',sep='\t',file=log)
PY
}
# Take a before/after pair at the same revision, then cancel the IME draft.
# The regular smoke test can also run on compositors without popup support.
candidate_pair() {
    fcitx5-remote -s pinyin
    sleep .2
    type_text "$4"
    snapshot "$1-pre" "$2" "$3"
    key Escape
    fcitx5-remote -c
    sleep .15
}
scale_child() {
    [[ $WAYLAND_TEST_CANDIDATES == 1 ]] || return 0
    for factor in 1.25 1.5 2 1; do
        swaymsg output "$output" scale "$factor" >/dev/null
        sleep .45
        snapshot "$1-$factor" "$2" "$3"
        candidate_pair "$1-$factor" "$2" "$3" "$4"
    done
}
launch_writer writer
grim "$EVIDENCE/first.png"
key ctrl+n; sleep .4
type_text abc; snapshot abc 3 abc
# Try to steal Save, then record a free combination while still in the panel.
keys="$XDG_CONFIG_HOME/ulysses-rust/shortcuts.json"
key ctrl+slash; sleep .35; type_text quick; sleep .25; key Return; sleep .2
key ctrl+s; snapshot keys_conflict 3 abc
test ! -e "$keys"
key ctrl+j; snapshot keys_bound 3 abc
check_shortcut Ctrl+J
key Escape; sleep .3
fcitx5-remote -s pinyin; sleep .3
test "$(fcitx5-remote -n)" = pinyin
type_text nihao
# Wait for actual IME preedit on a cold profile. A fixed delay may capture
# only "n" while the dictionary is still loading.
for i in {1..180}; do
    grep -Eq 'preedit_string\("ni ?hao"' writer.log && break
    sleep .1
done
grep -Eq 'preedit_string\("ni ?hao"' writer.log
snapshot preedit 3 abc
key ctrl+j; snapshot preedit_shortcut 3 abc
key space; snapshot commit 4 abc你好
type_text zhong; snapshot cancel_ime 4 abc你好
key Escape; snapshot cancel_done 4 abc你好
fcitx5-remote -c; sleep .3
key ctrl+j; sleep .35; type_text needle; snapshot quick 4 abc你好
key Escape; sleep .4; type_text y; snapshot refocus 5 abc你好y
key ctrl+comma; sleep .3; type_text zx; snapshot settings 5 abc你好y
key Escape; sleep .4; type_text z; snapshot prefsdone 6 abc你好yz
# Open Insert Footnote in the editor's current context menu.
outer_input mousemove 700 110 click 3
sleep .25
outer_input mousemove 755 260 click 1
note='abc你好yz(fn)'
snapshot foot 7 "$note"
key ctrl+j; sleep .2
scale_child foot 7 "$note" nihao
fcitx5-remote -s pinyin; sleep .35
type_text nihao; snapshot footpre 7 "$note"
key space; snapshot footcommit 7 "$note"
fcitx5-remote -c; sleep .3; key ctrl+Return; snapshot footdone 8 "$note"
key Return; sleep .15; key slash; sleep .2
key Return  # Table is the first command in the slash menu.
table=$'abc你好yz(fn)\n(tbl)'
snapshot table 11 "$table"
key ctrl+j; sleep .2
scale_child table 11 "$table" zhongwen
fcitx5-remote -s pinyin; sleep .2
type_text zhongwen; snapshot tablepre 11 "$table"
key space; snapshot tablecommit 11 "$table"
fcitx5-remote -c; sleep .2; key Tab; type_text x; key ctrl+Return
snapshot tabledone 12 "$table"
key ctrl+a; key ctrl+c; sleep .1; key Right
swaymsg workspace number 2 >/dev/null; sleep .6
swaymsg workspace number 1 >/dev/null; sleep .5
type_text e; snapshot refocus_workspace 13 "${table}e"
for factor in 1.25 1.5 2 1; do
    swaymsg output "$output" scale "$factor" >/dev/null
    sleep .45
    swaymsg -t get_outputs -r | python3 -c '
import json,sys
o=json.load(sys.stdin)[0]
assert o["scale"]==float(sys.argv[1])
print(o["scale"],o["rect"]["width"],o["rect"]["height"],sep="\t")
' "$factor" >>"$EVIDENCE/scale.tsv"
    snapshot "factor-$factor" 13 "${table}e"
    if [[ $WAYLAND_TEST_CANDIDATES == 1 ]]; then
        candidate_pair "factor-$factor" 13 "${table}e" nihao
    fi
done
fcitx5-remote -s pinyin; sleep .2
type_text wenzi; snapshot finalpre 13 "${table}e"
key space; sleep .1; fcitx5-remote -c; sleep .1
type_text q; close_writer
launch_writer reopened
snapshot reopen 15 "${table}e文字q"
check_shortcut Ctrl+J
key ctrl+j; sleep .35; type_text needle; snapshot quick_reopened 15 "${table}e文字q"
key Escape; sleep .3
key ctrl+slash; sleep .35; type_text quick; sleep .25; key Return; sleep .2
key BackSpace; snapshot keys_reset 15 "${table}e文字q"
check_shortcut ''
key Escape; sleep .3
key ctrl+o; sleep .35; type_text needle; snapshot quick_reset 15 "${table}e文字q"
key Escape; sleep .3
close_writer
python3 - <<'PY'
import os,re,pathlib
root=pathlib.Path(os.environ['EVIDENCE'])
app=pathlib.Path('writer.log').read_text(errors='replace')
ime=pathlib.Path('fcitx.log').read_text(errors='replace')
assert 'zwp_input_method_manager_v2' in ime and '.get_input_popup_surface(' in ime
assert re.search(r'wl_keyboard[@#]\d+\.leave\(.*wl_keyboard[@#]\d+\.enter\(',app,re.S)
assert '.preedit_string(' in app and app.count('.commit_string(')==4
for value in (120,150,180,240):
    assert f'.preferred_scale({value})' in app
events=re.findall(r'(?:wl_keyboard|zwp_text_input_v3|wp_fractional_scale_v1)[@#]\d+\.(?:enter|leave|enable|preferred_scale|set_cursor_rectangle|preedit_string|commit_string)\([^\n]*?\)',app)
redacted=[re.sub(r'"[^"]*"', '"…"',e) for e in events]
(root/'protocol.txt').write_text('\n'.join(redacted)+'\n')
PY
cd "$EVIDENCE"
sha256sum ./*.png ./*.tsv ./protocol.txt ./rects.txt ./writer.sha256 >SHA256SUMS
echo 'PASS: native Wayland input, IME, overlays, focus, scale, close and restart'
SMOKE
then
    echo "Smoke test failed, retained synthetic screenshots in $out" >&2
    tail -15 "$work/session.log" >&2
    exit 1
fi
if [[ ${WAYLAND_TEST_CANDIDATES:-0} == 1 ]]; then
    python3 "$(dirname "$0")/candidates.py" "$out" >"$out/candidates.tsv"
    (cd "$out" && sha256sum ./candidates.tsv >>SHA256SUMS)
    echo "PASS: 12 candidate positions confirmed"
fi
