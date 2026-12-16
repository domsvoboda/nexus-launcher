#!/usr/bin/env bash
# Offline installer/menu tests. No fixture is executed.
set -euo pipefail
umask 077
root=$(realpath -e -- "${1:?pass an empty temporary test directory}")
[[ -d $root && -O $root && -z $(ls -A -- "$root") ]] || exit 1
script=$(realpath -e -- "$(dirname -- "$0")/install.sh")
mkdir -- "$root/bin" "$root/releases" "$root/home with spaces"
export HOME="$root/home with spaces" XDG_DATA_HOME="$root/data" FIXTURE="$root/releases"
export PATH="$root/bin:$PATH"
dir=$HOME/.local/opt/nexus-launcher
image=$dir/Nexus-x86_64.AppImage
icon=$dir/org.xodusgaming.nexus.png
desktop=$XDG_DATA_HOME/applications/org.xodusgaming.nexus.desktop
cp -- "$(dirname -- "$script")/../assets/icon.png" "$FIXTURE/logo.png"
cp -- "$FIXTURE/logo.png" "$FIXTURE/bad-logo.png"
printf 'x' | dd of="$FIXTURE/bad-logo.png" conv=notrunc status=none
mkdir -p -- "$XDG_DATA_HOME/nexus/profile/saves"
printf 'user save\n' > "$XDG_DATA_HOME/nexus/profile/saves/keep"

cat > "$root/bin/curl" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
output= header= last=
while (( $# )); do
    case $1 in
        --head) header=true ;;
        --output) output=$2; shift ;;
        https://github.com/*|https://raw.githubusercontent.com/*) last=$1 ;;
    esac
    shift
done
repo=https://github.com/domsvoboda/nexus-launcher/releases
if [[ $header && $last == "$repo/latest" ]]; then
    printf '%s/tag/%s' "$repo" "$(<"$FIXTURE/latest")"
elif [[ $last == "$repo/download/"* && $output != /dev/null && -n $output ]]; then
    relative=${last#"$repo/download/"}
    [[ $relative =~ ^native-v[0-9.]+/Nexus-x86_64\.AppImage(\.sha512sum)?$ ]] || exit 2
    cp -- "$FIXTURE/$relative" "$output"
    printf '%s' "${FIXTURE_REDIRECT:-$last}"
elif [[ $last =~ ^https://raw\.githubusercontent\.com/domsvoboda/nexus-launcher/[0-9a-f]{40}/assets/icon\.png$ && -n $output ]]; then
    cp -- "$FIXTURE/${FIXTURE_ICON:-logo.png}" "$output"
else
    exit 2
fi
MOCK
chmod 700 -- "$root/bin/curl"

fixture() {
    local tag=$1
    mkdir -- "$FIXTURE/$tag"
    printf '\177ELF\002\001\001\000AI\002\000\000\000\000\000\002\000\076\000%s' "$tag" > "$FIXTURE/$tag/Nexus-x86_64.AppImage"
    (cd -- "$FIXTURE/$tag"; sha512sum Nexus-x86_64.AppImage > Nexus-x86_64.AppImage.sha512sum)
}
call() { printf '%b\n' "$1" | bash "$script" > "$root/menu.log" 2>&1; }
reject() {
    local input=$1 pattern=$2
    if call "$input"; then printf 'Expected failure: %s\n' "$pattern" >&2; exit 1; fi
    grep -Fq -- "$pattern" "$root/menu.log"
}

fixture native-v1.2.3
fixture native-v1.2.4
fixture native-v1.2.5
call '0'; test ! -e "$dir"
grep -Fq '3) Uninstall' "$root/menu.log"
printf 'v0.5.1\n' > "$FIXTURE/latest"
reject '1' 'not a stable native Nexus release'; test ! -e "$image"
printf 'native-v1.2.3\n' > "$FIXTURE/latest"
call 'wrong\n1'; cmp -- "$image" "$FIXTURE/native-v1.2.3/Nexus-x86_64.AppImage"
test -x "$image"; test -f "$desktop"
grep -Fxq -- "Exec=\"$image\"" "$desktop"
grep -Fxq -- "Icon=$icon" "$desktop"; cmp -- "$icon" "$FIXTURE/logo.png"
reject '1' 'already installed'

# Simulate an existing unmodified launcher created before artwork was installed.
mv -- "$icon" "$root/installed-logo.png"
entry=$(<"$desktop")
printf '%s\n' "${entry/"Icon=$icon"/Icon=applications-games}" > "$desktop"
FIXTURE_ICON=bad-logo.png call '2'
grep -Fq 'Could not install the Nexus icon' "$root/menu.log"
grep -Fxq 'Icon=applications-games' "$desktop"; test ! -e "$icon"
call '2'; grep -Fq 'already up to date' "$root/menu.log"
grep -Fxq -- "Icon=$icon" "$desktop"; cmp -- "$icon" "$FIXTURE/logo.png"
printf 'native-v1.2.5\n' > "$FIXTURE/latest"
printf 'tamper' >> "$FIXTURE/native-v1.2.5/Nexus-x86_64.AppImage"
reject '2' 'verification failed'; cmp -- "$image" "$FIXTURE/native-v1.2.3/Nexus-x86_64.AppImage"
printf 'native-v1.2.4\n' > "$FIXTURE/latest"
export FIXTURE_REDIRECT=https://example.invalid/fixture
reject '2' 'Unexpected GitHub asset redirect'; cmp -- "$image" "$FIXTURE/native-v1.2.3/Nexus-x86_64.AppImage"
unset FIXTURE_REDIRECT
call '2'; cmp -- "$image" "$FIXTURE/native-v1.2.4/Nexus-x86_64.AppImage"
printf 'native-v1.2.3\n' > "$FIXTURE/latest"
reject '2' 'Downgrade refused'
call '3\nn'; test -e "$image"
call '3\ny'; test ! -e "$image"; test ! -e "$desktop"; test ! -e "$icon"; test ! -e "$dir"
test "$(<"$XDG_DATA_HOME/nexus/profile/saves/keep")" = 'user save'

mkdir -m700 -p -- "$dir"
ln -s -- "$XDG_DATA_HOME/nexus/profile/saves/keep" "$image"
reject '1' 'not managed by this installer'; test -L "$image"
reject '3\ny' 'not managed by this installer'; test -L "$image"
test "$(realpath -e -- "$image")" = "$XDG_DATA_HOME/nexus/profile/saves/keep"
rm -- "$image"
printf 'custom desktop\n' > "$desktop"
call '1'; grep -Fxq 'custom desktop' "$desktop"; test ! -e "$icon"
printf 'external modification' >> "$image"
reject '3\ny' 'differs from the receipt'; test -e "$image"
cp -- "$FIXTURE/native-v1.2.3/Nexus-x86_64.AppImage" "$image"
printf 'unrelated notes\n' > "$dir/notes.txt"
call '3\ny'; test ! -e "$image"; test -f "$dir/notes.txt"; grep -Fxq 'custom desktop' "$desktop"
test "$(<"$XDG_DATA_HOME/nexus/profile/saves/keep")" = 'user save'

# Simulate relocating XDG after install. Do not follow the link to delete an entry.
other=$root/relocated-data
export HOME=$root/xdg-test-home
mkdir -m700 -- "$HOME"
image=$HOME/.local/opt/nexus-launcher/Nexus-x86_64.AppImage
icon=${image%/*}/org.xodusgaming.nexus.png
export XDG_DATA_HOME=$root/original-data
call '1'
test "$(realpath -e -- "$XDG_DATA_HOME")" = "$root/original-data"
mv -- "$XDG_DATA_HOME" "$other"
ln -s -- "$other" "$XDG_DATA_HOME"
printf 'native-v1.2.4\n' > "$FIXTURE/latest"
call '2'; cmp -- "$image" "$FIXTURE/native-v1.2.4/Nexus-x86_64.AppImage"
chmod g+w -- "$HOME/.local/opt"
call '3\ny'; test ! -e "$image"; test ! -e "$icon"; test -f "$other/applications/org.xodusgaming.nexus.desktop"
printf 'PASS: menu, verified launcher icon, desktop migration, install, upgrade, checksum failure, downgrade, uninstall, symlink and user-data preservation.\n'
