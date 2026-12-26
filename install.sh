#!/bin/sh
set -eu

REPO_URL="https://github.com/pbtkhoa/lumeter"
ARCHIVE="lumeter-aarch64-apple-darwin"
OLDEST_MACOS=14

fail() {
    echo "lumeter: $1" >&2
    exit 1
}

release_url() {
    if [ -n "${LUMETER_RELEASE_URL:-}" ]; then
        echo "$LUMETER_RELEASE_URL"
    else
        echo "$REPO_URL/releases/latest/download"
    fi
}

check_machine() {
    [ "$(uname -s)" = "Darwin" ] || fail "Lumeter runs on macOS only."
    [ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" = "1" ] ||
        fail "Lumeter needs a Mac with Apple silicon."
    macos="$(sw_vers -productVersion)"
    [ "${macos%%.*}" -ge "$OLDEST_MACOS" ] ||
        fail "Lumeter needs macOS $OLDEST_MACOS or later. This Mac runs $macos."
}

check_not_running() {
    for binary in "$BIN_DIR/lumeter" "$APP/Contents/MacOS/lumeter"; do
        [ -e "$binary" ] || continue
        [ -z "$(/usr/sbin/lsof -t -a -d txt "$binary" 2>/dev/null)" ] ||
            fail "Lumeter is running. Quit it from the menu bar, then run this again."
    done
}

download() {
    curl -fsSL "$1/$2" -o "$WORK/$2" || fail "could not download $1/$2"
}

check_sum() {
    expected="$(awk 'NR == 1 { print $1 }' "$WORK/$1.sha256")"
    actual="$(shasum -a 256 "$WORK/$1" | awk '{ print $1 }')"
    [ "$expected" = "$actual" ] ||
        fail "the checksum of $1 does not match. Nothing was installed."
}

place_binary() {
    mkdir -p "$BIN_DIR"
    cp "$1/lumeter" "$BIN_DIR/.lumeter.new"
    mv -f "$BIN_DIR/.lumeter.new" "$BIN_DIR/lumeter"
}

place_app() {
    stage="$APP.new"
    old="$APP.old"
    rm -rf "$stage" "$old"
    mkdir -p "$stage/Contents/MacOS" "$stage/Contents/Resources"
    cp "$1/lumeter" "$stage/Contents/MacOS/lumeter"
    cp "$1/Lumeter.icns" "$stage/Contents/Resources/Lumeter.icns"
    sed "s/__VERSION__/$2/g" "$1/Info.plist" > "$stage/Contents/Info.plist"
    [ ! -e "$APP" ] || mv "$APP" "$old"
    mv "$stage" "$APP"
    rm -rf "$old"
}

main() {
    BIN_DIR="$HOME/.local/bin"
    APP="$HOME/Applications/Lumeter.app"
    check_machine
    check_not_running

    WORK="$(mktemp -d)"
    trap 'rm -rf "$WORK"' EXIT
    base="$(release_url)"
    download "$base" "$ARCHIVE.tar.xz"
    download "$base" "$ARCHIVE.tar.xz.sha256"
    check_sum "$ARCHIVE.tar.xz"

    tar -xf "$WORK/$ARCHIVE.tar.xz" -C "$WORK"
    version="$("$WORK/$ARCHIVE/lumeter" --version | awk '{ print $2 }')"
    [ -n "$version" ] || fail "the downloaded binary does not run. Nothing was installed."

    place_binary "$WORK/$ARCHIVE"
    place_app "$WORK/$ARCHIVE" "$version"

    echo "Installed Lumeter $version"
    echo "  $BIN_DIR/lumeter"
    echo "  $APP"
    echo "Open Lumeter from Spotlight to start it."
    case ":$PATH:" in
        *":$BIN_DIR:"*) ;;
        *) echo "To run lumeter in a terminal, add $BIN_DIR to your PATH." ;;
    esac
    echo "To remove it later, run: $BIN_DIR/lumeter uninstall"
}

main "$@"
