#!/bin/sh
# Standalone installer and release preparation used by the managed CLI.
set -eu
umask 077
export LC_ALL=C
fail() { printf '%s\n' "th: $*" >&2; exit 1; }
root=${HOME:?Set HOME}/.th
case "$HOME" in /*) ;; *) fail 'Use an absolute HOME.' ;; esac
source=https://github.com/justaskwell/team-harness/releases
version='' mode=install agents=auto
while [ "$#" -gt 0 ]; do
    case "$1" in
        --version) version=${2:?Missing version}; version=${version#v}; shift ;;
        --agents) agents=${2:?Use codex or none}; shift ;;
        --bootstrap) mode=bootstrap; agents=none ;;
        --prepare) mode=prepare; agents=none ;;
        *) fail 'Usage: install.sh [--version X.Y.Z] [--agents codex|none]' ;;
    esac
    shift
done
case "$agents" in
    auto) agents=none; if command -v codex >/dev/null 2>&1; then agents=codex; fi ;;
    codex|none) ;;
    *) fail 'Unknown agent. Select codex or none.' ;;
esac
case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) platform=aarch64-apple-darwin ;;
    Linux-x86_64) platform=x86_64-unknown-linux-gnu ;;
    *) fail 'This release supports macOS arm64 and Linux x86-64.' ;;
esac
fetch() {
    curl -q -fsSL --proto '=https' --proto-redir '=https' --max-redirs 4 \
        --connect-timeout 8 --max-time 45 --max-filesize 134217728 "$1" -o "$2" ||
        fail "Download failed for ${1##*/}. Check connectivity and release availability before retrying."
}
check_version() {
    case "$1" in *[!0-9.]*|'') return 1 ;; esac
    printf '%s\n' "$1" | grep -Eq '^(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})$'
}
verify() {
    if command -v sha256sum >/dev/null 2>&1; then sha256sum -c "$1" >/dev/null
    else shasum -a 256 -c "$1" >/dev/null; fi
}
replace_link() {
    ln -s "$1" "$tmp/link"
    case "$platform" in
        *darwin) mv -fh "$tmp/link" "$2" ;;
        *) mv -fT "$tmp/link" "$2" ;;
    esac
}
# Use a literal HOME reference so paths with spaces work in future shells.
add_to_profile() {
    profile=$HOME/$1
    # shellcheck disable=SC2016
    line='case ":$PATH:" in *":$HOME/.th/bin:"*) ;; *) export PATH="${PATH:+$PATH:}$HOME/.th/bin" ;; esac'
    [ ! -L "$profile" ] || return 1
    if [ -e "$profile" ]; then
        [ -f "$profile" ] && [ -r "$profile" ] && [ -w "$profile" ] || return 1
        if grep -Fqx "$line" "$profile"; then return 0; fi
    fi
    printf '\n# Team Harness\n%s\n' "$line" >>"$profile" || return 1
    printf 'Added th to %s\n' "$profile" >&2
}
setup_path() {
    if [ -n "${CI+x}${GITHUB_ACTIONS+x}" ]; then return 0; fi
    resolved=$(command -v th || :)
    if [ -n "$resolved" ]; then
        if [ ! "$resolved" -ef "$root/bin/th" ]; then
            printf 'Keeping existing command %s. Use %s/bin/th for Team Harness.\n' "$resolved" "$root" >&2
        fi
        return 0
    fi
    bin=$HOME/.local/bin
    case ":${PATH:-}:" in
        *":$bin:"*|*":$bin/:"*)
            [ ! -L "$HOME/.local" ] && [ ! -L "$bin" ] || return 1
            [ ! -e "$bin/th" ] && [ ! -L "$bin/th" ] || return 1
            mkdir -p "$bin" && ln -s "$root/bin/th" "$bin/th" || return 1
            printf 'Linked %s/th to %s/bin/th\n' "$bin" "$root" >&2
            return 0 ;;
    esac
    # Bash uses separate startup files for interactive and login shells.
    case "${SHELL:-}" in
        */zsh|zsh)
            [ "${ZDOTDIR-$HOME}" = "$HOME" ] || return 1
            add_to_profile .zshrc || return 1 ;;
        */bash|bash)
            add_to_profile .bashrc || return 1
            for login in .bash_profile .bash_login .profile; do
                if [ -e "$HOME/$login" ] || [ -L "$HOME/$login" ]; then break; fi
            done
            add_to_profile "$login" || return 1 ;;
        */sh|sh|*/dash|dash|'') add_to_profile .profile || return 1 ;;
        *) return 1 ;;
    esac
    # shellcheck disable=SC2016
    printf 'Open a new terminal or run export PATH="$HOME/.th/bin:$PATH"\n' >&2
}
for d in "$root" "$root/bin" "$root/releases"; do
    [ ! -L "$d" ] || fail "Unexpected link at $d"
    mkdir -p "$d"
done
lock_install() {
    tries=0
    until mkdir "$root/.install-lock" 2>/dev/null; do
        [ "$mode" = bootstrap ] && [ "$tries" -lt 60 ] || fail 'Install busy. Check for a running installer before removing a stale .install-lock.'
        sleep 1
        tries=$((tries + 1))
    done
    locked=yes
    if [ -L "$root/pending" ]; then
        pending=$(readlink "$root/pending")
        check_version "${pending#releases/}" && [ "$pending" = "releases/${pending#releases/}" ] || fail 'Unexpected pending target.'
    elif [ -e "$root/pending" ]; then
        fail 'The pending release path is occupied. Preserve it and check the installation.'
    fi
}
tmp='' locked=no
cleanup() {
    if [ -n "$tmp" ]; then rm -rf "$tmp"; fi
    if [ "$locked" = yes ]; then rmdir "$root/.install-lock"; fi
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP
# Concurrent first launches share one download. Automatic checks use their own
# worker lock and acquire the installation lock only to publish a verified pair.
if [ "$mode" != prepare ]; then lock_install; fi
tmp=$(mktemp -d "$root/.stage.XXXXXXXX")
if [ "$mode" = bootstrap ] && [ -x "$root/bin/th" ]; then exit 0; fi
if [ -L "$root/bin/th" ] || [ -e "$root/bin/th" ]; then
    [ "$(readlink "$root/bin/th")" = ../current/th ] || fail 'Existing bin/th is unmanaged.'
fi
current=
if [ -L "$root/current" ] || [ -e "$root/current" ]; then
    target=$(readlink "$root/current") || fail 'Unexpected current directory.'
    current=${target#releases/}
    check_version "$current" && [ "$target" = "releases/$current" ] || fail 'Unexpected current target.'
fi
entry=$HOME/.agents/skills/th
if [ "$agents" = codex ]; then
    if [ -L "$entry" ] || [ -e "$entry" ]; then
        if [ "$(readlink "$entry" || :)" != "$root/current/skills/th" ]; then
            printf 'Keeping independent Skill at %s\n' "$entry" >&2
            agents=none
        fi
    else
        mkdir -p "$HOME/.agents/skills"
    fi
fi
if [ -z "$version" ]; then
    fetch "$source/latest/download/VERSION" "$tmp/latest"
    version=$(cat "$tmp/latest")
fi
check_version "$version" || fail 'Invalid release version.'
if [ "$mode" = prepare ]; then
    [ -n "$current" ] && [ -x "$root/bin/th" ] || fail 'Managed installation required.'
    if ! awk -v new="$version" -v old="$current" 'BEGIN{
        split(new,a,"[.]");split(old,b,"[.]");
        for(i=1;i<=3;i++) if(a[i]+0!=b[i]+0) exit(a[i]+0>b[i]+0?0:1); exit 1
    }'; then printf '%s\n' "$current"; exit 0; fi
fi
archive=th-v$version-$platform.tar.gz
release=$source/download/v$version
fetch "$release/SHA256SUMS" "$tmp/checksums"
fetch "$release/$archive" "$tmp/$archive"
(
    cd "$tmp"
    awk -v a="$archive" '$2==a && length($1)==64 && $1~/^[0-9a-f]+$/ {print $1 "  " a; n++} END{if(n!=1)exit 1}' checksums >selected ||
        fail 'Expected one checksum for the platform archive.'
    verify selected || fail 'Archive checksum mismatch.'
    tar -tzf "$archive" >names
    tar -tvzf "$archive" >types
    [ "$(sort names)" = "$(printf 'VERSION\nskills/th/SKILL.md\nth')" ] || fail 'Unexpected archive members.'
    awk 'substr($0,1,1)!="-"{exit 1} END{if(NR!=3)exit 1}' types || fail 'Invalid file types.'
    mkdir candidate
    tar -xzf "$archive" -C candidate
    cd candidate
    [ "$(cat VERSION)" = "$version" ] || fail 'Mismatched package version.'
    grep -qx 'name: th' skills/th/SKILL.md || fail 'Mismatched Skill.'
    chmod 700 th
    [ "$(TH_AUTO_UPDATE=0 ./th --version)" = "th $version" ] || fail 'Client cannot run or has a different version.'
    if command -v sha256sum >/dev/null 2>&1; then sha256sum th VERSION skills/th/SKILL.md >manifest
    else shasum -a 256 th VERSION skills/th/SKILL.md >manifest; fi
)
if [ "$mode" = prepare ]; then
    lock_install
    [ "$(readlink "$root/current")" = "releases/$current" ] || fail 'Active release changed during download.'
    [ "$(readlink "$root/bin/th")" = ../current/th ] || fail 'CLI ownership changed during download.'
fi
dest=$root/releases/$version
[ ! -L "$dest" ] || fail 'Unsafe release path.'
if [ -e "$dest" ]; then
    [ -x "$dest/th" ] || fail 'Existing client is not executable.'
    for file in th VERSION skills/th/SKILL.md manifest; do
        if [ -L "$dest/$file" ] || ! cmp -s "$dest/$file" "$tmp/candidate/$file"; then
            fail 'Existing release was modified.'
        fi
    done
else
    mv "$tmp/candidate" "$dest"
fi
if [ "$mode" = prepare ]; then
    replace_link "releases/$version" "$root/pending"
    printf '%s\n' "$version"
    exit 0
fi
replace_link "releases/$version" "$root/current"
if [ -L "$root/pending" ]; then unlink "$root/pending"; fi
if [ ! -L "$root/bin/th" ]; then ln -s ../current/th "$root/bin/th"; fi
if [ "$agents" = codex ] && [ ! -L "$entry" ]; then ln -s "$root/current/skills/th" "$entry"; fi
setup_path || printf 'PATH setup skipped. Check your startup files and user bin, or use %s/bin/th.\n' "$root" >&2
printf 'Installed th %s at %s/bin/th\n' "$version" "$root"
