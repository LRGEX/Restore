#!/usr/bin/env bash
# scripts/lint-selftest.sh — Sealed scratch-tree selftest for scripts/restore-lint.sh.
# Plants one violation per class in a temporary git tree (never modifies the real repo)
# and proves the lint FAILS with the expected diagnostic, then verifies the real tree passes.
set -uo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
LINT="$REPO_ROOT/scripts/restore-lint.sh"
TMP_DIR="$(mktemp -d)"
OUT="$TMP_DIR/out.txt"
PASS=0
FAILED=0

cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

make_scratch() {
  local dir="$1"
  mkdir -p "$dir/src" "$dir/scripts" "$dir/.github/workflows"
  git -C "$dir" init -q
  git -C "$dir" config user.email "selftest@lrgex.local"
  git -C "$dir" config user.name "selftest"
  cat > "$dir/scripts/restore-lint-baseline.txt" <<'EOF'
taskkill_im=0
unpinned_action=0
raw_ignore=0
private_tracked=0
ci_secret=0
EOF
  cat > "$dir/src/clean.rs" <<'EOF'
pub fn ok() -> bool { true }
EOF
  git -C "$dir" add .
  git -C "$dir" commit -q -m "seed"
}

expect_fail() {
  local name="$1"
  local dir="$2"
  local expected="$3"
  bash "$LINT" --root "$dir" --check > "$OUT" 2>&1
  local rc=$?
  if [ "$rc" -ne 0 ] && grep -q "$expected" "$OUT"; then
    echo "  [OK] $name — lint FAILED as expected ($expected)"
    PASS=$((PASS + 1))
  else
    echo "  [FAIL] $name — expected failure containing '$expected' (exit=$rc)"
    cat "$OUT"
    FAILED=$((FAILED + 1))
  fi
}

expect_pass() {
  local name="$1"
  local dir="$2"
  bash "$LINT" --root "$dir" --check > "$OUT" 2>&1
  local rc=$?
  if [ "$rc" -eq 0 ]; then
    echo "  [OK] $name — passed"
    PASS=$((PASS + 1))
  else
    echo "  [FAIL] $name — expected PASS (exit=$rc)"
    cat "$OUT"
    FAILED=$((FAILED + 1))
  fi
}

echo "Running restore-lint selftest in scratch tree..."

# Probe 1: taskkill /IM
S1="$TMP_DIR/s1"
make_scratch "$S1"
# Assemble token from parts so grep over this file never self-matches
TK="task""kill"
printf 'pub fn bad() { let _ = "%s /F /IM LRGEXRestore.exe"; }\n' "$TK" > "$S1/src/bad.rs"
expect_fail "probe taskkill_im" "$S1" "FAIL \[taskkill_im\]"

# Probe 2: unpinned GitHub Action
S2="$TMP_DIR/s2"
make_scratch "$S2"
cat > "$S2/.github/workflows/bad.yml" <<'EOF'
name: Bad
on: push
jobs:
  j:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
EOF
expect_fail "probe unpinned_action" "$S2" "FAIL \[unpinned_action\]"

# Probe 3: raw #[ignore]
S3="$TMP_DIR/s3"
make_scratch "$S3"
IGN="#""[ignore]"
printf '%s\nfn skipped() {}\n' "$IGN" > "$S3/src/bad_test.rs"
expect_fail "probe raw_ignore" "$S3" "FAIL \[raw_ignore\]"

# Probe 4: private script tracked in git
S4="$TMP_DIR/s4"
make_scratch "$S4"
echo "# secret deploy" > "$S4/deploy.ps1"
git -C "$S4" add deploy.ps1
expect_fail "probe private_tracked" "$S4" "FAIL \[private_tracked\]"

# Probe 5: missing baseline fails closed (0)
S5="$TMP_DIR/s5"
make_scratch "$S5"
rm -f "$S5/scripts/restore-lint-baseline.txt"
printf '%s\nfn skipped() {}\n' "$IGN" > "$S5/src/bad_test.rs"
expect_fail "probe missing baseline fails closed" "$S5" "FAIL \[raw_ignore\]"

# Probe 6: a secret in the workflow of the robot test, in each way to write it
N=0
while IFS= read -r line; do
  N=$((N + 1))
  S6="$TMP_DIR/s6_$N"
  make_scratch "$S6"
  printf 'name: CI\n%s\n' "$line" > "$S6/.github/workflows/ci.yml"
  expect_fail "probe ci_secret $N" "$S6" "FAIL \[ci_secret\]"
done <<'EOF'
key: ${{ secrets.SIGNING_KEY }}
key: ${{ secrets['SIGNING_KEY'] }}
all: ${{ toJSON(secrets) }}
secrets: inherit
EOF

# Control: real repository must pass cleanly
expect_pass "control clean repo" "$REPO_ROOT"

echo "=== selftest: $PASS passed, $FAILED failed ==="
[ "$FAILED" -eq 0 ]
