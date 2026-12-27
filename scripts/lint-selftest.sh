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
old_words=0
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

# Probe 4b: AGENTS.md tracked in git
S4B="$TMP_DIR/s4b"
make_scratch "$S4B"
echo "# local notes" > "$S4B/AGENTS.md"
git -C "$S4B" add AGENTS.md
expect_fail "probe private_tracked AGENTS.md" "$S4B" "FAIL \[private_tracked\]"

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

# Probe 7: retired customer-visible wording in src/ fails, while comments & #[cfg(test)] pass
S7A="$TMP_DIR/s7_before_restore"
make_scratch "$S7A"
printf 'pub fn msg() -> &'\''static str { "saved in Before restore" }\n' > "$S7A/src/bad.rs"
expect_fail "probe old_words Before restore" "$S7A" "FAIL \[old_words\]"

S7B="$TMP_DIR/s7_from_before_windows"
make_scratch "$S7B"
printf 'pub fn msg() -> &'\''static str { "could not save From before this Windows" }\n' > "$S7B/src/bad.rs"
expect_fail "probe old_words From before this Windows" "$S7B" "FAIL \[old_words\]"

S7C="$TMP_DIR/s7_kept_entries"
make_scratch "$S7C"
printf 'pub fn msg() -> &'\''static str { "cannot delete kept entries" }\n' > "$S7C/src/bad.rs"
expect_fail "probe old_words kept entries" "$S7C" "FAIL \[old_words\]"

S7D="$TMP_DIR/s7_comments_and_tests_allowed"
make_scratch "$S7D"
cat > "$S7D/src/clean.rs" <<'EOF'
// Before restore and From before this Windows and kept entries in comments are fine.
/* Multi-line comment: Before restore / kept entries */
pub fn ok() -> &'static str { "saved in Versions" }

#[cfg(test)]
mod tests {
    #[test]
    fn old_wording_in_test_code_is_allowed() {
        let _ = "Before restore / From before this Windows / kept entries";
    }
}
EOF
expect_pass "probe old_words comments and tests allowed" "$S7D"

# Control: real repository must pass cleanly
expect_pass "control clean repo" "$REPO_ROOT"

# ── PR description & test locks selftest (scripts/pr-locks.py) ──────────────
echo "Running pr-locks selftest in scratch tree..."

PR_LOCKS="$REPO_ROOT/scripts/pr-locks.py"
PYTHON=""
for cand in python3 python; do
  if command -v "$cand" >/dev/null 2>&1 && "$cand" -c "import sys; raise SystemExit(0 if sys.version_info >= (3, 8) else 1)" >/dev/null 2>&1; then
    PYTHON="$cand"
    break
  fi
done
if [ -z "$PYTHON" ]; then
  echo "  [FAIL] Python 3.8+ not found for pr-locks selftest"
  FAILED=$((FAILED + 1))
else
  to_native() {
    if command -v cygpath >/dev/null 2>&1; then
      cygpath -w "$1"
    else
      printf '%s' "$1"
    fi
  }

  PR_LOCKS_NATIVE="$(to_native "$PR_LOCKS")"

  make_pr_repo() {
    local dir="$1"
    mkdir -p "$dir/src" "$dir/tests/robot/pictures"
    git -C "$dir" init -q
    git -C "$dir" config core.autocrlf false
    git -C "$dir" config user.email "selftest@lrgex.local"
    git -C "$dir" config user.name "selftest"
    cat > "$dir/Cargo.toml" <<'EOF'
[package]
name = "demo"
version = "1.0.0"
EOF
    cat > "$dir/src/lib.rs" <<'EOF'
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_add_basic() {
        assert_eq!(add(1, 2), 3);
    }

    #[test]
    fn test_add_zero() {
        assert_eq!(add(5, 0), 5);
    }
}
EOF
    cat > "$dir/tests/integration.rs" <<'EOF'
#[test]
fn test_integration_smoke() {
    assert_eq!(2 + 2, 4);
}
EOF
    cat > "$dir/tests/robot/robot-test.ps1" <<'EOF'
Test 'Opens the window' {
    Write-Host "ok"
}
EOF
    printf 'PNGDATA' > "$dir/tests/robot/pictures/main.png"
    git -C "$dir" add .
    git -C "$dir" commit -q -m "base"
    git -C "$dir" branch -M dev
    git -C "$dir" checkout -q -b feature
  }

  expect_pr_fail() {
    local name="$1"
    local dir="$2"
    local body_file="$3"
    local expected="$4"
    local author="${5:-contributor}"
    "$PYTHON" "$PR_LOCKS_NATIVE" \
      --repo-root "$(to_native "$dir")" \
      --base dev \
      --head HEAD \
      --pr-body-file "$(to_native "$body_file")" \
      --pr-author "$author" > "$OUT" 2>&1
    local rc=$?
    if [ "$rc" -ne 0 ] && grep -qE "$expected" "$OUT"; then
      echo "  [OK] $name — pr-locks FAILED as expected ($expected)"
      PASS=$((PASS + 1))
    else
      echo "  [FAIL] $name — expected failure matching '$expected' (exit=$rc)"
      cat "$OUT"
      FAILED=$((FAILED + 1))
    fi
  }

  expect_pr_pass() {
    local name="$1"
    local dir="$2"
    local body_file="$3"
    local author="${4:-contributor}"
    "$PYTHON" "$PR_LOCKS_NATIVE" \
      --repo-root "$(to_native "$dir")" \
      --base dev \
      --head HEAD \
      --pr-body-file "$(to_native "$body_file")" \
      --pr-author "$author" > "$OUT" 2>&1
    local rc=$?
    if [ "$rc" -eq 0 ]; then
      echo "  [OK] $name — pr-locks passed"
      PASS=$((PASS + 1))
    else
      echo "  [FAIL] $name — expected PASS (exit=$rc)"
      cat "$OUT"
      FAILED=$((FAILED + 1))
    fi
  }

  GOOD_BODY="$TMP_DIR/body_good.md"
  cat > "$GOOD_BODY" <<'EOF'
## Before
Old behavior.

## After
New behavior.
EOF

  # Lock 1a: removed Rust test -> RED
  P1="$TMP_DIR/p_removed"
  make_pr_repo "$P1"
  cat > "$P1/src/lib.rs" <<'EOF'
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_add_basic() {
        assert_eq!(add(1, 2), 3);
    }
}
EOF
  git -C "$P1" commit -q -am "remove test"
  expect_pr_fail "lock1 removed rust test" "$P1" "$GOOD_BODY" "FAIL \[lock1_removed_test\].*test_add_zero"

  # Lock 1b: removed Rust test explained in PR description -> GREEN
  BODY_REM_OK="$TMP_DIR/body_rem_ok.md"
  cat > "$BODY_REM_OK" <<'EOF'
## Before
Old behavior.

## After
New behavior.

Removed test: test_add_zero - covered by test_add_basic
EOF
  expect_pr_pass "lock1 removed rust test with reason" "$P1" "$BODY_REM_OK"

  # Lock 1c: comment-only Removed test in template does NOT count -> RED
  BODY_REM_COMMENT="$TMP_DIR/body_rem_comment.md"
  cat > "$BODY_REM_COMMENT" <<'EOF'
## Before
Old behavior.

## After
New behavior.

<!-- Removed test: test_add_zero - comment in template must not count -->
EOF
  expect_pr_fail "lock1 comment-only removed test ignored" "$P1" "$BODY_REM_COMMENT" "FAIL \[lock1_removed_test\].*test_add_zero"

  # Lock 1d: renamed Rust test counts as removed -> RED
  P2="$TMP_DIR/p_renamed"
  make_pr_repo "$P2"
  sed 's/fn test_add_zero/fn test_add_nothing/' "$P2/src/lib.rs" > "$P2/src/lib.rs.tmp"
  mv "$P2/src/lib.rs.tmp" "$P2/src/lib.rs"
  git -C "$P2" commit -q -am "rename test"
  expect_pr_fail "lock1 renamed rust test" "$P2" "$GOOD_BODY" "FAIL \[lock1_removed_test\].*test_add_zero"

  # Lock 1e: removed robot test & picture -> RED, then allowed with reasons -> GREEN
  P3="$TMP_DIR/p_robot_pic"
  make_pr_repo "$P3"
  echo "# empty" > "$P3/tests/robot/robot-test.ps1"
  git -C "$P3" rm -q tests/robot/pictures/main.png
  git -C "$P3" commit -q -am "remove robot test and picture"
  expect_pr_fail "lock1 removed robot test" "$P3" "$GOOD_BODY" "FAIL \[lock1_removed_test\].*Opens the window"
  expect_pr_fail "lock1 removed approved picture" "$P3" "$GOOD_BODY" "FAIL \[lock1_removed_test\].*tests/robot/pictures/main.png"
  BODY_ROBOT_OK="$TMP_DIR/body_robot_ok.md"
  cat > "$BODY_ROBOT_OK" <<'EOF'
## Before
Old UI.

## After
New UI.

Removed test: Opens the window - replaced by new suite
Removed test: tests/robot/pictures/main.png - layout replaced
EOF
  expect_pr_pass "lock1 removed robot test and picture with reasons" "$P3" "$BODY_ROBOT_OK"

  # Lock 3a: src/ change outside test code without test -> RED
  P4="$TMP_DIR/p_src_no_test"
  make_pr_repo "$P4"
  sed 's/a + b/a.saturating_add(b)/' "$P4/src/lib.rs" > "$P4/src/lib.rs.tmp"
  mv "$P4/src/lib.rs.tmp" "$P4/src/lib.rs"
  git -C "$P4" commit -q -am "change src without test"
  expect_pr_fail "lock3 src change without test" "$P4" "$GOOD_BODY" "FAIL \[lock3_app_needs_test\]"

  # Lock 3b: src/ change with No test: <reason> -> GREEN
  BODY_NOTEST_OK="$TMP_DIR/body_notest_ok.md"
  cat > "$BODY_NOTEST_OK" <<'EOF'
## Before
Old behavior.

## After
New behavior.

No test: pure wording adjustment verified manually
EOF
  expect_pr_pass "lock3 src change with No test reason" "$P4" "$BODY_NOTEST_OK"

  # Lock 3c: src/ change with empty No test: reason -> RED
  BODY_NOTEST_EMPTY="$TMP_DIR/body_notest_empty.md"
  cat > "$BODY_NOTEST_EMPTY" <<'EOF'
## Before
Old behavior.

## After
New behavior.

No test:   
EOF
  expect_pr_fail "lock3 empty No test reason" "$P4" "$BODY_NOTEST_EMPTY" "FAIL \[lock3_app_needs_test\]"

  # Lock 3d: comment-only No test in PR template does NOT count -> RED
  BODY_NOTEST_COMMENT="$TMP_DIR/body_notest_comment.md"
  cat > "$BODY_NOTEST_COMMENT" <<'EOF'
## Before
Old behavior.

## After
New behavior.

<!-- If you changed code in src/ without adding or updating a test, add: No test: <reason> -->
EOF
  expect_pr_fail "lock3 comment-only No test ignored" "$P4" "$BODY_NOTEST_COMMENT" "FAIL \[lock3_app_needs_test\]"

  # Lock 3e: src/ change WITH new test -> GREEN
  P5="$TMP_DIR/p_src_with_test"
  make_pr_repo "$P5"
  cat > "$P5/src/lib.rs" <<'EOF'
pub fn add(a: i32, b: i32) -> i32 {
    a.saturating_add(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_add_basic() {
        assert_eq!(add(1, 2), 3);
    }

    #[test]
    fn test_add_zero() {
        assert_eq!(add(5, 0), 5);
    }

    #[test]
    fn test_add_saturating() {
        assert_eq!(add(i32::MAX, 1), i32::MAX);
    }
}
EOF
  git -C "$P5" commit -q -am "change src with new test"
  expect_pr_pass "lock3 src change with new rust test" "$P5" "$GOOD_BODY"

  # Lock 3f: src/ change WITH robot test added -> GREEN
  P6="$TMP_DIR/p_src_with_robot"
  make_pr_repo "$P6"
  sed 's/a + b/a.saturating_add(b)/' "$P6/src/lib.rs" > "$P6/src/lib.rs.tmp"
  mv "$P6/src/lib.rs.tmp" "$P6/src/lib.rs"
  cat >> "$P6/tests/robot/robot-test.ps1" <<'EOF'
Test 'Handles large numbers' {
    Write-Host "ok"
}
EOF
  git -C "$P6" commit -q -am "change src with robot test"
  expect_pr_pass "lock3 src change with robot test" "$P6" "$GOOD_BODY"

  # Lock 3g: test-only edit inside #[cfg(test)] in src/ -> GREEN (not an app change)
  P7="$TMP_DIR/p_test_only"
  make_pr_repo "$P7"
  sed 's/assert_eq!(add(5, 0), 5);/assert_eq!(add(5, 0), 5); assert_eq!(add(0, 5), 5);/' "$P7/src/lib.rs" > "$P7/src/lib.rs.tmp"
  mv "$P7/src/lib.rs.tmp" "$P7/src/lib.rs"
  git -C "$P7" commit -q -am "edit only test code in src"
  expect_pr_pass "lock3 test-only edit in src" "$P7" "$GOOD_BODY"

  # Comment-only Before/After does NOT count -> RED
  BODY_BA_COMMENT="$TMP_DIR/body_ba_comment.md"
  cat > "$BODY_BA_COMMENT" <<'EOF'
<!-- ## Before
Old
## After
New -->
Nothing real here.
EOF
  expect_pr_fail "pr_description comment-only Before/After ignored" "$P7" "$BODY_BA_COMMENT" "FAIL \[pr_description\]"

  # Dependabot PR without Before/After changing Cargo.toml -> GREEN
  P8="$TMP_DIR/p_dependabot"
  make_pr_repo "$P8"
  sed 's/1.0.0/1.0.1/' "$P8/Cargo.toml" > "$P8/Cargo.toml.tmp"
  mv "$P8/Cargo.toml.tmp" "$P8/Cargo.toml"
  git -C "$P8" commit -q -am "bump version"
  BODY_BOT="$TMP_DIR/body_bot.md"
  echo "Bumps crate from 1.0.0 to 1.0.1." > "$BODY_BOT"
  expect_pr_pass "dependabot PR passes without Before/After" "$P8" "$BODY_BOT" "dependabot[bot]"

  # Fail-closed when PR body file cannot be read -> RED
  expect_pr_fail "fail-closed missing PR body file" "$P8" "$TMP_DIR/does_not_exist.md" "FAIL \[fail_closed\]"
fi

echo "=== selftest: $PASS passed, $FAILED failed ==="
[ "$FAILED" -eq 0 ]
