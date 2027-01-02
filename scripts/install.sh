#!/bin/sh
# Install or update Agent Herder from a release channel. Linux x86_64 and macOS arm64/Intel.
#
#   curl -fsSL https://github.com/megamen32/agent-herder/releases/latest/download/install.sh | sh
#   install.sh --channel dev     follow main: every build that passed the full CI
#   install.sh --channel stable  follow released versions (the default)
#   install.sh                   update on the channel chosen earlier
#   install.sh --rollback        go back to the version installed before this one
#   install.sh --start-local     install/update and run the local cabinet (foreground)
#   install.sh --autostart       install/update and run it as a user service
#
# --start-local works without any harness; install only the provider CLI or AHAP adapter you use.
# It only writes under AGENT_HERDER_HOME (default ~/.local/share/agent-herder): releases/<version>
# and the links `current` and `previous`. On build-enabled Linux hosts it also synchronizes
# managed build wrappers in the user's bin folders. Optional --start-local uses a separate persistent owner
# directory. It never starts, stops or restarts any existing service.
set -eu
umask 077

fail() { echo "install.sh: $*" >&2; exit 1; }

# Channel -> where its files are. "latest" on GitHub never points to a prerelease.
channel_url() {
    case "$1" in
        stable) echo "$base/latest/download" ;;
        dev) echo "$base/download/dev" ;;
        *) fail "unknown channel '$1': use stable or dev" ;;
    esac
}

# The link is replaced by rename, so `current` always points to a complete version.
point() {
    ln -s "$2" "$home/.$1.$$"
    if [ -n "$mac_target" ]; then
        python3 -c 'import os,sys; os.replace(sys.argv[1],sys.argv[2])' "$home/.$1.$$" "$home/$1"
    else
        mv -T "$home/.$1.$$" "$home/$1"
    fi
}

sync_build_lease() {
    [ "$system" = Linux-x86_64 ] || return 0
    keeper=$home/current/build-keeper/install.sh
    if [ -f "$keeper" ]; then
        if ! bash "$keeper" deploy "$(cat "$home/current/SOURCE_SHA")"; then
            echo "install.sh: warning: build lease was not synchronized" >&2
        fi
    elif [ -f "$HOME/.local/share/agent-herder/build-lease/active/install.sh" ]; then
        bash "$HOME/.local/share/agent-herder/build-lease/active/install.sh" remove ||
            echo "install.sh: warning: build lease wrappers were not removed" >&2
    fi
}

main() {
    base=${AGENT_HERDER_RELEASES_URL:-https://github.com/megamen32/agent-herder/releases}
    home=${AGENT_HERDER_HOME:-$HOME/.local/share/agent-herder}
    system="$(uname -s)-$(uname -m)"
    mac_target=
    case "$system" in
      Darwin-arm64) mac_target=aarch64-apple-darwin ;;
      Darwin-x86_64) mac_target=x86_64-apple-darwin ;;
    esac
    bundle=agent-herder-x86_64-unknown-linux-gnu.tar.gz
    channel=
    rollback=
    start_local=
    autostart=
    while [ $# -gt 0 ]; do
        case "$1" in
            --channel) [ $# -ge 2 ] || fail "--channel needs stable or dev"; channel=$2; shift 2 ;;
            --rollback) rollback=1; shift ;;
            --start-local) start_local=1; shift ;;
            --autostart) autostart=1; shift ;;
            *) fail "unknown option '$1'" ;;
        esac
    done

    if [ -n "$mac_target" ]; then
        command -v python3 >/dev/null || fail "python3 is required for macOS installation"
    fi
    if [ -n "$rollback" ]; then
        [ -z "$start_local" ] || fail "--rollback and --start-local are separate operations"
        [ -L "$home/previous" ] || fail "no previous version to go back to"
        now=$(readlink "$home/current")
        back=$(readlink "$home/previous")
        # A retained symlink is not a retained release. Refuse a cleaned or
        # incomplete previous version before changing either link.
        case "$back" in releases/*) version=${back#releases/} ;; *) fail "invalid previous version; installed version is unchanged" ;; esac
        case "$version" in ''|.*|*[!A-Za-z0-9._+-]*) fail "invalid previous version; installed version is unchanged" ;; esac
        [ -d "$home/$back" ] && [ -f "$home/$back/VERSION" ] &&
            [ "$(cat "$home/$back/VERSION")" = "$version" ] ||
            fail "previous version is missing or incomplete; installed version is unchanged"
        point current "$back"
        point previous "$now"
        sync_build_lease
        echo "Agent Herder: back to ${back#releases/}. Restart herder-http to use it."
        return
    fi

    case "$system" in
      Linux-x86_64|Darwin-arm64|Darwin-x86_64) ;;
      *) fail "ready builds exist for Linux x86_64 and macOS arm64/Intel; build from source: README.md" ;;
    esac
    if [ -z "$channel" ]; then
        channel=stable
        [ ! -f "$home/channel" ] || channel=$(cat "$home/channel")
    fi
    url=$(channel_url "$channel")

    mkdir -p "$home/releases"
    tmp=$(mktemp -d "$home/.download.XXXXXX")
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM
    if [ -n "$mac_target" ]; then
        curl -fsSL --retry 3 -o "$tmp/SOURCE_SHA" "$url/SOURCE_SHA" ||
            fail "cannot download the release source identity; installed version is unchanged"
        source_sha=$(cat "$tmp/SOURCE_SHA")
        case "$source_sha" in ''|*[!0-9a-f]*) fail "bad release source identity" ;; esac
        [ "${#source_sha}" = 40 ] || fail "bad release source identity"
        bundle=agent-herder-$mac_target-$source_sha.tar.gz
    fi
    for file in "$bundle" "$bundle.sha256"; do
        curl -fsSL --retry 3 -o "$tmp/$file" "$url/$file" ||
            fail "cannot download $url/$file; the installed version is unchanged"
    done
    if [ -n "$mac_target" ]; then
        # The checksum must bind this source-qualified archive, not another
        # downloaded file (for example the channel's SOURCE_SHA marker).
        python3 -c '
import os, re, sys
with open(sys.argv[1], "rb") as stream:
    payload = stream.read(513)
parts = payload.split()
sys.exit(0 if len(payload) <= 512 and len(parts) == 2
    and re.fullmatch(rb"[0-9a-f]{64}", parts[0])
    and parts[1] == os.fsencode(sys.argv[2]) else 1)
' "$tmp/$bundle.sha256" "$bundle" || fail "checksum does not name the expected macOS archive; installed version is unchanged"
    fi
    if command -v sha256sum >/dev/null; then
        (cd "$tmp" && sha256sum -c --quiet "$bundle.sha256") || fail "checksum mismatch; the installed version is unchanged"
    else
        (cd "$tmp" && shasum -a 256 -c "$bundle.sha256" >/dev/null) || fail "checksum mismatch; the installed version is unchanged"
    fi
    tar -xzf "$tmp/$bundle" -C "$tmp"
    version=$(cat "$tmp/agent-herder/VERSION")
    case "$version" in ''|.*|*[!A-Za-z0-9._+-]*) fail "bad version '$version' in the bundle" ;; esac

    if [ -n "$mac_target" ]; then
        [ "$(cat "$tmp/agent-herder/SOURCE_SHA")" = "$source_sha" ] &&
            [ "$(cat "$tmp/agent-herder/TARGET")" = "$mac_target" ] ||
            fail "macOS bundle source/target mismatch; installed version is unchanged"
        curl -fsSL --retry 3 -o "$tmp/SOURCE_SHA.after" "$url/SOURCE_SHA" &&
            cmp -s "$tmp/SOURCE_SHA" "$tmp/SOURCE_SHA.after" ||
            fail "release advanced during download; installed version is unchanged"
        if [ -d "$home/releases/$version" ]; then
            [ "$(cat "$home/releases/$version/SOURCE_SHA")" = "$source_sha" ] &&
                [ "$(cat "$home/releases/$version/TARGET")" = "$mac_target" ] ||
                fail "existing version has different source/target; installed version is unchanged"
        fi
    fi
    [ -d "$home/releases/$version" ] || mv "$tmp/agent-herder" "$home/releases/$version"
    echo "$channel" > "$home/channel"
    now=$(readlink "$home/current" 2>/dev/null || true)
    if [ "$now" = "releases/$version" ]; then
        echo "Agent Herder $version ($channel) is already installed."
    else
        [ -z "$now" ] || point previous "$now"
        point current "releases/$version"
        echo "Agent Herder $version ($channel) is in $home/current."
        [ -z "$now" ] || echo "It replaced ${now#releases/}; restart herder-http to use it, or run install.sh --rollback."
    fi
    sync_build_lease
    if [ -n "$autostart" ]; then
        [ -f "$home/current/platform_service.py" ] || fail "this release predates --autostart; install the current release first"
        command -v python3 >/dev/null || fail "python3 is required for --autostart"
        python3 "$home/current/platform_service.py" install "$home"
    fi
    if [ -n "$start_local" ]; then
        [ -f "$home/current/start-local.py" ] || fail "this release predates --start-local; binaries are installed, see README.md"
        command -v python3 >/dev/null || fail "python3 is required for --start-local"
        rm -rf "$tmp"
        trap - EXIT HUP INT TERM
        exec python3 "$home/current/start-local.py" "$home"
    fi
}

main "$@"
