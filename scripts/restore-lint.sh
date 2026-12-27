#!/usr/bin/env bash
# scripts/restore-lint.sh — Fail-closed ratchet quality gate for LRGEX Restore.
# Enforces project-specific invariants on every PR and push.
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
MODE="--check"

while [ $# -gt 0 ]; do
  case "$1" in
    --root)
      if [ $# -lt 2 ]; then
        echo "FAIL: --root requires a directory argument"
        exit 2
      fi
      ROOT_DIR="$2"
      shift 2
      ;;
    --check|--baseline)
      MODE="$1"
      shift
      ;;
    *)
      echo "FAIL: unknown argument: $1"
      exit 2
      ;;
  esac
done

BASELINE_FILE="$ROOT_DIR/scripts/restore-lint-baseline.txt"

read_baseline() {
  local key="$1"
  if [ ! -f "$BASELINE_FILE" ]; then
    echo 0
    return
  fi
  local val
  val="$(grep -E "^${key}=[0-9]+$" "$BASELINE_FILE" | head -n 1 | cut -d= -f2)"
  if [ -z "$val" ]; then
    echo 0
  else
    echo "$val"
  fi
}

# 1. Banned taskkill /IM in source or scripts (kills both GUI and running scheduled sync)
count_taskkill_im() {
  local hits=0
  local out n
  if [ -d "$ROOT_DIR/src" ]; then
    out="$(grep -rnEi 'taskkill[^[:cntrl:]]*/im([[:space:]]|"|$)' "$ROOT_DIR/src" --include='*.rs' || true)"
    if [ -n "$out" ]; then
      n="$(printf '%s\n' "$out" | { grep -vE '^[^:]+:[0-9]+:[[:space:]]*//' || true; } | wc -l | tr -d ' ')"
      hits=$((hits + n))
    fi
  fi
  if [ -d "$ROOT_DIR/scripts" ]; then
    out="$(grep -rnEi 'taskkill[^[:cntrl:]]*/im([[:space:]]|"|$)' "$ROOT_DIR/scripts" \
      --exclude='restore-lint.sh' --exclude='lint-selftest.sh' || true)"
    if [ -n "$out" ]; then
      n="$(printf '%s\n' "$out" | wc -l | tr -d ' ')"
      hits=$((hits + n))
    fi
  fi
  echo "$hits"
}

# 2. Every GitHub Action in .github/workflows must be pinned to a full 40-char commit SHA
count_unpinned_action() {
  if [ ! -d "$ROOT_DIR/.github/workflows" ]; then
    echo 0
    return
  fi
  local hits=0
  local matches line ref
  matches="$(grep -rnE '^[[:space:]]*(-[[:space:]]*)?uses:[[:space:]]*' "$ROOT_DIR/.github/workflows" --include='*.yml' --include='*.yaml' || true)"
  if [ -z "$matches" ]; then
    echo 0
    return
  fi
  while IFS= read -r line; do
    ref="$(printf '%s' "$line" | cut -d: -f3- | sed -E 's/^[[:space:]]*-?[[:space:]]*uses:[[:space:]]*//; s/[[:space:]]*#.*$//; s/["'\'']//g' | tr -d '\r')"
    [ -z "$ref" ] && continue
    case "$ref" in
      ./*) continue ;;
    esac
    if ! printf '%s' "$ref" | grep -qE '@[0-9a-f]{40}$'; then
      hits=$((hits + 1))
    fi
  done <<< "$matches"
  echo "$hits"
}

# 3. No silent test skips via #[ignore] in src/
count_raw_ignore() {
  if [ ! -d "$ROOT_DIR/src" ]; then
    echo 0
    return
  fi
  local out
  out="$(grep -rnE '^[[:space:]]*#\[ignore([[:space:]]|\(|\]|$)' "$ROOT_DIR/src" --include='*.rs' || true)"
  if [ -z "$out" ]; then
    echo 0
  else
    printf '%s\n' "$out" | wc -l | tr -d ' '
  fi
}

# 4. Private/local scripts and secret artifacts must NEVER be tracked in git
count_private_tracked() {
  if ! git -C "$ROOT_DIR" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    echo "FAIL: $ROOT_DIR is not a git work tree" >&2
    return 1
  fi
  local tracked
  if ! tracked="$(git -C "$ROOT_DIR" ls-files)"; then
    echo "FAIL: git ls-files failed" >&2
    return 1
  fi
  local n=0
  local f
  while IFS= read -r f; do
    [ -z "$f" ] && continue
    if printf '%s\n' "$f" | grep -qE '(^|/)(deploy\.(bat|ps1)|winget-choco\.(bat|ps1)|AGENTS?\.md|FRESH-AGENT-HANDOFF\.md|latest\.json|signing\.key|\.pat)$|\.nupkg$'; then
      n=$((n + 1))
    fi
  done <<< "$tracked"
  echo "$n"
}

# 5. The workflow that builds, tests and runs the robot test must never get a secret.
#    The word itself is forbidden, so there is no way to write it that this misses
count_ci_secret() {
  local file="$ROOT_DIR/.github/workflows/ci.yml"
  [ -f "$file" ] || { echo 0; return; }
  grep -ciw 'secrets' "$file" || true
}

# 6. Retired wording ("Before restore", "From before this Windows", "kept entries")
#    must not appear in customer-visible strings in src/ (comments and tests allowed).
count_old_words() {
  local py=""
  local cand
  for cand in python3 python; do
    if command -v "$cand" >/dev/null 2>&1 && "$cand" -c "import sys; raise SystemExit(0 if sys.version_info >= (3, 8) else 1)" >/dev/null 2>&1; then
      py="$cand"
      break
    fi
  done
  if [ -z "$py" ]; then
    echo "FAIL: Python 3.8+ not found for old_words check" >&2
    return 1
  fi
  local script_path="$SCRIPT_DIR/pr-locks.py"
  local root_path="$ROOT_DIR"
  if command -v cygpath >/dev/null 2>&1; then
    script_path="$(cygpath -w "$script_path")"
    root_path="$(cygpath -w "$root_path")"
  fi
  "$py" "$script_path" --check-old-words "$root_path"
}

c_taskkill="$(count_taskkill_im)"
c_unpinned="$(count_unpinned_action)"
c_ignore="$(count_raw_ignore)"
c_secret="$(count_ci_secret)"
if ! c_private="$(count_private_tracked)"; then
  echo "FAIL: private_tracked check crashed (fail closed)"
  exit 1
fi
if ! c_old_words="$(count_old_words)"; then
  echo "FAIL: old_words check crashed (fail closed)"
  exit 1
fi

if [ "$MODE" = "--baseline" ]; then
  cat > "$BASELINE_FILE" <<EOF
taskkill_im=$c_taskkill
unpinned_action=$c_unpinned
raw_ignore=$c_ignore
private_tracked=$c_private
ci_secret=$c_secret
old_words=$c_old_words
EOF
  echo "Baseline updated: taskkill_im=$c_taskkill unpinned_action=$c_unpinned raw_ignore=$c_ignore private_tracked=$c_private ci_secret=$c_secret old_words=$c_old_words"
  exit 0
fi

FAILED=0

check_metric() {
  local name="$1"
  local current="$2"
  local msg="$3"
  local base
  base="$(read_baseline "$name")"
  if ! [[ "$current" =~ ^[0-9]+$ ]]; then
    echo "FAIL [$name]: the check itself crashed (fail closed)"
    FAILED=1
    return
  fi
  if [ "$current" -gt "$base" ]; then
    echo "FAIL [$name]: $current violations (baseline: $base) — $msg"
    FAILED=1
  else
    echo "PASS [$name]: $current/$base"
  fi
}

check_metric "taskkill_im" "$c_taskkill" "do not use taskkill /IM (kills running backups)"
check_metric "unpinned_action" "$c_unpinned" "pin every GitHub Action uses: to a 40-char commit SHA"
check_metric "raw_ignore" "$c_ignore" "do not silently skip tests with #[ignore]"
check_metric "private_tracked" "$c_private" "private scripts, keys, or .nupkg must not be tracked in git"
check_metric "ci_secret" "$c_secret" "ci.yml runs the robot test and must not use any secret"
check_metric "old_words" "$c_old_words" "do not use retired wording ('Before restore', 'From before this Windows', 'kept entries') in customer-visible src/ strings"

if [ "$FAILED" -ne 0 ]; then
  exit 1
fi
echo "ALL LINT CHECKS PASSED"
