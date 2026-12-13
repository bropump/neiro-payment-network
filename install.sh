#!/bin/sh
# NPN Kora beta for interactive Docker hosts. https://neiropay.com/#docker
# Parse the complete function before starting. Never use pipe input for prompts.
install_npn_kora() (
    set -eu
    umask 077
    if ! [ -t 1 ] || ! ( : </dev/tty ) 2>/dev/null; then
        echo 'NPN needs an interactive terminal. For a VPS, connect with ssh -t and run the command there.' >&2
        exit 1
    fi
    stage=$(mktemp -d /tmp/npn-install.XXXXXXXX)
    trap 'rm -rf "$stage"' EXIT
    trap 'exit 1' INT TERM HUP
    cat > "$stage/launcher" <<'NPN_LAUNCHER'
#!/bin/sh
# NPN Kora Docker launcher. No sudo, shell profile changes or wallet imports.
set -eu
umask 077
unset CDPATH ENV BASH_ENV
PATH=/usr/bin:/bin:/usr/sbin:/sbin:/usr/local/bin:/opt/homebrew/bin:/Applications/Docker.app/Contents/Resources/bin:"$HOME/.docker/bin"
export PATH
fail() { printf '%s\n' "$*" >&2; exit 1; }
[ -t 0 ] && [ -t 1 ] || fail 'Open Terminal or connect to your server with ssh -t and run the command there.'
case "$(uname -s)" in Darwin) mac=yes ;; Linux) mac=no ;; *) fail 'Use macOS Terminal, Linux, or a WSL terminal on Windows.' ;; esac
command -v docker >/dev/null || fail 'Install Docker with Buildx first. See https://docs.docker.com/get-started/get-docker/ then run this command again.'
base="$HOME/.npn-kora"
shortcut="$HOME/npn-kora"
[ ! -L "$base" ] && [ ! -L "$shortcut" ] || fail 'The NPN install path is a symbolic link. Choose a trusted home directory.'
if [ -e "$shortcut" ]; then
    [ -f "$shortcut" ] && grep -qxF '# NPN Kora Docker launcher. No sudo, shell profile changes or wallet imports.' "$shortcut" ||
        fail 'You already have an unrelated ~/npn-kora. Move it before installing.'
fi
mkdir -p "$base"
tmp=$(mktemp -d "$base/.install.XXXXXXXX") || fail 'Cannot create an installation directory in your home folder.'
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' INT TERM HUP

# Never send a package or a wallet to a remote Docker host. Pin the socket
# between launches so changing the default engine cannot change wallets.
client() { env -i HOME="$HOME" PATH="$PATH" docker "$@"; }
endpoint() { client context inspect --format '{{.Endpoints.docker.Host}}' "$1" 2>/dev/null; }
probe() {
    case "$1" in unix:///*) ;; *) return 1 ;; esac
    client --host "$1" info --format '{{.OSType}}/{{.Architecture}}' 2>/dev/null
}
context=
if [ -f "$base/docker-host" ]; then
    socket=$(cat "$base/docker-host")
elif [ -n "${DOCKER_CONTEXT:-}" ]; then
    socket=$(endpoint "$DOCKER_CONTEXT") || fail 'Unknown Docker context. Check docker context ls.'
elif [ -n "${DOCKER_HOST:-}" ]; then
    socket=$DOCKER_HOST
else
    context=$(client context show) || fail 'Cannot read your local Docker context.'
    socket=$(endpoint "$context") || fail 'Cannot read your Docker connection. Check docker context ls.'
fi
case "$socket" in unix:///*) ;; *) fail 'Use a local Docker engine. For a VPS, SSH into the server and run this command there.' ;; esac
platform=$(probe "$socket") || platform=
if [ -z "$platform" ] && [ "$mac" = yes ] && [ "${context:-}" = default ]; then
    # Ask before using an alternative engine. Do not change global Docker settings.
    set -f
    for candidate in $(client context ls --format '{{.Name}}'); do
        case "$candidate" in desktop-linux|colima|colima-*) ;; *) continue ;; esac
        alternate=$(endpoint "$candidate") || continue
        found=$(probe "$alternate") || continue
        printf 'Docker is running in %s. Use it for your NPN wallet and settings? [y/N] ' "$candidate"
        read -r answer || exit 1
        case "$answer" in y|Y|yes|YES) socket=$alternate; platform=$found; break ;; esac
    done
    set +f
fi
if [ -z "$platform" ]; then
    if [ "$mac" = yes ]; then fail "Start Docker Desktop or Colima for $socket, then retry. Your wallet stays on its original engine."; fi
    fail "Cannot access Docker at $socket. Check docker info on this host. On Windows enable WSL integration in Docker Desktop."
fi
case "$platform" in
    linux/arm64|linux/aarch64) arch=arm64 ;;
    linux/amd64|linux/x86_64) arch=amd64 ;;
    *) fail "Unsupported Docker platform $platform. Use Linux containers on ARM64 or AMD64." ;;
esac
unset DOCKER_CONTEXT
export DOCKER_HOST="$socket"
# The package checks Buildx with its isolated plugin directory. Homebrew
# can provide the binary even when a fresh Docker profile has no plugin link.
if command -v unzip >/dev/null; then unpack=unzip
elif command -v python3 >/dev/null; then unpack=python3
else fail 'Install unzip on this machine and retry.'; fi

# Release records are data, never sourced or evaluated. Keep this format stable.
# npn-docker arm64 0.10.4 252f99fe9058484c23b50b0be0beb10827928e36f37360faceb2cc60f8c2d725
# npn-docker amd64 0.10.4 101709aa2b63647c04115287c97a4b8e482257a1c8d59758ac1522951a3776d1
release() {
    awk -v arch="$arch" '$1=="#" && $2=="npn-docker" && $3==arch {
        if (NF!=5 || $4 !~ /^[0-9]+\.[0-9]+\.[0-9]+$/ || length($4)>24 ||
            $5 !~ /^[a-f0-9]+$/ || length($5)!=64) exit 1
        print $4, $5
        count++
    } END { if (count!=1) exit 1 }' "$1"
}
newer() {
    awk -v a="$1" -v b="$2" 'BEGIN {
        split(a,x,"[.]"); split(b,y,"[.]")
        for(i=1;i<=3;i++) if (x[i]+0!=y[i]+0) exit !(x[i]+0>y[i]+0)
        exit 1
    }'
}
verify() {
    if command -v sha256sum >/dev/null; then hash=$(sha256sum < "$1") || return 1
    elif command -v shasum >/dev/null; then hash=$(shasum -a 256 < "$1") || return 1
    else fail 'Install sha256sum or shasum first.'; fi
    [ "${hash%% *}" = "$2" ]
}
fetch() {
    version=${1% *}
    digest=${1#* }
    file="NPN-Kora-Docker-$version-linux-$arch.zip"
    archive="$base/$file"
    if [ -f "$archive" ] && [ ! -L "$archive" ] && cp "$archive" "$tmp/release.zip" && verify "$tmp/release.zip" "$digest"; then
        return 0
    fi
    printf 'Downloading NPN Kora %s for %s…\n' "$version" "$arch"
    curl -qfsS --connect-timeout 12 --max-time 240 --retry 2 -o "$tmp/release.zip" "https://neiropay.com/downloads/$file" || return 1
    verify "$tmp/release.zip" "$digest" || { echo 'Package checksum failed.' >&2; return 1; }
    cp "$tmp/release.zip" "$tmp/cache" && mv -f "$tmp/cache" "$archive"
}
record="$base/release-$arch"
bundled=$(release "$0") || fail 'Invalid installer metadata.'
current=$bundled
if [ -f "$record" ]; then
    current=$(release "$record") || fail 'Cannot verify the installed version. Check the local release record.'
fi
choice=$current
running=$(client --host "$socket" ps -q --filter 'name=^/npn-operator$') || fail 'Cannot check for an active NPN session.'
if [ -z "$running" ]; then
    newest=$bundled
    # The first install already has the pins. Subsequent launches check once.
    if [ -f "$record" ]; then
        if curl -qfsS --connect-timeout 3 --max-time 6 --max-filesize 65536 -o "$tmp/check" \
            https://raw.githubusercontent.com/bropump/neiro-payment-network/main/install.sh &&
            remote=$(release "$tmp/check"); then
            if newer "${remote% *}" "${newest% *}"; then newest=$remote; fi
        else
            echo 'Update check unavailable. Using the last verified package.' >&2
        fi
    fi
    if newer "${newest% *}" "${current% *}"; then choice=$newest; fi
fi
if ! fetch "$choice"; then
    [ "$choice" != "$current" ] || fail 'Could not verify the package. Check your connection and try again.'
    echo 'Update unavailable. Reopening the previous verified version.' >&2
    choice=$current
    fetch "$choice" || fail 'Could not verify the previous package.'
fi
if [ "$unpack" = unzip ]; then
    unset UNZIP UNZIPOPT
    unzip -q "$tmp/release.zip" -d "$tmp"
else
    python3 -I -m zipfile -e "$tmp/release.zip" "$tmp"
fi
start="$tmp/${file%.zip}/Start.command"
[ -f "$start" ] || fail 'The launcher is missing. Check the release.'
printf '# npn-docker %s %s\n' "$arch" "$choice" > "$tmp/verified"
mv -f "$tmp/verified" "$record"
if [ ! -f "$base/docker-host" ]; then
    printf '%s\n' "$socket" > "$tmp/docker-host"
    mv "$tmp/docker-host" "$base/docker-host"
fi
if ! cmp -s "$0" "$shortcut"; then
    cp "$0" "$tmp/npn-kora"
    chmod 700 "$tmp/npn-kora"
    mv -f "$tmp/npn-kora" "$shortcut"
fi
printf 'Verified NPN Kora %s beta. Next time, run ~/npn-kora\n' "$version"
sh "$start"
NPN_LAUNCHER
    /bin/sh "$stage/launcher" </dev/tty
)
install_npn_kora
