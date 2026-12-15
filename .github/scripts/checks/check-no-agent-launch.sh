#!/usr/bin/env bash
# SPEC FR-A12: agent CLIs run only on ember-server. No code path in ember-node or ember-client
# starts an agent CLI (Claude Code, Codex, Antigravity, OMP, Gemini, any other ACP agent).
#
# Scans non-comment lines of ember-units/ember-node/src and ember-units/ember-client/src for the
# launch patterns the server uses in ember-units/ember-server/src/agents/:
#   - a spawn or lookup of an agent binary by name: Command::new("codex"), CommandBuilder::new(..),
#     which("claude"), and the like
#   - the agent binary override variables: EMBER_CODEX_BIN, EMBER_CLAUDE_BIN, EMBER_AGY_BIN,
#     EMBER_OMP_BIN, EMBER_GEMINI_BIN, EMBER_NODE_CODEX_BIN
#   - the server's launch types and helpers: spawn_agent, AgentCommand, ClaudeCodeAdapter,
#     CodexAdapter, AntigravityAdapter, AcpAdapter, codex_bin, codex_args
#   - the "exec-server" string literal (the codex subcommand that ran on the node until #1196)
# Names inside JSON test data ("agent": "codex") are not launches and do not match.
#
# Known violations are listed in check-no-agent-launch.allow (one `path<TAB>count<TAB>#issue` per
# line). A file not on the list must have no hit. A listed file must have exactly its count:
# fewer hits fail too, so the list only shrinks (lower the count or delete the line).
#
# `--self-test` runs the check on a planted tree that must fail and a clean tree that must pass.
# `CHECK_ROOT` overrides the repository root (the self-test uses it).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ "${1:-}" = "--self-test" ]; then
  repo="$(cd "$here/../../.." && pwd)"
  mkdir -p "$repo/.scratch"
  tmp="$(mktemp -d "$repo/.scratch/selftest-a12.XXXXXX")"
  trap '[ -n "${tmp:-}" ] && [ -d "$tmp" ] && rm -rf "$tmp"' EXIT
  mkdir -p "$tmp/ok/ember-units/ember-node/src" "$tmp/ok/ember-units/ember-client/src" \
           "$tmp/bad/ember-units/ember-node/src" "$tmp/bad/ember-units/ember-client/src"
  for t in ok bad; do
    : > "$tmp/$t/allow"
    # A comment and JSON data naming an agent are not launches.
    cat > "$tmp/$t/ember-units/ember-client/src/lib.rs" <<'RS'
// Command::new("codex") is only mentioned in a comment.
fn data() -> &'static str { r#"{"agent":"codex"}"# }
RS
    echo 'fn main() { let _ = std::process::Command::new("git"); }' > "$tmp/$t/ember-units/ember-node/src/lib.rs"
  done
  echo 'fn main() { let _ = std::process::Command::new("claude").spawn(); }' > "$tmp/bad/ember-units/ember-node/src/agent.rs"
  echo 'fn f() { let _ = tokio::process::Command::new("codex"); }' > "$tmp/bad/ember-units/ember-client/src/agent.rs"
  CHECK_ROOT="$tmp/ok" ALLOW="$tmp/ok/allow" bash "${BASH_SOURCE[0]}" >/dev/null \
    || { echo "self-test FAILED: the clean tree was rejected" >&2; exit 1; }
  if CHECK_ROOT="$tmp/bad" ALLOW="$tmp/bad/allow" bash "${BASH_SOURCE[0]}" >/dev/null 2>&1; then
    echo "self-test FAILED: the planted agent launch was not detected" >&2
    exit 1
  fi
  echo "self-test OK: clean tree passes, planted agent launch fails"
  exit 0
fi

root="${CHECK_ROOT:-$(cd "$here/../../.." && pwd)}"
allow="${ALLOW:-$here/check-no-agent-launch.allow}"
cd "$root"

agents='claude|claude-code|codex|gemini|agy|antigravity|omp|opencode|goose|qwen|cursor-agent'
re="(Command::new|CommandBuilder::new|which|which::which|find_in_path)\\(\\s*\"(${agents})[^\"]*\""
re="$re|EMBER_[A-Z_]*(CLAUDE|CODEX|GEMINI|AGY|ANTIGRAVITY|OMP)[A-Z_]*_BIN"
re="$re|\\b(spawn_agent|AgentCommand|ClaudeCodeAdapter|CodexAdapter|AntigravityAdapter|AcpAdapter|codex_bin|codex_args)\\b"
re="$re|\"exec-server\""

dirs=()
for d in ember-units/ember-node/src ember-units/ember-client/src; do
  [ -d "$d" ] && dirs+=("$d")
done
if [ "${#dirs[@]}" -eq 0 ]; then
  echo "no ember-node or ember-client sources on this ref; skipping"
  exit 0
fi

# path<TAB>count of hits on non-comment lines.
counts="$(
  find "${dirs[@]}" -type f -name '*.rs' -print0 \
  | xargs -0 grep -nE "$re" /dev/null 2>/dev/null \
  | grep -vE '^[^:]+:[0-9]+:[[:space:]]*//' \
  | cut -d: -f1 | sort | uniq -c | awk '{print $2 "\t" $1}' || true
)"

fail=0
while IFS=$'\t' read -r path n; do
  [ -z "$path" ] && continue
  allowed="$(awk -F'\t' -v p="$path" '$1 == p {print $2}' "$allow" 2>/dev/null || true)"
  if [ -z "$allowed" ]; then
    echo "FR-A12 violation: $path launches or names an agent CLI ($n hit(s)); agent CLIs run on ember-server only:" >&2
    grep -nE "$re" "$path" | grep -vE '^[0-9]+:[[:space:]]*//' >&2 || true
    fail=1
  elif [ "$n" -gt "$allowed" ]; then
    echo "FR-A12 violation: $path has $n hit(s), the allow-list permits $allowed" >&2
    fail=1
  elif [ "$n" -lt "$allowed" ]; then
    echo "FR-A12: $path has $n hit(s), the allow-list says $allowed; lower the count in $(basename "$allow")" >&2
    fail=1
  fi
done <<< "$counts"

# A listed file with no hit left must leave the list.
if [ -f "$allow" ]; then
  while IFS=$'\t' read -r path n issue; do
    case "$path" in ''|'#'*) continue ;; esac
    if ! printf '%s\n' "$counts" | awk -F'\t' -v p="$path" '$1 == p {f=1} END {exit !f}'; then
      echo "FR-A12: $path is on the allow-list but has no hit; delete its line from $(basename "$allow")" >&2
      fail=1
    fi
  done < "$allow"
fi

[ "$fail" -eq 0 ] || exit 1
echo "no-agent-launch OK: no agent CLI launch in ember-node or ember-client beyond the allow-list (FR-A12)"
