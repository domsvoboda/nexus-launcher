#!/usr/bin/env bash
# Per-user installer for the official native Nexus Launcher AppImage.
set -euo pipefail
umask 077
export LC_ALL=C

repo=https://github.com/domsvoboda/nexus-launcher
asset=Nexus-x86_64.AppImage
desktop_name=org.xodusgaming.nexus.desktop
icon_name=org.xodusgaming.nexus.png
# Same artwork as the AppImage, pinned independently of GitHub Latest.
icon_url=https://raw.githubusercontent.com/domsvoboda/nexus-launcher/f2c71e21da47fcbfb5f9076d4669e371bbab9c2b/assets/icon.png
icon_size=22532
icon_hash=4a704edafef74b5f4fdcf1d27647e54bd8045874e57b01b592b3b3ffc6dfae34
stage=
die() { printf 'Nexus installer: %s\n' "$*" >&2; exit 1; }
cleanup() {
    if [[ -n "$stage" ]]; then
        rm -f -- "$stage/$asset" "$stage/checksum" "$stage/receipt" "$stage/desktop" "$stage/icon"
        rmdir -- "$stage" 2>/dev/null || :
    fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

[[ $# == 0 ]] || die 'Run bash install.sh without arguments to open the menu.'
(( EUID != 0 )) || die 'Run as your regular user, without sudo.'
[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] || die 'x86-64 Linux is required.'

printf '\nNexus Launcher installer\n\n1) Install\n2) Upgrade\n3) Uninstall\n0) Exit\n\n'
while :; do
    printf 'Choose an option [0-3]: '
    read -r choice || exit 0
    case $choice in
        1) action=install; break ;;
        2) action=upgrade; break ;;
        3) action=uninstall; break ;;
        0|'') exit 0 ;;
        *) printf 'Enter 1, 2, 3 or 0.\n' ;;
    esac
done
if [[ $action == uninstall ]]; then
    printf 'Remove Nexus Launcher, keeping games, saves and settings? [y/N]: '
    read -r yes || exit 0
    case $yes in y|Y|yes|YES) ;; *) printf 'Uninstall cancelled.\n'; exit 0 ;; esac
fi

absolute() { [[ $1 == /* && $1 != / && $1 != *[[:cntrl:]]* && $(realpath -ms -- "$1") == "$1" ]]; }
safe_dir() {
    local mode forbidden=${2:-022}
    absolute "$1" && [[ $(realpath -m -- "$1") == "$1" && -d $1 && -O $1 && ! -L $1 ]] || return 1
    mode=$(stat -c '%a' -- "$1") || return 1
    (( (8#$mode & 8#$forbidden) == 0 ))
}
safe_home_chain() {
    local path=$HOME uid mode
    while [[ $path != / ]]; do
        read -r uid mode < <(stat -c '%u %a' -- "$path") || return 1
        if [[ $uid != "$EUID" && $uid != 0 ]]; then return 1; fi
        if (( (8#$mode & 8#022) != 0 )); then
            [[ $uid == 0 ]] && (( (8#$mode & 8#1000) != 0 )) || return 1
        fi
        path=${path%/*}
        path=${path:-/}
    done
}
safe_file() {
    local mode links
    [[ -f $1 && -O $1 && ! -L $1 ]] || return 1
    read -r mode links < <(stat -c '%a %h' -- "$1") || return 1
    [[ $links == 1 ]] && (( (8#$mode & 8#6022) == 0 ))
}
path_exists() { [[ -e $1 || -L $1 ]]; }
tag_pattern='native-v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)'
valid_tag() { [[ ${#1} -le 50 && $1 =~ ^$tag_pattern$ ]]; }
digest() { local result; result=$(sha256sum < "$1") && printf '%s\n' "${result%% *}"; }
publish_new() {
    mv -nT -- "$1" "$2" && ! path_exists "$1" || die "File already exists or could not be installed: $2"
}

absolute "${HOME:-}" && safe_dir "$HOME" && safe_home_chain || die 'HOME and its parent directories must have a trusted owner and cannot be shared for writing.'
standard=$HOME/.local/opt
alternate=$HOME/.nexus-appimage
parent=$standard
for ancestor in "$HOME/.local" "$standard" "$alternate"; do
    if [[ -d $ancestor && ! -x $ancestor ]]; then
        die 'An installation location cannot be inspected. Nothing was changed.'
    fi
done
if path_exists "$standard/nexus-launcher" && path_exists "$alternate/nexus-launcher"; then
    die 'Two installation locations were found. Neither was changed.'
elif path_exists "$alternate/nexus-launcher"; then
    parent=$alternate
elif [[ $action == install ]] && ! path_exists "$standard/nexus-launcher"; then
    # Do not place a persistent executable below a replaceable directory.
    # Retain this location on later runs, even if the user fixes XDG modes.
    if { path_exists "$HOME/.local" && ! safe_dir "$HOME/.local"; } \
        || { path_exists "$standard" && ! safe_dir "$standard"; }; then
        parent=$alternate
    fi
fi
dir=$parent/nexus-launcher
image=$dir/$asset
receipt=$dir/.installer-receipt-v1
if [[ $action == install ]]; then
    absolute "$parent" && [[ $(realpath -m -- "$parent") == "$parent" ]] || die 'The installation path contains a symbolic link.'
    mkdir -p -- "$parent"
    if [[ $parent == "$standard" ]]; then
        safe_dir "$HOME/.local" || die 'The existing installation is below a group-writable .local directory. Nothing was changed.'
    fi
    safe_dir "$parent" || die 'The installation parent is not an owned, safe directory.'
    if ! path_exists "$dir"; then mkdir -m700 -- "$dir" || [[ -d "$dir" ]]; fi
elif ! path_exists "$dir"; then
    if [[ $action == uninstall ]]; then printf 'No managed installation found.\n'; exit 0; fi
    die 'No installation found. Choose Install first.'
fi
safe_dir "$dir" || die 'The installation directory is not an owned, safe directory.'
command -v flock >/dev/null || die 'flock (util-linux) is required.'
exec {lock}< "$dir"
flock -x "$lock"
[[ $dir -ef /proc/$$/fd/$lock ]] || die 'The installation directory changed. Please retry.'
shared_uninstall=0
if [[ $action == uninstall && $parent == "$standard" ]] && { ! safe_dir "$HOME/.local" || ! safe_dir "$parent"; }; then
    safe_dir "$HOME/.local" 002 && safe_dir "$parent" 002 && safe_dir "$dir" \
        || die 'The installation directory is not an owned, safe directory.'
    shared_uninstall=1
else
    safe_dir "$parent" && safe_dir "$dir" || die 'The installation directory changed. Please retry.'
    if [[ $parent == "$standard" ]]; then
        safe_dir "$HOME/.local" || die 'The existing installation is below a group-writable .local directory. Nothing was changed.'
    fi
fi
installed_image=$image
installed_icon=$dir/$icon_name
if (( shared_uninstall )); then
    # Unlink only managed files inside the directory we actually opened and
    # locked, not another directory swapped in via its group-writable parent.
    pinned=/proc/$$/fd/$lock
    [[ $dir -ef $pinned && -O $pinned ]] && mode=$(stat -Lc '%a' -- "$pinned") \
        && (( (8#$mode & 8#022) == 0 )) || die 'The installation directory changed. Please retry.'
    dir=$pinned
    image=$dir/$asset
    receipt=$dir/.installer-receipt-v1
fi
icon=$dir/$icon_name

initial=1
recorded=()
if path_exists "$receipt"; then
    initial=0
    safe_file "$receipt" && (( $(stat -c '%s' -- "$receipt") <= 2048 )) || die 'Invalid installation receipt.'
    mapfile -t recorded < "$receipt"
    (( ${#recorded[@]} >= 2 && ${#recorded[@]} <= 4 )) || die 'Invalid installation receipt.'
    [[ ${recorded[0]} == nexus-appimage-installer-v1 ]] || die 'Invalid installation receipt.'
    applications=${recorded[1]}
    for row in "${recorded[@]:2}"; do
        [[ $row =~ ^[0-9a-f]{64}\ $tag_pattern$ ]] || die 'Invalid AppImage identity in the receipt.'
    done
else
    # A previous run may have created the empty directory before a download failed.
    shopt -s dotglob nullglob
    entries=("$dir"/*)
    (( ${#entries[@]} == 0 )) || die 'An existing installation directory is not managed by this installer.'
    applications=${XDG_DATA_HOME:-$HOME/.local/share}/applications
fi
absolute "$applications" && [[ ${applications##*/} == applications ]] || die 'Invalid desktop applications path.'
desktop=$applications/$desktop_name

current_hash= current_tag=
if path_exists "$image"; then
    safe_file "$image" && (( $(stat -c '%s' -- "$image") <= 268435456 )) || die 'Unsafe installed AppImage. It was left alone.'
    current_hash=$(digest "$image")
    for row in "${recorded[@]:2}"; do
        if [[ ${row%% *} == "$current_hash" ]]; then current_tag=${row#* }; fi
    done
    [[ -n $current_tag ]] || die 'The installed AppImage differs from the receipt. It was left alone.'
fi

verified_icon() {
    safe_file "$1" && [[ $(stat -c '%s' -- "$1") == "$icon_size" && $(digest "$1") == "$icon_hash" ]]
}
ensure_menu_icon() {
    if path_exists "$icon"; then verified_icon "$icon"; return; fi
    curl "${curl_args[@]}" --max-time 30 --max-filesize "$icon_size" --output "$stage/icon" "$icon_url" \
        && verified_icon "$stage/icon" && mv -nT -- "$stage/icon" "$icon" && verified_icon "$icon"
}
menu_entry() {
    printf '[Desktop Entry]\nType=Application\nName=Nexus Launcher\nExec="%s"\nIcon=%s\nTerminal=false\nCategories=Game;\nStartupWMClass=org.xodusgaming.nexus\nX-Nexus-AppImage-Installer=true\n' "$installed_image" "$1"
}
owned_menu() {
    safe_file "$1" && (( $(stat -c '%s' -- "$1") <= 8192 )) \
        && { cmp -s -- "$1" <(menu_entry "$installed_icon") || cmp -s -- "$1" <(menu_entry applications-games); }
}
manage_menu() {
    case $installed_image in
        *['\"`$%']*) printf 'Desktop entry skipped for this installation path. Open the AppImage directly.\n' >&2; return ;;
    esac
    if [[ $action != uninstall ]]; then
        [[ $(realpath -m -- "$applications") == "$applications" ]] && mkdir -p -- "$applications" || return
    fi
    safe_dir "$applications" || return 0
    if (( shared_uninstall )); then
        local apps_fd apps mode
        exec {apps_fd}< "$applications" || return 0
        apps=/proc/$$/fd/$apps_fd
        if [[ $applications -ef $apps && -O $apps ]] && mode=$(stat -Lc '%a' -- "$apps") \
            && (( (8#$mode & 8#022) == 0 )); then
            local desktop=$apps/$desktop_name
            if owned_menu "$desktop"; then
                rm -- "$desktop"
            fi
        fi
        exec {apps_fd}<&-
        return 0
    fi
    if path_exists "$desktop" && ! owned_menu "$desktop"; then
        printf 'Existing desktop entry kept as-is: %s\n' "$desktop" >&2
        return 0
    fi
    if [[ $action == uninstall ]]; then
        if owned_menu "$desktop"; then rm -- "$desktop"; fi
        return 0
    fi

    local entry_icon=$installed_icon temp
    if ! ensure_menu_icon; then
        printf 'Could not install the Nexus icon. The AppImage is still ready to use.\n' >&2
        if path_exists "$desktop"; then return 0; fi
        entry_icon=applications-games
    fi
    if cmp -s -- "$desktop" <(menu_entry "$entry_icon"); then return 0; fi
    temp=$(mktemp -- "$applications/.nexus-installer.XXXXXXXX") || return
    if ! menu_entry "$entry_icon" > "$temp" || ! {
        if owned_menu "$desktop"; then mv -fT -- "$temp" "$desktop"; else mv -nT -- "$temp" "$desktop"; fi
    }; then
        printf 'Could not update the desktop entry. Open the AppImage directly.\n' >&2
    fi
    rm -f -- "$temp"
}

if [[ $action == uninstall ]]; then
    if (( initial )); then printf 'No managed installation found.\n'; exit 0; fi
    if [[ -n $current_hash ]]; then
        safe_file "$image" && [[ $(digest "$image") == "$current_hash" ]] || die 'The AppImage changed before uninstall.'
        rm -- "$image"
    fi
    manage_menu || :
    if verified_icon "$icon"; then rm -- "$icon"; fi
    shopt -s dotglob nullglob
    entries=("$dir"/*)
    if (( ${#entries[@]} == 1 )) && [[ ${entries[0]} == "$receipt" ]]; then
        rm -- "$receipt"
        if (( ! shared_uninstall )); then rmdir -- "$dir"; fi
    fi
    printf 'Nexus Launcher removed. Games, saves, runtimes and settings were kept.\n'
    exit 0
fi
if [[ $action == install && -n $current_hash ]]; then die 'Nexus is already installed. Choose Upgrade.'; fi
if [[ $action == upgrade && -z $current_hash ]]; then die 'No managed AppImage found. Choose Install first.'; fi

command -v curl >/dev/null || die 'curl is required to download the AppImage.'
curl_args=(-q --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --connect-timeout 15 --max-redirs 5)
download() {
    local final
    final=$(curl "${curl_args[@]}" --max-time "$1" --max-filesize "$2" --output "$3" --write-out '%{url_effective}' "$4") || return 1
    case $final in
        "$4"|https://release-assets.githubusercontent.com/*|https://objects.githubusercontent.com/*) ;;
        *) die 'Unexpected GitHub asset redirect. Nothing was replaced.' ;;
    esac
}
latest=$(curl "${curl_args[@]}" --head --max-time 60 --output /dev/null --write-out '%{url_effective}' "$repo/releases/latest") || die 'Could not resolve the latest GitHub release.'
tag=${latest##*/}
[[ $latest == "$repo/releases/tag/$tag" ]] && valid_tag "$tag" || die 'GitHub Latest is not a stable native Nexus release. Nothing was installed.'
if [[ -n $current_tag && $(printf '%s\n' "$current_tag" "$tag" | sort -V | head -n1) != "$current_tag" ]]; then
    die 'GitHub Latest is older than the installed release. Downgrade refused.'
fi

stage=$(mktemp -d -- "$parent/.nexus-installer.XXXXXXXX")
[[ $(stat -c '%d' -- "$stage") == "$(stat -c '%d' -- "$dir")" ]] || die 'Installer staging and destination must be on the same filesystem.'
base=$repo/releases/download/$tag
download 60 512 "$stage/checksum" "$base/$asset.sha512sum" || die 'Could not download the official checksum.'
[[ -s $stage/checksum && $(stat -c '%s' -- "$stage/checksum") -le 512 ]] || die 'Invalid checksum file.'
mapfile -t sums < "$stage/checksum"
(( ${#sums[@]} == 1 )) && [[ ${sums[0]} =~ ^([0-9a-f]{128})\ [\ \*]Nexus-x86_64\.AppImage$ ]] || die 'The checksum does not name the official AppImage.'
expected=${BASH_REMATCH[1]}
download 900 268435456 "$stage/$asset" "$base/$asset" || die 'Could not download the AppImage.'
[[ -s $stage/$asset && $(stat -c '%s' -- "$stage/$asset") -le 268435456 ]] || die 'Invalid AppImage size.'
read -r actual _ < <(sha512sum < "$stage/$asset")
[[ $actual == "$expected" ]] || die 'AppImage verification failed. Nothing was replaced.'
header=$(od -An -v -tx1 -N20 -- "$stage/$asset" | tr -d '[:space:]')
[[ $header =~ ^7f454c46020101..414902..............3e00$ ]] || die 'Expected a Linux x86-64 Type 2 AppImage.'
next_hash=$(digest "$stage/$asset")
chmod 700 -- "$stage/$asset"

if [[ -n $current_hash ]]; then
    safe_file "$image" && [[ $(digest "$image") == "$current_hash" ]] || die 'The AppImage changed while downloading.'
    if [[ $current_tag == "$tag" && $current_hash != "$next_hash" ]]; then
        die 'GitHub changed the AppImage for the installed tag. Nothing was replaced.'
    fi
fi

# Record both hashes before swapping so interruption leaves either image recognized.
write_receipt() {
    {
        printf 'nexus-appimage-installer-v1\n%s\n' "$applications"
        if [[ $# == 1 && -n $current_hash && $current_hash != "$next_hash" ]]; then
            printf '%s %s\n' "$current_hash" "$current_tag"
        fi
        printf '%s %s\n' "$next_hash" "$tag"
    } > "$stage/receipt"
    sync -- "$stage/receipt"
    mv -fT -- "$stage/receipt" "$receipt"
    sync -- "$dir"
}
write_receipt pending
sync -- "$stage/$asset"
if [[ -z $current_hash ]]; then
    publish_new "$stage/$asset" "$image"
elif [[ $current_hash != "$next_hash" ]]; then
    mv -fT -- "$stage/$asset" "$image"
else
    printf 'Nexus Launcher is already up to date.\n'
fi
sync -- "$dir"
write_receipt
manage_menu || :
printf 'Nexus Launcher %s ready at %s\n' "${tag#native-v}" "$image"
