#!/usr/bin/env bash
# Native Wayland capture and Pinyin smoke. Same tools and WAYLAND_TEST_*
# overrides as wayland.sh. Only Xvfb's private outer display receives input.
set -euo pipefail
umask 077
helpers=$(realpath "$(dirname "$0")/../../extensions/capture/tests")
work=$(mktemp -d /tmp/writer-capture-wl.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
out=$(mktemp -d /tmp/writer-capture-evidence.XXXXXXXX)
echo "Capture evidence $out"
cp "${1:-target/release/writer}" "$work/writer"
mkdir "$work"/{home,vault,tmp,data,state,cache,config,runtime}
sha256sum "$work/writer" | cut -d' ' -f1 >"$out/writer.sha256"
if ! env -i PATH="${WAYLAND_TEST_PATH:-/usr/bin:/bin}" LD_LIBRARY_PATH="${WAYLAND_TEST_LIB:-}" \
    HOME="$work/home" SANXIU_PROFILE=daily WRITER_DATA_DIR="$work/vault" TMPDIR="$work/tmp" \
    XDG_DATA_HOME="$work/data" XDG_CONFIG_HOME="$work/config" XDG_CACHE_HOME="$work/cache" \
    XDG_STATE_HOME="$work/state" XDG_RUNTIME_DIR="$work/runtime" \
    XDG_SESSION_TYPE=wayland XDG_CURRENT_DESKTOP=sway LANG=C.UTF-8 \
    VK_DRIVER_FILES="${WAYLAND_TEST_ICD:-/usr/share/vulkan/icd.d/lvp_icd.json}" \
    LIBGL_ALWAYS_SOFTWARE=1 WORK="$work" EVIDENCE="$out" \
    python3 -IB -c '
import os, sys
sys.path.insert(0, sys.argv[1])
from journey import deny_ip
deny_ip()
os.execvp(sys.argv[2],sys.argv[2:])
' "$helpers" dbus-run-session -- bash --noprofile --norc -seu 2>"$work/session.log" <<'SMOKE'
set -o pipefail
cd "$WORK"
for tool in Xvfb sway swaymsg xdotool fcitx5 fcitx5-remote grim python3; do
    command -v "$tool" >/dev/null || { echo "Missing $tool" >&2; exit 1; }
done
test -z "${DISPLAY:-}"
cat > sway.conf <<'EOS'
xwayland disable
default_border none
focus_follows_mouse no
output * scale 1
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
    sway -c "$WORK/sway.conf" >sway.log 2>&1 &
swaypid=$!
for i in {1..60}; do compgen -G "$XDG_RUNTIME_DIR/sway-ipc*" >/dev/null && break || sleep .1; done
WAYLAND_DISPLAY=$(find "$XDG_RUNTIME_DIR" -type s -name 'wayland-*' -printf '%f' | head -1)
SWAYSOCK=$(find "$XDG_RUNTIME_DIR" -type s -name 'sway-ipc*' | head -1)
export WAYLAND_DISPLAY SWAYSOCK
test -n "$WAYLAND_DISPLAY" && test -S "$SWAYSOCK" || exit 1
outer_input() { kill -0 "$xvpid"; env DISPLAY="$outer" xdotool "$@"; }
window=$(outer_input search --onlyvisible --name '.*' | tail -1)
outer_input windowsize "$window" 1360 840
outer_input windowfocus "$window"
env WAYLAND_DEBUG=1 fcitx5 --disable=cloudpinyin >fcitx.log 2>&1 &
fcitx=$!
sleep .6
key() { outer_input key --delay 65 "$@"; }
type_text() { outer_input type --delay 100 "$1"; }
shot() { sleep .45; grim "$EVIDENCE/$1.png"; }
start() {
    log=$1.log
    env WAYLAND_DEBUG=1 ./writer >"$log" 2>&1 &
    app=$!
    for i in {1..100}; do
        kill -0 "$app"
        swaymsg -t get_tree -r >tree.json
        grep -q '"shell": "xdg_shell"' tree.json && break || sleep .1
    done
    grep -q '"shell": "xdg_shell"' tree.json
    grep -Fq "\"pid\": $app," tree.json
    sleep 1
    grep -Fq 'set_app_id("io.github.kiscad.Sanxiu")' "$log"
    key F10 Up Up Up Up Up Up Up Up Up Up Return
    sleep .7
}
close_writer() {
    key ctrl+w
    for i in {1..80}; do kill -0 "$app" 2>/dev/null || break; sleep .1; done
    if kill -0 "$app" 2>/dev/null; then echo 'close timeout' >&2; exit 1; fi
    wait "$app"
    app=
}
wait_ime() {
    for i in {1..100}; do grep -Eq "$1" "$log" && return || sleep .1; done
    echo "IME event missing: $1" >&2
    exit 1
}
pinyin() {
    fcitx5-remote -s pinyin
    sleep .3
    test "$(fcitx5-remote -n)" = pinyin
    type_text nihao
    wait_ime 'preedit_string\("ni ?hao"'
    shot "$1-preedit"
    key space
    wait_ime 'commit_string\("你好"'
    sleep .3
}
printf 'Protected note' | ./writer new-sheet >/dev/null
printf '%s\n' '{"chinese":true,"theme":"light","continuous_mode":false}' >vault/preferences.json
start collect
shot inbox
key ctrl+n
sleep .4
type_text 'River '
pinyin collect
type_text zhong
wait_ime 'preedit_string\("zhong"'
key Escape
fcitx5-remote -c
sleep .3
type_text ' bank'
shot cancelled
key ctrl+Return
sleep .5
shot saved
key Escape Escape
sleep .4
close_writer
./writer capture list >rows.json
python3 - <<'PY'
import json,sqlite3
rows=json.load(open("rows.json"))
assert len(rows)==1 and rows[0]["preview"]=="River 你好 bank",rows
with sqlite3.connect('file:vault/library.sqlite?mode=ro', uri=True) as db:
    assert db.execute("SELECT c.source FROM sheets s JOIN checkpoints c ON s.id=c.sheet_id AND s.head_rev=c.rev").fetchall()==[("Protected note",)]
PY
start restart
key Return
sleep .7
key ctrl+f
sleep .4
pinyin search
fcitx5-remote -c
sleep .25
key Return
shot selection
key ctrl+Return
sleep .7
shot cited
key Escape Escape
sleep .4
close_writer
python3 - <<'PY'
import json,sqlite3,pathlib,re,os
folder=pathlib.Path(os.environ["EVIDENCE"])
row=json.load(open("rows.json"))[0]
with sqlite3.connect('file:vault/capture-v1/catalog.sqlite?mode=ro',uri=True) as db:
    results=db.execute("SELECT id,revision,ranges,quote FROM anchors WHERE citation AND confirmed").fetchall()
    assert len(results)==1,results
    key,revision,ranges,quote=results[0]
    assert (revision,quote)==(row["revision_id"],"你好")
    assert json.loads(ranges)==[{"block":0,"start":6,"end":12}]
with sqlite3.connect('file:vault/library.sqlite?mode=ro',uri=True) as db:
    [(note,)]=db.execute("SELECT c.source FROM sheets s JOIN checkpoints c ON s.id=c.sheet_id AND s.head_rev=c.rev").fetchall()
    assert 'Protected note' in note and '> 你好\n' in note and 'writer-local://citation/'+key in note,note
assert 'zwp_input_method_manager_v2' in pathlib.Path("fcitx.log").read_text(errors="replace")
events=[]
for file in ["collect.log","restart.log"]:
    log=pathlib.Path(file).read_text(errors='replace')
    assert "zwp_text_input_v3" in log and log.count('.commit_string("你好")')==1
    events.extend(re.findall(r'zwp_text_input_v3[@#]\d+\.(?:preedit_string|commit_string)\([^\n]*?\)',log))
(folder/"protocol.txt").write_text("\n".join(events)+"\n")
(folder/"checks.json").write_text(json.dumps({"ip_sockets_denied":True,"native_wayland":True,"pinyin_commits":2,"cancelled":True,"restart":True,"confirmed_citation":True,"range":json.loads(ranges)}))
PY
cd "$EVIDENCE"
sha256sum ./*.png ./protocol.txt ./writer.sha256 ./checks.json >SHA256SUMS
SMOKE
then
    tail -16 "$work/session.log" >&2
    exit 1
fi
echo "PASS native Wayland capture, IME commit and cancellation, restart, search and citation"
