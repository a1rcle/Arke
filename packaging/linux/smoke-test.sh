#!/bin/sh
# Installs a Linux release's package and tarball on this system, checks that the program starts
# and that each install has what it should, then takes both away again. Run as root in a fresh
# container of each supported distribution (release.yml's linux-smoke job):
#
#   packaging/linux/smoke-test.sh <dist dir> [<version> [x86_64|aarch64]]
#
# An empty or missing version is the one tarball for the architecture in the dist folder. The
# package goes in first, with the system's own tool, so its dependencies bring the libraries the
# tarball needs too. install.sh runs as an unprivileged user when setpriv can switch to one.
set -eu

if [ "$#" -lt 1 ]; then
    echo "usage: $0 <dist dir> [<version> [x86_64|aarch64]]" >&2
    exit 2
fi
dist=$(cd "$1" && pwd)
version=${2:-}
arch=${3:-$(uname -m)}
here=$(cd "$(dirname "$0")" && pwd)
app_id=io.github.koimsurai.Arke
if [ -z "$version" ]; then
    for tarball in "$dist"/arke-*-linux-"$arch".tar.gz; do
        [ -z "$version" ] || {
            echo "smoke-test: more than one tarball for $arch in $dist; name the version" >&2
            exit 2
        }
        version=${tarball##*/arke-}
        version=${version%-linux-"$arch".tar.gz}
    done
fi
name="arke-$version-linux-$arch"
[ -f "$dist/$name.tar.gz" ] || {
    echo "smoke-test: no $name.tar.gz in $dist" >&2
    exit 2
}

step() { printf '\n== %s\n' "$*"; }
fail() {
    echo "smoke-test: $*" >&2
    exit 1
}
# The video host is there, and starts (it says how it's used: 2), or can't for want of GStreamer,
# which the packages only recommend (the loader's 127). Arke runs either way.
check_video_host() {
    [ -x "$1" ] || fail "no $1"
    status=0
    "$@" --no-such-option 2>/dev/null || status=$?
    case "$status" in
        2) echo "$1 starts" ;;
        127) echo "$1 can't start without GStreamer" ;;
        *) fail "$1 ended with $status" ;;
    esac
}
# `arke --version` starts and names this build.
check_version() {
    out=$("$@" --version) || fail "$* --version failed"
    echo "$out"
    case "$out" in
        "arke $version" | "arke $version "*) ;;
        *) fail "$* --version said '$out', not arke $version" ;;
    esac
}

. /etc/os-release
case " ${ID:-} ${ID_LIKE:-} " in
    *" debian "* | *" ubuntu "*) family=deb ;;
    *" arch "*) family=archlinux ;;
    *" suse "* | *" opensuse "*) family=zypper ;;
    *" fedora "* | *" rhel "* | *" centos "*) family=dnf ;;
    *) fail "unknown system ${PRETTY_NAME:-$ID}" ;;
esac
step "${PRETTY_NAME:-$ID}: glibc $(getconf GNU_LIBC_VERSION 2>/dev/null || echo '?'), $family"

step "install the package"
case "$family" in
    deb)
        apt-get update -qq
        DEBIAN_FRONTEND=noninteractive apt-get install -y -qq "$dist/$name.deb"
        marker=deb
        ;;
    dnf)
        dnf -y -q install "$dist/$name.rpm"
        marker=rpm
        ;;
    zypper)
        zypper -n -q --no-gpg-checks install --allow-unsigned-rpm "$dist/$name.rpm"
        marker=rpm
        ;;
    archlinux)
        pacman -Syu --noconfirm --needed >/dev/null
        pacman -U --noconfirm "$dist/$name.pkg.tar.zst"
        marker=archlinux
        ;;
esac
check_version arke
check_video_host /usr/bin/arke-video-host
# Through /usr/sbin where that is a link to /usr/bin (Arch, Fedora).
[ "$(readlink -f "$(command -v arke)")" = "$(readlink -f /usr/bin/arke)" ] ||
    fail "arke is $(command -v arke), not /usr/bin/arke"
[ "$(cat /usr/share/arke/packaged-by)" = "$marker" ] || fail "packaged-by isn't $marker"
for file in "/usr/share/applications/$app_id.desktop" \
    "/usr/share/icons/hicolor/256x256/apps/$app_id.png" \
    "/usr/share/icons/hicolor/scalable/apps/$app_id.svg" \
    "/usr/share/polkit-1/actions/$app_id.policy" \
    "/usr/share/metainfo/$app_id.metainfo.xml"; do
    [ -f "$file" ] || fail "the package has no $file"
done
grep -q '^Exec=arke %U$' "/usr/share/applications/$app_id.desktop" ||
    fail "the package's menu entry doesn't start arke"

step "install the tarball for a user"
# Every desktop has tar and gzip; the smallest container images may not.
if ! command -v tar >/dev/null 2>&1 || ! command -v gzip >/dev/null 2>&1; then
    case "$family" in
        deb) DEBIAN_FRONTEND=noninteractive apt-get install -y -qq tar gzip ;;
        dnf) dnf -y -q install tar gzip ;;
        zypper) zypper -n -q install tar gzip ;;
        archlinux) pacman -S --noconfirm --needed tar gzip ;;
    esac
fi
home=$(mktemp -d)
as_user() { env "$@"; }
if command -v setpriv >/dev/null 2>&1 && [ "$(id -u)" = 0 ]; then
    chown 65534:65534 "$home"
    as_user() { setpriv --reuid=65534 --regid=65534 --clear-groups env "$@"; }
fi
user_env="HOME=$home PATH=/usr/local/bin:/usr/bin:/bin ARKE_BUNDLE_PATH=$dist/$name.tar.gz"
# shellcheck disable=SC2086 # the words of user_env are separate on purpose
as_user $user_env sh "$here/install.sh"
# Again: an update or repair over the copy that is there.
# shellcheck disable=SC2086
as_user $user_env sh "$here/install.sh"
# shellcheck disable=SC2086
check_version as_user $user_env "$home/.local/bin/arke"
[ -x "$home/.local/arke.app/bin/arke" ] || fail "no ~/.local/arke.app/bin/arke"
check_video_host "$home/.local/arke.app/bin/arke-video-host"
[ ! -e "$home/.local/arke.app/share/arke/packaged-by" ] || fail "the tarball says it is a package"
entry="$home/.local/share/applications/$app_id.desktop"
grep -q "^Exec=$home/.local/arke.app/bin/arke %U\$" "$entry" ||
    fail "the menu entry doesn't start ~/.local/arke.app/bin/arke: $(grep '^Exec=' "$entry")"
[ -f "$home/.local/share/icons/hicolor/256x256/apps/$app_id.png" ] || fail "no icon"
# shellcheck disable=SC2086
as_user $user_env sh "$here/install.sh" --uninstall
for gone in "$home/.local/arke.app" "$home/.local/bin/arke" "$entry" \
    "$home/.local/share/icons/hicolor/256x256/apps/$app_id.png"; do
    [ ! -e "$gone" ] || fail "--uninstall left $gone"
done
rm -rf "$home"

step "remove the package"
case "$family" in
    deb) DEBIAN_FRONTEND=noninteractive apt-get remove -y -qq arke ;;
    dnf) dnf -y -q remove arke ;;
    zypper) zypper -n -q remove arke ;;
    archlinux) pacman -R --noconfirm arke ;;
esac
[ ! -e /usr/bin/arke ] || fail "/usr/bin/arke is still there"
[ ! -e /usr/bin/arke-video-host ] || fail "/usr/bin/arke-video-host is still there"
[ ! -e /usr/share/arke/packaged-by ] || fail "/usr/share/arke/packaged-by is still there"
step "passed"
