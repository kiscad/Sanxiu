#!/bin/sh
# Works both from the checkout and from the unpacked Linux release.
set -eu
umask 077
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH='' cd -- "$here/../../.." && pwd)
writer=$root/writer
if [ ! -x "$writer" ]; then writer=$root/target/release/writer; fi
if [ ! -x "$writer" ]; then
    echo "请先构建 Linux 发布版，或解压完整的试用包。" >&2
    exit 1
fi
export SANXIU_PROFILE=dev
export WRITER_DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/sanxiu-capture-rc1/trial"
case "$WRITER_DATA_DIR" in
    /*) ;;
    *) echo "请使用绝对数据目录。" >&2; exit 1 ;;
esac
printf '试用文库保存于 %s\n' "$WRITER_DATA_DIR"
mkdir -p "$(dirname -- "$WRITER_DATA_DIR")"
if mkdir "$WRITER_DATA_DIR" 2>/dev/null; then
    printf '%s\n' '# 我的精读笔记' '' '打开资料收件箱，找到路线图示例，选一句话引用到这里。' |
        "$writer" new-sheet >/dev/null
    "$writer" capture save < "$here/example.json" >/dev/null
elif [ ! -f "$WRITER_DATA_DIR/library.sqlite" ] || [ -L "$WRITER_DATA_DIR" ]; then
    echo "试用目录不可用。为保留已有内容，未重建文库。" >&2
    exit 1
fi
exec "$writer"
