#!/bin/sh
# Installs ds, or updates it to the latest release:
#   curl -fsSL https://raw.githubusercontent.com/vector-mj/ds/main/install.sh | sh
# DS_DIR names another folder than ~/.local/bin.
set -eu

fail() {
    echo "ds: $*" >&2
    exit 1
}

# a function, so that a download cut short runs nothing
main() {
    url=https://github.com/vector-mj/ds/releases/latest/download
    dir=${DS_DIR:-$HOME/.local/bin}

    case $(uname -m) in
        x86_64 | amd64) cpu=x86_64 ;;
        aarch64 | arm64) cpu=aarch64 ;;
        *) fail "there is no program for $(uname -m)" ;;
    esac
    case $(uname -s) in
        Linux) file=ds-$cpu-unknown-linux-musl sums=SHA256SUMS ;;
        # the Mac programs join a release later, each with its own checksum
        Darwin) file=ds-$cpu-apple-darwin; sums=$file.sha256 ;;
        *) fail "on Windows, download it: https://github.com/vector-mj/ds/releases/latest" ;;
    esac

    mkdir -p "$dir" || fail "cannot make $dir"
    # beside the old one, so that the last step replaces it at once, even while it runs
    tmp=$(mktemp -d "$dir/.ds-install.XXXXXX") || fail "cannot write to $dir"
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM

    curl -fsSL "$url/$sums" -o "$tmp/sums" ||
        fail "cannot get $file: no connection, or the latest release does not have it yet"
    want=$(grep " $file\$" "$tmp/sums" | cut -d' ' -f1)
    [ -n "$want" ] || fail "the latest release has no $file"

    if [ -f "$dir/ds" ] && [ "$(sum "$dir/ds")" = "$want" ]; then
        echo "ds is up to date: $dir/ds"
    else
        [ -e "$dir/ds" ] && did=Updated || did=Installed
        echo "Downloading $file"
        curl -fL --progress-bar "$url/$file" -o "$tmp/ds" || fail "the download failed"
        [ "$(sum "$tmp/ds")" = "$want" ] || fail "the download is damaged; nothing was changed"
        chmod 755 "$tmp/ds"
        mv -f "$tmp/ds" "$dir/ds"
        echo "$did $dir/ds"
        [ "$(uname -s)" != Linux ] || extras
    fi

    found=$(command -v ds || true)
    if [ -z "$found" ]; then
        echo "To run it as ds, add this to your shell's startup file (~/.bashrc, ~/.zshrc):"
        echo "  export PATH=\"$dir:\$PATH\""
    elif [ "$found" != "$dir/ds" ]; then
        echo "Note: ds runs $found, which comes first in your PATH."
    fi
}

# What speaking and copying need, by the names and the tool of this distribution.
# It asks first; without a terminal to ask on, it only says what to run.
extras() {
    need=
    command -v arecord > /dev/null || command -v ffmpeg > /dev/null || need="alsa-utils"
    if [ -z "${SSH_CONNECTION:-}" ]; then
        [ -z "${WAYLAND_DISPLAY:-}" ] || command -v wl-copy > /dev/null || need="$need wl-clipboard"
        [ -z "${DISPLAY:-}" ] || command -v xclip > /dev/null || need="$need xclip"
    fi
    need=${need# }
    [ -n "$need" ] || return 0

    name=$(. /etc/os-release 2> /dev/null && echo "${PRETTY_NAME:-}") || name=
    if [ -e /run/ostree-booted ]; then
        get= # its system is read-only
    elif command -v apt-get > /dev/null; then
        get="apt-get install -y"
    elif command -v dnf > /dev/null; then
        get="dnf install -y"
    elif command -v pacman > /dev/null; then
        get="pacman -S --needed --noconfirm"
    elif command -v zypper > /dev/null; then
        get="zypper --non-interactive install"
    elif command -v apk > /dev/null; then
        get="apk add"
    elif command -v xbps-install > /dev/null; then
        get="xbps-install -Sy"
    else
        get=
    fi
    if [ -z "$get" ]; then
        echo "Voice and copying also need, on ${name:-this system}: $need"
        return 0
    fi
    root=
    if [ "$(id -u)" != 0 ]; then
        root="sudo "
        command -v sudo > /dev/null || root="doas "
    fi
    echo "Voice and copying also need, on ${name:-this system}:"
    echo "  $root$get $need"
    # in a subshell: a failed redirection of `:` ends the shell it is in
    if (: < /dev/tty) 2> /dev/null; then
        printf 'Run that now? [y/N] '
        read -r answer < /dev/tty || answer=
        case $answer in
            # split into words on purpose
            y | Y | yes) $root$get $need < /dev/tty || echo "That failed; ds itself is installed." ;;
        esac
    fi
}

sum() {
    if command -v sha256sum > /dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}

main
