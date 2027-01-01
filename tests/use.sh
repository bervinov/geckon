#!/bin/bash
# A test of geckon use, https and uninstall without a virtual machine: its own HOME and DOCKER_CONFIG, not the real ones.
# Needs the built program and the docker command. Downloads nothing. To run: tests/use.sh
cd "$(dirname "$0")/.." || exit 1

# Separately and with a check: cd "" would leave us in the project folder, and trap would delete it.
work=$(mktemp -d) && work=$(cd "$work" && pwd -P) || exit 1
trap 'rm -r "$work"' EXIT
unset GECKON_HOME DOCKER_HOST DOCKER_CONTEXT
export HOME=$work/home DOCKER_CONFIG=$work/docker
data=$HOME/.geckon geckon=$work/prefix/bin/geckon
failed=0

same() {
    if [ "$2" = "$3" ]; then
        echo "OK   $1"
    else
        echo "FAIL $1: '$2' instead of '$3'"
        failed=1
    fi
}

says() { grep -c -- "$1" "$work/out"; }
run() { "$geckon" "$@" >"$work/out" 2>&1; }

# uninstall asks only in a terminal window, script pretends to be one. We answer when the question is on the screen.
answer() {
    rm -f "$work/out"
    (
        for _ in $(seq 50); do
            grep -qs forever "$work/out" && break
            sleep .1
        done
        echo "$1"
        sleep .3
    ) | script -q /dev/null "$geckon" uninstall >"$work/out" 2>&1
}

install() {
    mkdir -p "$work/prefix/bin" "$work/prefix/share/geckon" "$data"
    cp target/release/geckon "$geckon" && touch "$work/prefix/share/geckon/initrd"
}

# What geckon use would download from Docker is made here: docker is a copy of the one on this Mac, the others only tell their
# name and version. offer VERSION: they are out in this version.
export GECKON_CLIENT=$work/list
offer() {
    local name file
    rm -rf "$work/offer" && mkdir -p "$work/offer/docker"
    cp "$work/docker.real" "$work/offer/docker/docker"
    tar -czf "$work/offer/docker.tgz" --options gzip:compression-level=1 -C "$work/offer" docker
    for name in docker-compose docker-buildx docker-credential-osxkeychain; do
        printf '#!/bin/sh\n[ "$1" != docker-cli-plugin-metadata ] || exec echo %s\necho %s %s\n' \
            "'{\"SchemaVersion\":\"0.1.0\",\"Vendor\":\"geckon\"}'" "$name" "$1" >"$work/offer/$name"
    done
    for file in docker.tgz docker-compose docker-buildx docker-credential-osxkeychain; do
        echo "${file%.tgz} $1 1 $(shasum -a 256 "$work/offer/$file" | cut -d' ' -f1) file://$work/offer/$file"
    done >"$GECKON_CLIENT"
}

mkdir -p "$HOME" "$DOCKER_CONFIG" "$work/mac"
cp "$(command -v docker)" "$work/docker.real" # follows the links, and here it belongs to no app
ln -s "$work/docker.real" "$work/mac/docker"
PATH=$work/mac:/usr/bin:/bin:/usr/sbin:/sbin
offer 1.0
install
rmdir "$data"
docker context create other --docker host=unix:///other.sock >/dev/null 2>&1
docker context use other >/dev/null 2>&1

docker context create geckon --docker host=ssh://me@geckon >/dev/null 2>&1
run use
code=$?
run uninstall </dev/null
install
rm -r "$data"
same "another context with the same name is left alone" \
    "$code $(docker context inspect geckon --format '{{.Endpoints.docker.Host}}')" \
    "1 ssh://me@geckon"

docker context rm geckon >/dev/null
run use
same "use" \
    "$? $(docker context show) $(docker context inspect geckon --format '{{.Endpoints.docker.Host}}')" \
    "0 geckon unix://$data/docker.sock"
same "use says how to switch back" "$(says 'To switch back to other: geckon use off')" 1

usual=$HOME/.docker/run/docker.sock # Testcontainers looks for Docker here
same "use puts a link where programs look for a socket" "$(readlink "$usual")" "$data/docker.sock"

run use
same "use for the second time" "$? $(says 'already works with geckon') $(cat "$data/docker-context")" "0 1 other"

DOCKER_HOST=unix:///x.sock run use
same "DOCKER_HOST gets in the way" "$? $(says 'unset DOCKER_HOST')" "0 1"

run use off
same "use off" "$? $(docker context show) $([ -e "$HOME/.docker" ] || echo gone)" "0 other gone"

run use off
same "use off for the second time" "$? $(says 'works with other, not with geckon') $(docker context show)" "0 1 other"

mkdir -p "${usual%/*}" && ln -s "$work/gone.sock" "$usual"
run use
left=$(readlink "$usual")
ln -sf "$work/offer" "$usual"
run use
run use off
same "a link that leads nowhere is replaced, the socket of another Docker is left alone" \
    "$left $(readlink "$usual")" "$data/docker.sock $work/offer"
rm -r "$HOME/.docker"

run use
docker context rm other >/dev/null
run use off
same "the previous context was deleted" "$? $(docker context show)" "0 default"

# The docker command itself, with compose and buildx.
bin=$work/prefix/bin plugins=$DOCKER_CONFIG/cli-plugins none=/usr/bin:/bin:/usr/sbin:/sbin
lead() { readlink "$1" | sed "s|$work|.|"; }
again() { # a Mac where geckon has not been yet
    run uninstall </dev/null
    rm -rf "$DOCKER_CONFIG" "$data"
    mkdir "$DOCKER_CONFIG"
    install
}

same "compose and buildx were missing, docker was not: only these two are ours" \
    "$(ls "$bin" | xargs), $(ls "$data/bin" | xargs), $(docker compose), $(docker buildx)" \
    "docker-compose geckon, docker-buildx-1.0 docker-compose-1.0, docker-compose 1.0, docker-buildx 1.0"

again
mv "$work/offer" "$work/away"
PATH=$none run use
same "no docker and no internet" "$? $(says 'could not download') $(ls "$bin")" "1 1 geckon"

mv "$work/away" "$work/offer"
echo '# not what Docker made' >>"$work/offer/docker-buildx"
PATH=$none run use
same "a file with another checksum is refused" "$? $(says 'SHA-256 is different') $(ls "$bin") $(ls "$plugins" 2>&1 | grep -c docker-)" "1 1 geckon 0"

offer 1.0
PATH=$none run use
same "there is no docker: geckon brings it, but not once more what has already arrived" \
    "$? $(says 'There is no docker command on this Mac yet') $(says 'Downloading 2 MB from Docker') $("$bin/docker" context show)" \
    "0 1 1 geckon"
same "and everything that belongs to it" \
    "$("$bin/docker" compose), $("$bin/docker" buildx), $("$bin/docker-compose"), $("$bin/docker-credential-osxkeychain")" \
    "docker-compose 1.0, docker-buildx 1.0, docker-compose 1.0, docker-credential-osxkeychain 1.0"
same "it says that Terminal does not look there yet" "$(says "export PATH=.$bin:")" 1

rm -r "$work/offer"
PATH=$bin:$none run use
same "use for the second time downloads nothing" "$? $(wc -l <"$work/out" | tr -d ' ')" "0 1"

offer 1.1
PATH=$bin:$none run use
same "a newer version takes the place of the old one" \
    "$? $(says 'There is a newer docker') $("$bin/docker" compose) $(ls "$data/bin" | xargs)" \
    "0 1 docker-compose 1.1 docker-1.1 docker-buildx-1.1 docker-compose-1.1 docker-credential-osxkeychain-1.1"

touch "$data/bin/docker-machine"
PATH=$bin:$none run uninstall </dev/null
same "uninstall takes them away, but not a file that is not ours" \
    "$? $(ls "$bin")$(ls "$plugins")$(ls "$data/bin")" \
    "0 docker-machine"

# Another app with a docker of its own, as OrbStack and Docker Desktop have.
other=$work/Other.app/Contents
mkdir -p "$other"
cp "$work/docker.real" "$other/docker"
cp "$work/offer/docker-compose" "$work/offer/docker-buildx" "$other"
lend() {
    again
    mkdir "$plugins"
    ln -sf "$other/docker" "$work/mac/docker"
    ln -s "$other/docker-compose" ../../Other.app/Contents/docker-buildx "$plugins"
}

lend
mv "$work/offer" "$work/away"
run use
same "docker of another app and no internet: it works on" \
    "$? $(says 'could not download.*docker stays as it was') $(docker context show) $(lead "$plugins/docker-compose")" \
    "0 1 geckon ./Other.app/Contents/docker-compose"

mv "$work/away" "$work/offer"
run use
same "docker of another app: geckon brings its own" \
    "$? $(says 'docker is a part of Other.app here') $(lead "$bin/docker") $(lead "$plugins/docker-compose") $(lead "$plugins/docker-buildx")" \
    "0 1 ./home/.geckon/bin/docker-1.1 ./home/.geckon/bin/docker-compose-1.1 ./home/.geckon/bin/docker-buildx-1.1"
same "it says that Terminal finds the other one first" "$(says "export PATH=.$bin:")" 1

ln -sf "$other/docker-compose" "$plugins/docker-compose"
run use
same "the app has taken compose back, and geckon does it again" \
    "$? $(says 'docker-compose is a part of Other.app') $(says Downloading) $(lead "$plugins/docker-compose")" \
    "0 1 0 ./home/.geckon/bin/docker-compose-1.1"

run uninstall </dev/null
same "uninstall puts the links of the app back" \
    "$? $(ls "$bin") $(lead "$plugins/docker-compose") $(lead "$plugins/docker-buildx")" \
    "0  ./Other.app/Contents/docker-compose ./docker/cli-plugins/../../Other.app/Contents/docker-buildx"

again
ln -s "$other" "$plugins"
run use
same "the whole folder for plugins leads into the app: geckon changes nothing in it" \
    "$? $(says 'cli-plugins leads into Other.app') $(says Downloading) $(docker context show) $(ls "$other" | xargs) $(ls "$bin")" \
    "0 1 0 geckon docker docker-buildx docker-compose geckon"

lend
run use
rm -r "$work/Other.app"
PATH=$bin:$none run use
same "without that app everything works on" "$? $(PATH=$bin:$none docker compose) $("$bin/docker" context show)" "0 docker-compose 1.1 geckon"
PATH=$bin:$none run uninstall </dev/null
same "uninstall brings no broken links back" "$? $(ls "$plugins")" "0 "
ln -sf "$work/docker.real" "$work/mac/docker"

# Homebrew: docker finds neither compose nor buildx there.
again
mkdir -p "$work/brew/Cellar/docker/1/bin" "$work/brew/bin" "$work/brew/lib/docker/cli-plugins"
mv "$work/docker.real" "$work/brew/Cellar/docker/1/bin/docker"
ln -s "$work/brew/Cellar/docker/1/bin/docker" "$work/docker.real"
ln -s ../Cellar/docker/1/bin/docker "$work/brew/bin/docker"
cp "$work/offer/docker-compose" "$work/offer/docker-buildx" "$work/brew/lib/docker/cli-plugins"
PATH=$work/brew/bin:$none run use
same "docker from Homebrew stays, geckon only shows it the compose of Homebrew" \
    "$? $(says Downloading) $(ls "$bin") $(lead "$plugins/docker-compose") $(lead "$plugins/docker-buildx")" \
    "0 0 geckon ./brew/lib/docker/cli-plugins/docker-compose ./brew/lib/docker/cli-plugins/docker-buildx"

again
echo '{"cliPluginsExtraDirs":["'"$work/brew/lib/docker/cli-plugins"'"],"credsStore":"osxkeychain"}' >"$DOCKER_CONFIG/config.json"
PATH=$work/brew/bin:$none run use
same "docker knows that folder, only the helper for passwords is missing" \
    "$? $(ls "$data/bin") $(ls "$plugins" 2>/dev/null | wc -l | tr -d ' ')" \
    "0 docker-credential-osxkeychain-1.1 0"

again
mkdir "$plugins"
echo mine >"$plugins/docker-compose"
echo '{"currentContext":"gone"}' >"$DOCKER_CONFIG/config.json"
PATH=$work/brew/bin:$none run use
same "compose put there by hand is left alone, and a context that is gone does not get in the way" \
    "$? $(cat "$plugins/docker-compose") $(docker context show)" \
    "0 mine geckon"

again

{ sleep .3; "$geckon" help 2>"$work/out"; } | true
same "the output was cut off, as in geckon help | head -1" "${PIPESTATUS[0]} $(cat "$work/out")" "141 "

# In place of security, which changes the keychain and shows a window, a fake: it notes the requests and refuses if told to.
mkdir "$work/fake"
printf '#!/bin/sh\necho "$@" >>"%s"\n[ ! -e "%s" ]\n' "$work/asked" "$work/refuse" >"$work/fake/security"
chmod +x "$work/fake/security"
PATH=$work/fake:$PATH
crt=$data/https.crt
asked() { tail -1 "$work/asked"; }
print() { openssl x509 -in "$1" -noout -fingerprint -sha256 | sed 's/.*=//; s/://g'; }
touch "$work/refuse"
run https on
same "https on, but the user refused macOS: nothing is left" \
    "$? $(says 'https stays off') $(ls "$data" | grep -c https) $(grep -c 'delete-certificate -t -Z' "$work/asked")" \
    "1 1 0 1"

rm "$work/refuse"
run https on
same "https on" "$? $(stat -f %Lp "$data/https.key") $(asked)" "0 600 add-trusted-cert -r trustRoot -p ssl $crt"

own=$(print "$crt")
touch "$work/refuse"
run https on
same "https on once more and a refusal: the old authority is intact" "$? $(ls "$data" | grep -c https) $(print "$crt")" "1 2 $own"

run https off
same "https off, but the user refused macOS: the key is gone already, and it says what is left" \
    "$? $(says 'the key is deleted, but macOS') $(ls "$data" | grep https)" \
    "1 1 https.crt"

rm "$work/refuse"
run https off
same "https off" \
    "$? $(says 'https is off') $(ls "$data" | grep -c https) $(asked)" \
    "0 1 0 delete-certificate -t -Z $own"

run https off
same "https off for the second time" "$? $(says 'https is already off')" "0 1"

run https
same "https without on or off" "$? $(says 'geckon https on')" "2 1"

run https on
own=$(print "$crt")

apps=$HOME/Applications
window() { mkdir -p "$apps/geckon.app/Contents" && echo "<string>$1</string>" >"$apps/geckon.app/Contents/Info.plist"; }
run use
run autostart on
touch "$data/disk.img"
window io.geckon.app
same "status --json: off, autostart is on" \
    "$("$geckon" status --json | grep -c '"autostart":true.*"state":"off"') $("$geckon" status --json >/dev/null; echo $?)" \
    "1 1"

answer no
same "uninstall: the context and autostart are gone" \
    "$(docker context ls -q) $(find "$HOME/Library" -name '*.plist' | wc -l | tr -d ' ')" \
    "default 0"
same "uninstall: the program and the window are gone" "$(find "$work/prefix" "$apps" -type f | wc -l | tr -d ' ')" 0
same "uninstall: macOS no longer trusts the https authority" \
    "$(asked) $(ls "$data" | grep -c https)" \
    "delete-certificate -t -Z $own 0"
same "the answer no keeps the data" "$(says 'They are kept') $(ls "$data"/disk.img)" "1 $data/disk.img"

install
window com.example.geckon
run uninstall </dev/null
same "without a terminal the data stays" "$? $(says 'They are kept') $(ls "$data"/disk.img)" "0 1 $data/disk.img"
same "an app called geckon.app that is not ours is intact" "$(find "$apps" -type f | wc -l | tr -d ' ')" 1
rm -r "$apps"

install
echo foreign >"$data/notes.txt"
answer yes
same "a file that is not ours is not deleted" "$(ls "$data") $(says 'Other files are left')" "notes.txt 1"

rm -r "$data"
mkdir "$work/volume"
ln -s "$work/volume" "$data"
install
touch "$data/disk.img"
echo foreign >"$work/volume/photo"
answer yes
same "the folder is a link: other files on that disk are intact" "$(ls "$work/volume")" photo

rm "$work/volume/photo"
install
touch "$data/disk.img" "$data/config"
mkdir "$data/probe"
touch "$data/probe/file"
answer yes
same "the answer yes deletes everything" \
    "$(says 'the data is deleted') $(ls -A "$HOME" | tr '\n' ' ')$(ls "$work" | grep -c volume)" \
    "1 Library 0"

install
touch "$work/big.img"
ln -s "$work/big.img" "$data/disk.img"
answer yes
same "the disk moved away by a link is deleted too" "$(says 'the data is deleted') $(ls "$work" | grep -c big)" "1 0"

# geckon inside geckon.app, as it comes in the disk image. The button of the window runs use --path, and after that Terminal
# finds everything. zsh here is the real one, only without the settings of this Mac in /etc.
rm -rf "$HOME" "$DOCKER_CONFIG" && mkdir -p "$HOME" "$DOCKER_CONFIG"
app=$HOME/Applications/geckon.app local=$HOME/.local/bin zshrc=$HOME/.zshrc
inside=$app/Contents/Helpers/geckon
mkdir -p "$app/Contents/Helpers" "$app/Contents/Resources/linux"
cp target/release/geckon "$inside" && touch "$app/Contents/Resources/linux/initrd"
echo "<string>io.geckon.app</string>" >"$app/Contents/Info.plist"
printf '#!/bin/sh\nPATH=%s\nexec /bin/zsh -f -c "[ ! -e %s ] || . %s; $2"\n' "$none" "$zshrc" "$zshrc" >"$work/zsh"
chmod +x "$work/zsh"
terminal() { env -i HOME="$HOME" "$work/zsh" -ilc "$1" 2>&1 | sed "s|$HOME|~|g" | xargs; }
button() { PATH=$none SHELL=${1:-$work/zsh} "$inside" use --path >"$work/out" 2>&1; }

printf 'echo hello\nalias a=b' >"$zshrc"
button
same "the button of the window: docker, and the links lead into the app" \
    "$? $(ls "$local" | xargs) $(lead "$local/geckon") $(docker context show)" \
    "0 docker docker-compose docker-credential-osxkeychain geckon ./home/Applications/geckon.app/Contents/Helpers/geckon geckon"
same "a new window finds both commands" \
    "$(says 'Open a new Terminal window') $(terminal 'command -v docker geckon; geckon version')" \
    "1 hello ~/.local/bin/docker ~/.local/bin/geckon geckon $(make -s version)"
button
same "once more: no second line" "$? $(says 'already works') $(grep -c '# geckon$' "$zshrc") $(says 'new Terminal window')" "0 1 1 0"

echo 'export DOCKER_HOST=unix:///x.sock' >>"$zshrc"
button
same "Terminal has a DOCKER_HOST of its own" "$? $(says 'its own DOCKER_HOST.*Remove it')" "1 1"
printf 'echo hello\nalias a=b\n' >"$work/mine"

"$inside" autostart on >/dev/null
service=$(cat "$HOME"/Library/LaunchAgents/*.plist)
"$local/geckon" autostart on >/dev/null
same "the service is the same from the link and from the app" \
    "$(grep -c "<string>$inside</string>" <<<"$service") $(grep -c 'AssociatedBundleIdentifiers.*io.geckon.app' <<<"$service") $(diff <(echo "$service") "$HOME"/Library/LaunchAgents/*.plist)" \
    "1 1 "

# The start ends at the wrong setting, so nothing really runs here.
moved="$HOME/My & apps/geckon.app" && mkdir "$HOME/My & apps" && mv "$app" "$moved"
GECKON_CPUS=none "$moved/Contents/Helpers/geckon" start >/dev/null 2>&1
same "the app was moved: after the next start the command and the service lead to its new place" \
    "$(lead "$local/geckon") $(grep -c '/My &amp; apps/geckon.app/Contents/Helpers/geckon</string><string>start' "$HOME"/Library/LaunchAgents/*.plist)" \
    "./home/My & apps/geckon.app/Contents/Helpers/geckon 1"
touch "$work/stamp" && GECKON_CPUS=none "$local/geckon" start >/dev/null 2>&1
same "and the start after that leaves them alone" "$(find "$HOME/Library/LaunchAgents" "$local" -newer "$work/stamp" | wc -l | tr -d ' ')" 0
mv "$moved" "$app" && rmdir "$HOME/My & apps" && GECKON_CPUS=none "$inside" start >/dev/null 2>&1

mv "$zshrc" "$work/dotfiles" && ln -s "$work/dotfiles" "$zshrc"
sed -i '' /DOCKER_HOST/d "$work/dotfiles"
geckon=$local/geckon
run uninstall </dev/null
same "uninstall takes the links and the line away, the app is up to the user" \
    "$? $(ls "$local" "$HOME/Library/LaunchAgents" | grep -c 'geckon\|docker') $(says "drag $app to the Trash") $(ls "$inside")" \
    "0 0 1 $inside"
same "the other settings of zsh are as they were, and the link to them too" "$(diff "$zshrc" "$work/mine" 2>&1) $(lead "$zshrc")" " ./dotfiles"

chmod 444 "$work/dotfiles"
button
same "the settings cannot be changed: it says which folder to add" "$? $(says "Add this folder to PATH.*$local")" "1 1"
rm "$zshrc"
button /bin/bash
same "another shell: the same advice, and no settings for zsh" "$? $(says "Add this folder to PATH.*$local") $(ls -A "$HOME" | grep -c zshrc)" "1 1 0"

rm "$local/geckon"
echo mine >"$local/geckon"
button
"$inside" uninstall </dev/null >/dev/null 2>&1
same "another geckon in ~/.local/bin is left alone" "$(cat "$local/geckon") $(ls "$local")" "mine geckon"
geckon=$work/prefix/bin/geckon
install
run uninstall </dev/null
same "uninstall of geckon from the archive does not touch the app from the disk image" "$? $(ls "$inside")" "0 $inside"

# A new file in the geckon folder must be added to FILES, or uninstall will leave it behind. geckon for a server has a folder
# of its own.
names() { grep -oE '"[^"]+"' | sort -u; }
used=$(grep -rohE --exclude-dir=server '0\.join\("[^"]+"\)' src | names)
same "uninstall knows all files of geckon" \
    "$(comm -23 <(echo "$used") <(sed -n '/^pub const FILES/,/^];/p' src/home.rs | names))$(echo "$used" | grep -c disk.img)" \
    2

exit $failed
