#!/bin/sh
# Run with sh under the destination's non-interactive SSH account. Uses only
# a new private scratch directory inside the specified, existing directory.
# The target path must already exist. No personal data or SSH settings needed.
set -eu
unset CDPATH
umask 077
base=${1:?Pass an existing absolute directory on the target volume}
case "$base" in /*) ;; *) echo 'Expected an absolute directory' >&2; exit 2;; esac
[ -d "$base" ] && [ -w "$base" ] || { echo 'Target not available or not writable' >&2; exit 2; }
cd "$base"
d=$(mktemp -d "$base/.sanxiu-check-XXXXXXXXXX")
cd "$d" || exit 2
cleanup() {
    rm -f ./ab.bundle ./bytes ./expected ./listing ./stage/ab.bundle ./stage/cd.bundle ./cd.bundle
    rmdir ./stage 2>/dev/null || :
    cd / && rmdir "$d"
}
trap cleanup EXIT
trap 'exit 2' HUP INT TERM
mkdir stage
printf abc >stage/ab.bundle
printf xyz >stage/cd.bundle
known=ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
printf 'ab.bundle\0' >expected
v1=true
portable=true
if hash=$(sha256sum <stage/ab.bundle 2>/dev/null) && [ "${hash%% *}" = "$known" ]; then
    echo 'SHA-256 via sha256sum OK'
else
    echo 'sha256sum unavailable or unexpected output'
    v1=false
    if hash=$(shasum -a 256 <stage/ab.bundle 2>/dev/null) && [ "${hash%% *}" = "$known" ]; then
        echo 'SHA-256 via shasum -a 256 OK'
    else
        portable=false
    fi
fi
if ! ln -T -- stage/ab.bundle ab.bundle 2>/dev/null; then
    echo 'ln -T failed'
    v1=false
    ln stage/ab.bundle . 2>/dev/null || { echo 'No hard links'; exit 1; }
fi
if ! find . -maxdepth 1 -type f -name '*.bundle' -printf '%f\0' >listing 2>/dev/null || ! cmp -s expected listing; then
    echo 'find -printf failed'
    v1=false
fi
if ! cat -- ab.bundle >bytes 2>/dev/null || ! cmp -s stage/ab.bundle bytes || [ "$(wc -c <ab.bundle)" -ne 3 ]; then v1=false; fi
if ! mkdir -p -- sub 2>/dev/null; then v1=false; else rmdir sub; fi
tmp=$(mktemp .sanxiu-XXXXXXXXXX) || exit 2
if ! rm -f -- "$tmp"; then
    v1=false
    rm -f "./$tmp"
fi
# Test the proposed same-directory publication and refusal to overwrite.
if ! ln stage/cd.bundle . || ln stage/cd.bundle . 2>/dev/null || ! cmp -s stage/cd.bundle cd.bundle; then portable=false; fi
rm -f ./cd.bundle
for f in ./*.bundle; do
    if [ -f "$f" ] && [ ! -L "$f" ]; then printf '%s\0' "${f#./}"; fi
done >listing
cmp -s expected listing || portable=false
echo "v1_shell_checks=$v1 portable_primitives=$portable"
[ "$v1" = true ]
