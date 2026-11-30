#!/usr/bin/env bash

# The image's health check: asks zainod's admin listener for /livez and
# succeeds only on a 200. Bash's /dev/tcp keeps curl out of the image.

set -euo pipefail

address="${ZAINO_ADMIN__LISTEN_ADDRESS:-127.0.0.1:9137}"
host="${address%:*}"
port="${address##*:}"
# An IPv6 address is bracketed in a socket address, bare in /dev/tcp.
host="${host#[}"
host="${host%]}"

exec 3<>"/dev/tcp/${host}/${port}"
printf 'GET /livez HTTP/1.1\r\nHost: %s\r\nConnection: close\r\n\r\n' "${address}" >&3
read -r status <&3
[[ "${status}" == "HTTP/1.1 200"* ]]
