#!/bin/bash
# A test of install.sh: its own server instead of GitHub, its own HOME and PATH. Installs nothing into the real system.
# Needs the archive from make dist. To run: tests/install.sh
cd "$(dirname "$0")/.." || exit 1
project=$PWD version=$(make -s version)
archive=geckon-$version-macos-arm64.tar.gz
[ -f "target/$archive" ] || { echo "run make dist first"; exit 1; }
work=$(mktemp -d /tmp/geckon-install.XXXX) || exit 1 # a shorter path: sockets have a limit on it
trap 'kill $server 2>/dev/null; rm -r "$work"' EXIT
failed=0

same() {
    if [ "$2" = "$3" ]; then
        echo "OK   $1"
    else
        echo "FAIL $1: '$2' instead of '$3'"
        failed=1
    fi
}

# A site with a release: /releases/latest redirects to the page of the last version, as GitHub does.
site=$work/site download=$work/site/releases/download/v$version
mkdir -p "$download"
cp "target/$archive" "target/$archive.sha256" "$download/"
python3 - "$site" "$version" >"$work/port" <<'E' &
import functools, http.server, sys
folder, version = sys.argv[1:]
class Handler(http.server.SimpleHTTPRequestHandler):
    def send_head(self):
        page = f'/releases/tag/v{version}'
        if self.path not in ('/releases/latest', page): return super().send_head()
        self.send_response(200 if self.path == page else 302); self.send_header('Location', page); self.end_headers()
    def log_message(self, *_): pass
server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), functools.partial(Handler, directory=folder))
print(server.server_port, flush=True); server.serve_forever()
E
server=$!
for _ in $(seq 50); do
    [ -s "$work/port" ] && break
    sleep .1
done

home="$work/home à part" fake=$work/fake
mkdir -p "$home" "$fake"

# install [VARIABLE=value...]: the output goes to $work/out, the result is the exit code
install() {
    env -i HOME="$home" PATH="$fake:/usr/bin:/bin:/usr/sbin:/sbin" \
        GECKON_SITE="http://127.0.0.1:$(cat "$work/port")" "$@" sh <"${script:-$project/install.sh}" >"$work/out" 2>&1
}

says() { grep -c -- "$1" "$work/out"; }

pretend() {
    printf '#!/bin/sh\n%s\n' "$2" >"$fake/$1"
    chmod +x "$fake/$1"
}

honest() { mv "$fake/$1" "$work/unused"; }
geckon="$home/.local/bin/geckon" app="$home/Applications/geckon.app"

pretend sw_vers 'echo 14.7.1'
install
same "an old macOS" "$? $(says 'macOS 15 or newer is needed, this is 14.7.1')" "1 1"
honest sw_vers

pretend sysctl 'echo 0'
install
same "a Mac with Intel" "$? $(says 'Apple silicon')" "1 1"
honest sysctl

pretend id 'echo 0'
install
same "under sudo" "$? $(says 'without sudo')" "1 1"
honest id

install GECKON_SITE=http://127.0.0.1:1
same "no connection" "$? $(says 'check the internet')" "1 1"

install GECKON_VERSION=9.9.9
same "no such version" "$? $(says 'could not download')" "1 1"

script=$work/half
for part in 100 1500 3000 5000 $(($(wc -c <install.sh) - 6)); do
    head -c $part install.sh >"$script"
    install
done
unset script
same "refusals and a cut-off script install nothing" "$(find "$home" -type f | wc -l | tr -d ' ')" 0

mkdir -p "$home/.local/share/geckon"
echo foreign >"$home/.local/share/geckon/notes"
install
same "the folder of another program called geckon is intact" \
    "$? $(says 'another program') $(cat "$home/.local/share/geckon/notes")" \
    "1 1 foreign"
rm -r "$home/.local"

mkdir -p "$(dirname "$geckon")"
ln -s /bin/ls "$geckon"
install
same "a link of another program called geckon is intact" "$? $(says 'another program') $(readlink "$geckon")" "1 1 /bin/ls"
rm -r "$home/.local"

whole=$work/geckon.app/Contents/Helpers/geckon
mkdir -p "$(dirname "$geckon")" "$(dirname "$whole")"
echo whole >"$whole"
ln -s "$whole" "$geckon"
install GECKON_APP=no
same "after the app from the disk image: in place of its link comes the program, the app is intact" \
    "$? $("$geckon" version) $(cat "$whole")" \
    "0 geckon $version whole"
rm -r "$home/.local"

mkdir -p "$app/Contents"
echo '<string>com.example.geckon</string>' >"$app/Contents/Info.plist"
install
same "another app called geckon.app is intact" \
    "$? $(says 'another program.*GECKON_APP=no') $(find "$home" -type f | wc -l | tr -d ' ')" \
    "1 1 1"

install GECKON_APP=no
same "without the window" \
    "$? $("$geckon" version) $(says 'geckon.app') $(find "$app" -type f | wc -l | tr -d ' ')" \
    "0 geckon $version 0 1"
rm -r "$home/.local" "$home/Applications"

install
same "an installation" "$? $("$geckon" version)" "0 geckon $version"
same "the window is there, its signature is intact, no quarantine" \
    "$(codesign --verify --deep --strict "$app" 2>&1; xattr -lr "$app" | grep -c quarantine; says 'open ~/Applications/geckon.app')" \
    "0
1"

window() { env -i HOME="$home" "$app/Contents/MacOS/geckon-app" "$@"; } # without options it would show the window
same "and it works from there" \
    "$(window --selftest 2>/dev/null | grep -vc '^ok') $(window --dump 1 2>/dev/null | head -1 | cut -f 2)" \
    "0 off"
same "no docker on this Mac: it says who brings it" "$(says 'geckon use$') $(says 'also brings the docker command')" "1 1"
same "advice about PATH" "$(says 'export PATH=')" 1
same "nothing extra in the home folder" "$(
    cd "$home" && find . -type f | grep -v '^./.local/share/geckon/\|^./Applications/geckon.app/' | tr '\n' ' '
)$(
    echo $(ls -A "$home/.local/share"; ls -A "$home/Applications")
)" "./.local/bin/geckon geckon geckon.app"
same "the licenses are there" \
    "$(find "$home/.local/share/geckon/licenses" -type f | wc -l | tr -d ' ')" \
    "$(tar -tzf "target/$archive" | grep -c 'geckon/licenses/.')"

echo old >"$home/.local/share/geckon/old"
echo old >"$geckon"
echo old >"$app/Contents/old"
install
same "an update" \
    "$? $("$geckon" version) $(ls -A "$home/.local/share" | tr '\n' ' ')$(find "$home" -name old | wc -l | tr -d ' ')" \
    "0 geckon $version geckon 0"

pretend mv "[ \"\$2\" != '$home/.local/share/geckon' ] || [ -e '$work/once' ] || { touch '$work/once'; exit 1; }; exec /bin/mv \"\$@\""
install
same "an interrupted update puts the old files back" \
    "$? $(ls "$home/.local/share/geckon/initrd") $("$geckon" version)" \
    "1 $home/.local/share/geckon/initrd geckon $version"
honest mv

pretend mv "[ \"\$2\" != '$app' ] || [ -e '$work/twice' ] || { touch '$work/twice'; exit 1; }; exec /bin/mv \"\$@\""
install
same "and the old window too" "$? $(codesign --verify --deep --strict "$app" 2>&1)" "1 "
honest mv

window --dump 300 >/dev/null 2>&1 &
sleep 1
install
same "the window is open: said to open the new one" "$? $(says 'Quit it and open the new one')" "0 1"

install PREFIX="$work/other place"
same "another folder" "$? $("$work/other place/bin/geckon" version)" "0 geckon $version"

pretend docker ':'
install
same "docker is there" "$? $(says 'brings the docker command')" "0 0"

install PATH="$home/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
same "PATH is set already" "$? $(says 'export PATH=')" "0 0"


before=$(md5 -q "$geckon")
printf x >>"$download/$archive"
install
same "a damaged archive" "$? $(says 'damaged') $(md5 -q "$geckon") $(ls -A "$home/.local/share")" "1 1 $before geckon"

env -i HOME="$home" PATH=/usr/bin:/bin "$geckon" uninstall </dev/null >"$work/out" 2>&1
same "uninstall, the open window too" \
    "$? $(find "$home" -type f | wc -l | tr -d ' ') $(pgrep -f "$app/Contents/MacOS/" | wc -l | tr -d ' ')" \
    "0 0 0"

exit $failed
