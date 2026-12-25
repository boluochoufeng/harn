#!/bin/bash
set -euo pipefail
export LC_ALL=C

fail() { echo "Verification failed: $*" >&2; exit 1; }
[[ $(uname -s) == Darwin ]] || fail "macOS required"
HERE=$(cd "$(dirname "$0")" && pwd -P)
ROOT=$(cd "$HERE/../../../.." && pwd -P)
ARCH=$(uname -m)
skip_gui=0
input=""
for arg in "$@"; do
    case "$arg" in
        --skip-gui-smoke) skip_gui=1 ;;
        *) [[ -z $input ]] || fail "expected one directory or zip"
           input=$arg ;;
    esac
done
[[ -n $input ]] || fail "usage: $0 [--skip-gui-smoke] STAGE_DIR|ARCHIVE.zip"

TMP=$(mktemp -d /tmp/harn-verify.XXXXXX)
child=""
smoke_home=""
cleanup() {
    if [[ -n $child ]]; then
        kill "$child" 2>/dev/null || true
        wait "$child" 2>/dev/null || true
    fi
    if [[ -n $smoke_home && -S $smoke_home/run/harnd.sock ]]; then
        "$CLI" daemon stop || true
    fi
    rm -rf "$TMP"
}
trap cleanup EXIT

if [[ -f $input && $input == *.zip ]]; then
    if [[ -f $input.sha256 ]]; then
        (cd "$(dirname "$input")" && shasum -a 256 "$(basename "$input")") > "$TMP/zip.sha256"
        diff -u "$input.sha256" "$TMP/zip.sha256" || fail "archive checksum mismatch"
    fi
    ditto -x -k "$input" "$TMP/archive"
    shopt -s dotglob nullglob
    entries=("$TMP/archive"/*)
    [[ ${#entries[@]} == 1 && -d ${entries[0]} && ! -L ${entries[0]} ]] ||
        fail "expected one top-level archive directory"
    input=${entries[0]}
fi
[[ -d $input ]] || fail "expected a staged directory or .zip file"
cd "$input"
STAGE_DIR=$(pwd -P)
APP="$STAGE_DIR/Harn.app"
DESKTOP="$APP/Contents/MacOS/harn-desktop"
DAEMON="$APP/Contents/MacOS/harnd"
CLI="$STAGE_DIR/harn"
PLIST="$APP/Contents/Info.plist"

cat > "$TMP/payload" <<'EOF'
Harn.app/Contents/Info.plist
Harn.app/Contents/MacOS/harn-desktop
Harn.app/Contents/MacOS/harnd
Harn.app/Contents/Resources/Harn.icns
LICENSE
README.txt
harn
EOF
{
    cat "$TMP/payload"
    printf '%s\n' Harn.app Harn.app/Contents Harn.app/Contents/{MacOS,Resources,_CodeSignature} \
        Harn.app/Contents/_CodeSignature/CodeResources SHA256SUMS
} | sort > "$TMP/expected"
find . -mindepth 1 -print | sed 's|^\./||' | sort > "$TMP/actual"
diff -u "$TMP/expected" "$TMP/actual" || fail "unexpected archive contents"
[[ -z $(find . ! -type d ! -type f -print) ]] || fail "unexpected link or special file"

plutil -lint "$PLIST"
[[ $(plutil -extract CFBundleExecutable raw "$PLIST") == harn-desktop ]] || fail "CFBundleExecutable"
[[ $(plutil -extract CFBundleIconFile raw "$PLIST") == Harn ]] || fail "CFBundleIconFile"
[[ $(plutil -extract NSHighResolutionCapable raw -expect bool "$PLIST") == true ]] ||
    fail "NSHighResolutionCapable"
VERSION=$(plutil -extract CFBundleShortVersionString raw -expect string "$PLIST")
[[ -n $VERSION ]] || fail "missing app version"
if [[ -f $ROOT/Cargo.toml ]]; then
    workspace_version=$(awk -F '"' '/^\[/ { pkg = ($0 == "[workspace.package]") }
        pkg && /^version *=/ { print $2; exit }' "$ROOT/Cargo.toml")
    [[ $VERSION == "$workspace_version" ]] || fail "expected workspace version $workspace_version"
fi

# Read stdin so macOS strings scans the whole image, including Rust constant data.
strings < "$DESKTOP" > "$TMP/strings"
if grep -aE 'HARN_DESKTOP_SCENARIO|GPUI_KIT_DRIVER' "$TMP/strings" >/dev/null; then
    fail "desktop includes fixtures or driver support"
fi

codesign --verify --strict --verbose=2 "$DAEMON"
codesign --verify --deep --strict --verbose=2 "$APP"
codesign --verify --strict --verbose=2 "$CLI"

gui='AppKit|Metal|CoreGraphics|CoreText|QuartzCore|Cocoa|Carbon|ApplicationServices|CoreVideo|IOSurface'
for bin in "$DESKTOP" "$DAEMON" "$CLI"; do
    [[ $(lipo -archs "$bin") == "$ARCH" ]] || fail "expected $ARCH only in $bin"
    otool -L "$bin" | awk 'NR > 1 {print $1}' > "$TMP/libs"
    [[ -s $TMP/libs ]] || fail "no dynamic libraries found for $bin"
    if grep -Ev '^(/System/Library/Frameworks/|/usr/lib/)' "$TMP/libs"; then
        fail "non-system dependency in $bin"
    fi
    if [[ $bin != "$DESKTOP" ]] && grep -E "/($gui)\.framework/" "$TMP/libs"; then
        fail "graphics dependency in $bin"
    fi
done

# shasum -c can skip malformed lines. Require every payload file exactly once.
awk 'length($1) != 64 || $0 !~ /^[0-9a-f]+  [^ ]+$/ { exit 1 }
    { print $2 }' SHA256SUMS > "$TMP/checksums" || fail "malformed SHA256SUMS"
diff -u "$TMP/payload" "$TMP/checksums" || fail "incorrect SHA256SUMS file list"
shasum -a 256 -c SHA256SUMS

dependency_names() {
    (cargo tree --offline --locked --prefix none "$@" || cargo tree --locked --prefix none "$@") |
        awk '{print $1}' | sort -u
}
if [[ -f $ROOT/Cargo.toml ]]; then
    cd "$ROOT"
    dependency_names -p harn-daemon -p harn-cli -p harn-client > "$TMP/headless"
    dependency_names -p harn-desktop > "$TMP/desktop"
    [[ -s $TMP/headless && -s $TMP/desktop ]] || fail "empty dependency tree"
    if grep -E '^(gpui|wgpu|wayland|x11|xcb|xkbcommon|yeslogic-fontconfig|fontconfig|freetype|accesskit|ashpd|vulkan|khronos|metal|cocoa|core-graphics|core-text|objc2-(app-kit|metal|core-graphics)|winit|gtk|egui)' "$TMP/headless"; then
        fail "graphics dependencies in daemon, CLI or client"
    fi
    if grep -Fx harn-daemon "$TMP/desktop"; then
        fail "desktop depends on harn-daemon"
    fi
fi

# Keep both daemon launches off the user's socket, even on failure.
cd "$TMP"
mkdir "$TMP/u"
unset HARN_DAEMON_BIN HARN_SOCKET HARN_WS_LISTEN
export HOME="$TMP/u" PATH="/usr/bin:/bin" HARN_HOME="$TMP/manual"
smoke_home=$HARN_HOME
[[ $("$DAEMON" --version) == "harnd $VERSION" ]] || fail "harnd version"
[[ $("$CLI" --version) == "harn $VERSION" ]] || fail "harn version"

wait_for_status() {
    local deadline=$((SECONDS + 15))
    until "$CLI" status --json > status.json 2> status.err; do
        if (( SECONDS >= deadline )) || ! kill -0 "$child" 2>/dev/null; then
            cat status.err >&2
            fail "could not connect to harnd"
        fi
        sleep 0.2
    done
    [[ -S $HARN_HOME/run/harnd.sock ]] || fail "missing isolated socket"
    [[ $(plutil -extract daemon.executable_path raw status.json) -ef $DAEMON ]] ||
        fail "wrong daemon executable"
    [[ $(plutil -extract daemon.launch_origin raw status.json) == "$1" ]] ||
        fail "expected $1 launch"
}

stop_daemon() {
    "$CLI" daemon stop
    [[ ! -e $HARN_HOME/run/harnd.sock ]] || fail "daemon socket remains after stop"
}

echo "Testing standalone CLI and daemon"
"$DAEMON" > manual.log 2>&1 &
child=$!
wait_for_status manual
stop_daemon
wait "$child"
child=""

if (( skip_gui )); then
    echo "Skipping GUI smoke test"
else
    echo "Testing bundled desktop launch and daemon survival"
    export HARN_HOME="$TMP/h"
    smoke_home=$HARN_HOME
    env -i HARN_HOME="$HARN_HOME" HOME="$HOME" PATH="$PATH" "$DESKTOP" > desktop.log 2>&1 &
    child=$!
    wait_for_status desktop
    [[ -f $HARN_HOME/logs/harnd.log ]] || fail "missing daemon log"
    instance=$(plutil -extract daemon.instance_id raw status.json)
    pid=$(plutil -extract daemon.pid raw -expect integer status.json)
    kill "$child"
    # SIGTERM is expected when the desktop has no signal handler.
    wait "$child" 2>/dev/null || [[ $? == 143 ]] || fail "unexpected desktop exit"
    child=""
    "$CLI" status --json > after.json
    [[ -n $instance && $(plutil -extract daemon.instance_id raw after.json) == "$instance" ]] ||
        fail "daemon changed after desktop exit"
    stop_daemon
    deadline=$((SECONDS + 10))
    while kill -0 "$pid" 2>/dev/null; do
        (( SECONDS < deadline )) || fail "harnd still running after stop"
        sleep 0.1
    done
fi
echo "Verified Harn $VERSION ($ARCH)"
