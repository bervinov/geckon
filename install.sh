#!/bin/sh
# Installs or updates geckon:
#   curl -fsSL https://raw.githubusercontent.com/bervinov/geckon/main/install.sh | sh
#
# No sudo. Writes only to ~/.local/bin/geckon, ~/.local/share/geckon and ~/Applications/geckon.app. Docker settings stay.
# Another folder:  curl ... | PREFIX=/path sh      Another version:  curl ... | GECKON_VERSION=0.3.0 sh
# No window:       curl ... | GECKON_APP=no sh
# To remove:       geckon uninstall
set -eu

REPO=bervinov/geckon

# The address can be replaced, tests/install.sh uses that.
SITE=${GECKON_SITE:-https://github.com/$REPO}
PREFIX=${PREFIX:-$HOME/.local}
# Must match MACOS in src/system.rs.
MACOS=15

fail() { echo "geckon: $1" >&2; exit 1; }

get() { # address file: only over the protocol in SITE, even after redirects
    curl --proto "=${SITE%%:*}" --connect-timeout 15 --retry 3 -fL "$@"
}

main() {
    [ "$(uname -s)" = Darwin ] || fail "it works on macOS only"
    # Under Rosetta uname -m says x86_64, so we ask about the processor itself.
    [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ] ||
        fail "a Mac with Apple silicon (M1 or newer) is needed"
    macos=$(sw_vers -productVersion)
    [ "${macos%%.*}" -ge $MACOS ] ||
        fail "macOS $MACOS or newer is needed, this is $macos"
    [ "$(id -u)" != 0 ] || fail "run it without sudo"

    version=${GECKON_VERSION:-}
    if [ -z "$version" ]; then
        # The latest release is found by a redirect: the GitHub API has a limit of requests.
        latest=$(get -sSI -o /dev/null -w '%{url_effective}' "$SITE/releases/latest") ||
            fail "cannot reach $SITE, check the internet connection"
        version=${latest##*/}
    fi
    version=${version#v}
    case $version in [0-9]*.[0-9]*) ;; *) fail "no release found at $SITE" ;; esac

    # Another program may have the same name, we do not touch files that are not ours. A link to the one inside geckon.app is.
    for place in "$PREFIX/share/geckon" "$PREFIX/bin/geckon"; do
        [ ! -e "$place" ] || [ -e "$PREFIX/share/geckon/initrd" ] || readlink "$place" | grep -q '/Contents/Helpers/geckon$' ||
            fail "$place belongs to another program. Choose another folder: curl ... | PREFIX=/path sh"
    done
    app=$HOME/Applications/geckon.app
    [ "${GECKON_APP:-}" != no ] || app=
    [ -z "$app" ] || [ ! -e "$app" ] || grep -qs '<string>io.geckon.app</string>' "$app/Contents/Info.plist" ||
        fail "$app belongs to another program. To install without the window: curl ... | GECKON_APP=no sh"
    mkdir -p "$PREFIX/bin" "$PREFIX/share"
    # Next to the place of installation, so that the result gets into place with one rename.
    work=$(mktemp -d "$PREFIX/share/.geckon.XXXXXX")
    # If the replacement breaks off halfway, the previous files come back.
    trap '{ [ -e "$PREFIX/share/geckon" ] || [ ! -e "$work/old" ] || mv "$work/old" "$PREFIX/share/geckon"; } &&
        { [ -e "$app" ] || [ ! -e "$work/old.app" ] || mv "$work/old.app" "$app"; } && rm -r "$work"' EXIT
    trap 'exit 1' HUP INT TERM

    archive=geckon-$version-macos-arm64.tar.gz
    echo "Downloading geckon $version..."
    for file in "$archive" "$archive.sha256"; do
        get --progress-bar -o "$work/$file" "$SITE/releases/download/v$version/$file" ||
            fail "could not download $file"
    done
    want=$(cut -d ' ' -f 1 "$work/$archive.sha256")
    [ "$(shasum -a 256 "$work/$archive" | cut -d ' ' -f 1)" = "$want" ] ||
        fail "the archive is damaged, please try again"
    tar -xzf "$work/$archive" -C "$work"
    new=$work/geckon-$version
    "$new/bin/geckon" version >/dev/null || fail "the program does not start on this Mac"

    # A running geckon keeps the old files open, and replacing them by a rename does not disturb it.
    [ ! -e "$PREFIX/share/geckon" ] || mv "$PREFIX/share/geckon" "$work/old"
    mv "$new/share/geckon" "$PREFIX/share/geckon"
    mv -f "$new/bin/geckon" "$PREFIX/bin/geckon"
    [ -e "$new/geckon.app" ] || app= # the archive may have been built without the window
    if [ -n "$app" ]; then
        mkdir -p "$HOME/Applications"
        [ ! -e "$app" ] || mv "$app" "$work/old.app"
        mv "$new/geckon.app" "$app"
    fi
    echo "geckon $version is installed in $PREFIX"
    advice
}

# What else to do. We change nothing ourselves: neither terminal settings nor Docker settings.
advice() {
    geckon=geckon
    case :$PATH: in
    *:"$PREFIX/bin":*) ;;
    *)
        geckon=$PREFIX/bin/geckon
        echo
        echo "Terminal does not look into $PREFIX/bin yet. To add it, run this and open a new window:"
        echo "  echo 'export PATH=\"$PREFIX/bin:\$PATH\"' >> ~/.zshrc"
        ;;
    esac
    echo
    if "$PREFIX/bin/geckon" status >/dev/null 2>&1; then
        echo "The old version is still running. To switch to the new one (containers stop, those with a restart rule start again):"
        echo "  $geckon stop && $geckon start"
    else
        echo "Now start it and point docker to it:"
        echo "  $geckon start"
        echo "  $geckon use"
        command -v docker >/dev/null || echo "The second one also brings the docker command, this Mac has none yet."
    fi
    [ -n "$app" ] || return 0
    echo
    if pgrep -qf "^$app/Contents/MacOS/"; then
        echo "The window of the old version is still open. Quit it and open the new one:"
    else
        echo "The window and the menu bar icon:"
    fi
    echo "  open ~/Applications/geckon.app"
}

# On the last line: if the download breaks off in the middle, nothing is executed.
main
