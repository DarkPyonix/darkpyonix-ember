#!/bin/sh
# Answer every model/list request with a nonempty page and a fresh continuation.
set -eu
[ "$1" = "app-server" ]
IFS= read -r request
printf '%s\n' '{"id":0,"result":{"userAgent":"fake"}}'
IFS= read -r request
page=1
while IFS= read -r request; do
    printf '{"id":%s,"result":{"data":[{"model":"model-%s"}],"nextCursor":"page-%s"}}\n' "$page" "$page" "$((page + 1))"
    page=$((page + 1))
done
