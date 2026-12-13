#!/bin/sh
# Answer the model catalog handshake and two pages, with the default on the second.
set -eu
[ "$1" = "app-server" ]
IFS= read -r request
case "$request" in *'"method":"initialize"'*) ;; *) exit 1 ;; esac
printf '%s\n' '{"id":0,"result":{"userAgent":"fake"}}'
IFS= read -r request
case "$request" in *'"method":"initialized"'*) ;; *) exit 1 ;; esac
IFS= read -r request
case "$request" in *'"method":"model/list"'*'"cursor":null'*) ;; *) exit 1 ;; esac
printf '%s\n' '{"id":1,"result":{"data":[{"model":"first"},{"model":"hidden","hidden":true}],"nextCursor":"page-2"}}'
IFS= read -r request
case "$request" in *'"method":"model/list"'*'"cursor":"page-2"'*) ;; *) exit 1 ;; esac
printf '%s\n' '{"id":2,"result":{"data":[{"model":"last"},{"model":"default","isDefault":true}],"nextCursor":null}}'
