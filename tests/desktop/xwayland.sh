#!/usr/bin/env bash
# Run a native X11 client on a throwaway Xvfb-hosted Sway compositor.
# The application receives only the inner, compositor-created Xwayland display.
set -euo pipefail
umask 077
binary=$(realpath "${1:-target/release/writer}")
test -x "$binary"
work=$(mktemp -d /tmp/writer-xwayland.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
revision=$(git rev-parse --short HEAD)
hash=$(sha256sum "$binary" | cut -d' ' -f1)
mkdir -p "artifacts/$revision"
out=$(mktemp -d "$PWD/artifacts/$revision/xwayland-${hash:0:8}.XXXXXX")
echo "Xwayland evidence $out"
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
    LIBGL_ALWAYS_SOFTWARE=1 WORK="$work" EVIDENCE="$out" \
    dbus-run-session -- bash --noprofile --norc -seu 2>"$work/session.log" <<'SMOKE'
set -o pipefail
cd "$WORK"
for tool in Xvfb sway swaymsg xdotool Xwayland grim python3; do
    command -v "$tool" >/dev/null || { echo "Missing $tool" >&2; exit 1; }
done
cat > sway.conf <<'EOS'
xwayland force
default_border none
focus_follows_mouse no
output * scale 1
EOS
# Record the server started by this Sway instance. Do not guess display
# numbers or query the global list of X sockets.
export XWAYLAND_BIN="$(command -v Xwayland)"
export WLR_XWAYLAND="$WORK/xwayland-child"
cat > "$WLR_XWAYLAND" <<'CHILD'
#!/bin/sh
printf '%s %s\n' "$$" "$1" > "$WORK/inner-display"
unset LD_LIBRARY_PATH
exec "$XWAYLAND_BIN" "$@" -shm -nolisten tcp
CHILD
chmod +x "$WLR_XWAYLAND"
Xvfb -displayfd 3 -screen 0 1600x1000x24 -nolisten tcp 3>display >xvfb.log 2>&1 &
xvpid=$!
cleanup() {
    for id in ${app:-} ${swaypid:-} "$xvpid"; do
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
for i in {1..100}; do test -s inner-display && break || sleep .1; done
read -r xwpid inner <inner-display
[[ "$inner" =~ ^:[0-9]+$ && "$xwpid" =~ ^[0-9]+$ && "$inner" != "$outer" ]]
private_x() {
    kill -0 "$xvpid" "$swaypid" "$xwpid" || return 1
    [[ /proc/$xwpid/exe -ef "$XWAYLAND_BIN" ]] || return 1
    [[ "$(< inner-display)" == "$xwpid $inner" ]]
}
for i in {1..70}; do
    if private_x && env DISPLAY="$inner" xdotool getdisplaygeometry >geometry 2>/dev/null; then break; fi
    sleep .1
done
private_x
test -s geometry
printf 'outer=%s\ninner=%s\nsize=%s\n' "$outer" "$inner" "$(< geometry)" >"$EVIDENCE/environment.txt"
swaymsg -t get_version -r >"$EVIDENCE/sway.json"
env -u LD_LIBRARY_PATH "$XWAYLAND_BIN" -version >>"$EVIDENCE/environment.txt" 2>&1
# Outside this function neither X display is exported. Only Sway receives
# the outer display. Writer and the event injector only get the nested one.
x11() {
    private_x
    env -u WAYLAND_DISPLAY -u SWAYSOCK DISPLAY="$inner" XDG_SESSION_TYPE=x11 \
        GDK_BACKEND=x11 xdotool "$@"
}
focus_state() {
    private_x
    python3 - "$app" "$inner" "$1" "$2" <<'PY'
import json,os,pathlib,subprocess,sys,time
pid,display,label,focused=sys.argv[1:]
def windows(node):
    if node.get('pid') == int(pid):
        yield node
    for child in node['nodes']+node['floating_nodes']:
        yield from windows(child)
# X reports a visible window before the compositor necessarily maps and
# focuses it. Only allow this startup transition on the two initial checks.
deadline=time.monotonic()+(10 if label in ('first','restart') else 0)
while True:
    tree=subprocess.check_output(['swaymsg','-t','get_tree','-r'],timeout=3)
    nodes=list(windows(json.loads(tree)))
    if len(nodes)>1 or (nodes and nodes[0]['focused']==bool(int(focused))):
        break
    if time.monotonic()>=deadline:
        break
    time.sleep(.1)
assert len(nodes)==1,(label,len(nodes))
node=nodes[0]
assert node['shell']=='xwayland' and node['focused']==bool(int(focused)),label
env=dict(k.split('=',1) for k in pathlib.Path(f'/proc/{pid}/environ').read_bytes().decode().split('\0') if '=' in k)
assert env['DISPLAY']==display and 'WAYLAND_DISPLAY' not in env and 'SWAYSOCK' not in env
assert env['XDG_SESSION_TYPE']=='x11'
for key in ('HOME','TMPDIR','XDG_DATA_HOME','XDG_CACHE_HOME','XDG_CONFIG_HOME',
            'XDG_STATE_HOME','XDG_RUNTIME_DIR','WRITER_DATA_DIR'):
    assert env[key]==os.environ[key] and pathlib.Path(env[key]).parent==pathlib.Path(os.environ['WORK'])
assert env['DBUS_SESSION_BUS_ADDRESS']==os.environ['DBUS_SESSION_BUS_ADDRESS']
with (pathlib.Path(os.environ['EVIDENCE'])/'focus.tsv').open('a') as out:
    print(label,pid,node['window'],node['shell'],node['focused'],'private_profile',sep='\t',file=out)
PY
    if [[ "$2" == 1 ]]; then
        [[ $(x11 getwindowfocus getwindowpid) == "$app" ]]
    fi
}
launch_writer() {
    private_x
    env -u WAYLAND_DISPLAY -u SWAYSOCK DISPLAY="$inner" XDG_SESSION_TYPE=x11 \
        GDK_BACKEND=x11 ./writer >writer.log 2>&1 &
    app=$!
    timeout 15 env DISPLAY="$inner" xdotool search --sync --onlyvisible --pid "$app" >/dev/null
    focus_state "$1" 1
}
close_writer() {
    x11 key ctrl+w
    for i in {1..80}; do kill -0 "$app" 2>/dev/null || break; sleep .1; done
    if kill -0 "$app" 2>/dev/null; then echo 'close timeout' >&2; exit 1; fi
    wait "$app"
    app=
}
snapshot() {
    sleep .35
    focus_state "$1" 1
    grim "$EVIDENCE/$1.png"
    python3 - "$1" "$2" "$3" <<'PY'
import os,sqlite3,sys
label,rev,body=sys.argv[1:]
with sqlite3.connect('file:vault/library.sqlite?mode=ro',uri=True) as db:
    rows=db.execute("SELECT s.head_rev,c.source FROM sheets s JOIN checkpoints c ON c.sheet_id=s.id AND c.rev=s.head_rev WHERE NOT s.deleted AND s.head_rev>0").fetchall()
assert rows==[(int(rev),body)],(label,rev,rows)
with open(os.environ['EVIDENCE']+'/checks.tsv','a') as out:
    print(label,rev,body,'ok',sep='\t',file=out)
PY
}
launch_writer first
x11 key ctrl+n; sleep .45
x11 type --delay 80 abc; snapshot abc 3 abc
x11 key ctrl+o; sleep .35; x11 type --delay 80 needle
snapshot quick 3 abc
x11 key Escape; sleep .3; x11 key y
snapshot refocus 4 abcy
x11 key ctrl+comma; sleep .35; x11 type --delay 80 zx
snapshot settings 4 abcy
x11 key Escape; sleep .3; x11 key z
snapshot prefsdone 5 abcyz
swaymsg workspace number 2 >/dev/null; sleep .5
focus_state away 0
swaymsg workspace number 1 >/dev/null; sleep .5
focus_state back 1
x11 key e
snapshot refocus_workspace 6 abcyze
x11 key q; close_writer
launch_writer restart
snapshot reopened 7 abcyzeq
close_writer
cd "$EVIDENCE"
python3 - <<'PY'
from PIL import Image,ImageChops
for base,popup in (('abc','quick'),('refocus','settings')):
    a,b=(Image.open(f'{name}.png').convert('L') for name in (base,popup))
    changed=sum(ImageChops.difference(a,b).histogram()[10:])
    assert changed>a.width*a.height/5, f'{popup} did not cover the workspace'
PY
sha256sum ./*.png ./*.tsv ./environment.txt ./sway.json ./writer.sha256 >SHA256SUMS
echo 'PASS: nested Xwayland, overlays, focus, close and restart'
SMOKE
then
    echo "Smoke test failed, retained synthetic screenshots in $out" >&2
    tail -n 12 "$work/session.log" "$work/sway.log" "$work/writer.log" >&2
    exit 1
fi
