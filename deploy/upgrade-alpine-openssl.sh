#!/bin/sh
set -eu

# CVE-2026-107493 and CVE-2026-124709 are fixed in Alpine's OpenSSL 3.5.9-r2.
# CVE-2026-124747 and CVE-2026-38754 are fixed in busybox 1.37.0-r35 (3.24) / 1.37.0-r24 (3.21-3.23).
# CVE-2026-119373..119586 are fixed in sqlite-libs 3.54.1-r1 (3.24).
# CVE-2026-143941..143948 are fixed in nodejs 24.24.0-r0 (3.24).
minimum_version=3.5.9-r2
backport_tag=@openssl-backport
backport_repository='@openssl-backport https://dl-cdn.alpinelinux.org/alpine/v3.22/main'

install_openssl() {
    tag=$1
    shift
    for package do
        shift
        set -- "$@" "${package}${tag}>=${minimum_version}"
    done
    if [ -n "$tag" ]; then
        apk add --no-cache --repository "$backport_repository" "$@"
    else
        apk add --no-cache "$@"
    fi
}

apk upgrade --no-cache
set -- libcrypto3 libssl3 "$@"
if apk info --installed openssl >/dev/null; then
    set -- "$@" openssl
fi

if ! install_openssl '' "$@"; then
    # Only the named OpenSSL packages can use the tagged repository. Keep the
    # version floor after removing the temporary selection tag from apk world.
    install_openssl "$backport_tag" "$@"
    sed -i 's/@openssl-backport>=/>=/g' /etc/apk/world
fi

# Enforce patched floors for busybox, sqlite-libs, and nodejs when present so
# cached BuildKit layers cannot retain vulnerable revisions.
alpine_branch=""
if [ -r /etc/alpine-release ]; then
    alpine_branch="$(cut -d. -f1-2 /etc/alpine-release)"
fi

enforce_if_installed() {
    pkg=$1
    floor=$2
    if apk info --installed "$pkg" >/dev/null 2>&1; then
        apk add --no-cache "${pkg}>=${floor}"
    fi
}

case "$alpine_branch" in
    3.24)
        enforce_if_installed busybox 1.37.0-r35
        enforce_if_installed busybox-binsh 1.37.0-r35
        enforce_if_installed ssl_client 1.37.0-r35
        enforce_if_installed sqlite-libs 3.54.1-r1
        enforce_if_installed nodejs 24.24.0-r0
        ;;
esac
