#!/usr/bin/env bash
# Parses ci.yml's `suites` dispatch input (#1421). Prints one `<name>=true|false` line per suite,
# in the form GitHub's $GITHUB_OUTPUT expects, so each suite job can gate on its own flag.
# `all` (or an empty value) selects every suite; otherwise the input is a comma list of whole
# suite names. An unknown name exits 1 with an error, so a typo never yields a silent partial run.
set -euo pipefail

SUITES=(test ose windows-preview vscode-extension intellij-plugin previews)

input="${1-all}"
input="$(printf '%s' "$input" | tr -d '[:space:]')"

selected=","
if [[ -z "$input" || "$input" == "all" ]]; then
  for s in "${SUITES[@]}"; do selected+="$s,"; done
else
  IFS=',' read -r -a names <<< "$input"
  for n in "${names[@]}"; do
    [[ -z "$n" ]] && continue
    known=0
    for s in "${SUITES[@]}"; do [[ "$s" == "$n" ]] && known=1; done
    if [[ "$known" -eq 0 ]]; then
      echo "::error::unknown CI suite '$n'; known suites: all, ${SUITES[*]}" >&2
      exit 1
    fi
    selected+="$n,"
  done
  if [[ "$selected" == "," ]]; then
    echo "::error::no CI suite selected in '$1'; known suites: all, ${SUITES[*]}" >&2
    exit 1
  fi
fi

for s in "${SUITES[@]}"; do
  if [[ "$selected" == *",$s,"* ]]; then echo "$s=true"; else echo "$s=false"; fi
done
