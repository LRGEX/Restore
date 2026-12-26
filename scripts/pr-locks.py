#!/usr/bin/env python3
"""Fail-closed PR description and test locks for LRGEX Restore.

Checks on pull requests (compared against git merge-base of --base and --head):
  1. PR description (Before / After required for non-Dependabot PRs), read live
     from GitHub via `gh api` (never embedded in a shell command) or from
     `--pr-body-file` in selftests.
  2. Lock 1 (removed tests): every #[test] in src/ and tests/, every named test
     in tests/robot/*.ps1, and every approved picture in tests/robot/pictures/
     present on the merge base must still exist on the PR head, unless the PR
     description contains a non-comment line:
         Removed test: <name> - <reason>
  3. Lock 3 (app code without a test): when any file in src/ changes outside of
     #[cfg(test)] test code, at least one test must be new or changed in src/,
     tests/, or tests/robot/, unless the PR description contains a non-comment
     line:
         No test: <reason>
"""

from __future__ import annotations

import argparse
import collections
import difflib
import json
import re
import subprocess
import sys
from pathlib import Path
from typing import Dict, List, Optional, Sequence, Tuple


class CheckError(RuntimeError):
    """Raised when an input, git call, or GitHub API call cannot be read (fail-closed)."""


def run_cmd(cmd: Sequence[str], cwd: Optional[str] = None) -> str:
    try:
        res = subprocess.run(
            list(cmd),
            cwd=cwd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="strict",
            check=False,
        )
    except OSError as exc:
        raise CheckError(f"failed to run {cmd[0]}: {exc}") from exc
    if res.returncode != 0:
        err = res.stderr.strip() or res.stdout.strip() or f"exit {res.returncode}"
        raise CheckError(f"command {' '.join(cmd)} failed: {err}")
    return res.stdout


def git_lines(repo: str, *args: str) -> List[str]:
    out = run_cmd(["git", "-C", repo, *args])
    return [line for line in out.splitlines() if line]


def git_show_text(repo: str, rev: str, rel_path: str) -> str:
    try:
        res = subprocess.run(
            ["git", "-C", repo, "show", f"{rev}:{rel_path}"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
    except OSError as exc:
        raise CheckError(f"failed to run git show {rev}:{rel_path}: {exc}") from exc
    if res.returncode != 0:
        err = res.stderr.decode("utf-8", errors="replace").strip()
        raise CheckError(f"git show {rev}:{rel_path} failed: {err}")
    try:
        return res.stdout.decode("utf-8-sig")
    except UnicodeDecodeError as exc:
        raise CheckError(f"file {rel_path} at {rev} is not valid UTF-8: {exc}") from exc


def git_show_bytes(repo: str, rev: str, rel_path: str) -> bytes:
    try:
        res = subprocess.run(
            ["git", "-C", repo, "show", f"{rev}:{rel_path}"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
    except OSError as exc:
        raise CheckError(f"failed to run git show {rev}:{rel_path}: {exc}") from exc
    if res.returncode != 0:
        err = res.stderr.decode("utf-8", errors="replace").strip()
        raise CheckError(f"git show {rev}:{rel_path} failed: {err}")
    return res.stdout


def read_pr_live(gh_repo: str, pr_number: str) -> Tuple[str, str]:
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", gh_repo):
        raise CheckError(f"invalid --gh-repo value: {gh_repo!r}")
    if not re.fullmatch(r"[0-9]+", pr_number):
        raise CheckError(f"invalid --pr-number value: {pr_number!r}")
    raw = run_cmd(["gh", "api", f"repos/{gh_repo}/pulls/{pr_number}"])
    try:
        data = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise CheckError(f"invalid JSON from GitHub PR API: {exc}") from exc
    if not isinstance(data, dict) or not isinstance(data.get("user"), dict):
        raise CheckError("GitHub PR API response missing expected 'user' object")
    author = data["user"].get("login")
    if not isinstance(author, str) or not author:
        raise CheckError("GitHub PR API response missing 'user.login'")
    body = data.get("body")
    if body is None:
        body = ""
    elif not isinstance(body, str):
        raise CheckError("GitHub PR API response has non-string 'body'")
    return body, author


def read_pr_file(body_file: str, pr_author: str) -> Tuple[str, str]:
    try:
        body = Path(body_file).read_text(encoding="utf-8")
    except OSError as exc:
        raise CheckError(f"cannot read PR description file {body_file!r}: {exc}") from exc
    except UnicodeDecodeError as exc:
        raise CheckError(f"PR description file {body_file!r} is not UTF-8: {exc}") from exc
    return body, pr_author


def strip_html_comments(text: str) -> str:
    return re.sub(r"<!--.*?-->", "", text, flags=re.DOTALL)


def has_meaningful_text(s: str) -> bool:
    return bool(re.search(r"[A-Za-z0-9\u0080-\uffff]", s))


def check_before_after(clean_body: str, pr_author: str) -> List[str]:
    if pr_author == "dependabot[bot]":
        return []
    has_before = bool(
        re.search(r"(?im)^[ \t]*(?:#{1,6}[ \t]*|\*{2})?Before(?:[ \t:*-]|$)", clean_body)
    )
    has_after = bool(
        re.search(r"(?im)^[ \t]*(?:#{1,6}[ \t]*|\*{2})?After(?:[ \t:*-]|$)", clean_body)
    )
    if has_before and has_after:
        return []
    return [
        "FAIL [pr_description]: PR description must include clear 'Before' and 'After' sections in plain words.",
        "  Example:",
        "    ## Before",
        "    What happens right now.",
        "    ## After",
        "    What changes after this PR merges.",
    ]


def parse_removed_test_lines(clean_body: str) -> Dict[str, str]:
    """Return mapping of normalized test name -> reason from `Removed test: <name> - <reason>` lines."""
    explained: Dict[str, str] = {}
    pat = re.compile(r"^[ \t]*(?:[-*][ \t]+)?Removed test:[ \t]*(.+?)[ \t]+-[ \t]+(.+?)[ \t]*$", re.IGNORECASE)
    for line in clean_body.splitlines():
        m = pat.match(line)
        if not m:
            continue
        name = m.group(1).strip().strip("`")
        reason = m.group(2).strip()
        if name and has_meaningful_text(reason):
            explained[name] = reason
    return explained


def parse_no_test_reason(clean_body: str) -> Optional[str]:
    """Return non-empty reason from a `No test: <reason>` line, or None."""
    pat = re.compile(r"^[ \t]*(?:[-*][ \t]+)?No test:[ \t]*(.*)$", re.IGNORECASE)
    for line in clean_body.splitlines():
        m = pat.match(line)
        if not m:
            continue
        reason = m.group(1).strip()
        if has_meaningful_text(reason):
            return reason
    return None


# ── Rust lexer & structural parser ──────────────────────────────────────────

# Token tuple: (kind, text, start_offset, end_offset)
Token = Tuple[str, str, int, int]


def tokenize_rust(src: str) -> List[Token]:
    """Tokenize Rust source into non-comment tokens with byte/char offsets."""
    tokens: List[Token] = []
    n = len(src)
    i = 0
    while i < n:
        ch = src[i]
        # Whitespace
        if ch.isspace():
            i += 1
            continue
        # Line comment
        if ch == "/" and i + 1 < n and src[i + 1] == "/":
            nl = src.find("\n", i + 2)
            i = n if nl == -1 else nl + 1
            continue
        # Nested block comment
        if ch == "/" and i + 1 < n and src[i + 1] == "*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if src[i] == "/" and i + 1 < n and src[i + 1] == "*":
                    depth += 1
                    i += 2
                elif src[i] == "*" and i + 1 < n and src[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            continue
        # Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
        raw_start = None
        if ch == "r" and i + 1 < n and src[i + 1] in ('"', "#"):
            raw_start = i
            j = i + 1
        elif ch in ("b", "c") and i + 2 < n and src[i + 1] == "r" and src[i + 2] in ('"', "#"):
            raw_start = i
            j = i + 2
        else:
            j = -1
        if raw_start is not None:
            hashes = 0
            while j < n and src[j] == "#":
                hashes += 1
                j += 1
            if j < n and src[j] == '"':
                j += 1
                end_marker = '"' + ("#" * hashes)
                end_pos = src.find(end_marker, j)
                i = n if end_pos == -1 else end_pos + len(end_marker)
                tokens.append(("STR", src[raw_start:i], raw_start, i))
                continue
        # Byte/C string literal: b"...", c"..."
        if ch in ("b", "c") and i + 1 < n and src[i + 1] == '"':
            start = i
            i += 2
            while i < n:
                if src[i] == "\\":
                    i += 2
                elif src[i] == '"':
                    i += 1
                    break
                else:
                    i += 1
            tokens.append(("STR", src[start:i], start, i))
            continue
        # Normal string literal
        if ch == '"':
            start = i
            i += 1
            while i < n:
                if src[i] == "\\":
                    i += 2
                elif src[i] == '"':
                    i += 1
                    break
                else:
                    i += 1
            tokens.append(("STR", src[start:i], start, i))
            continue
        # Byte char literal: b'...'
        if ch == "b" and i + 1 < n and src[i + 1] == "'":
            start = i
            i += 2
            if i < n and src[i] == "\\":
                i += 2
                while i < n and src[i] != "'":
                    i += 1
                if i < n:
                    i += 1
            elif i + 1 < n and src[i + 1] == "'":
                i += 2
            tokens.append(("CHAR", src[start:i], start, i))
            continue
        # Char literal vs lifetime
        if ch == "'":
            if i + 1 < n and src[i + 1] == "\\":
                start = i
                i += 2
                while i < n and src[i] != "'":
                    i += 1
                if i < n:
                    i += 1
                tokens.append(("CHAR", src[start:i], start, i))
                continue
            if i + 2 < n and src[i + 1] != "'" and src[i + 2] == "'":
                tokens.append(("CHAR", src[i : i + 3], i, i + 3))
                i += 3
                continue
            tokens.append(("PUNCT", "'", i, i + 1))
            i += 1
            continue
        # Identifier or keyword
        if ch.isalpha() or ch == "_":
            start = i
            i += 1
            while i < n and (src[i].isalnum() or src[i] == "_"):
                i += 1
            tokens.append(("IDENT", src[start:i], start, i))
            continue
        # Number
        if ch.isdigit():
            start = i
            i += 1
            while i < n and (src[i].isalnum() or src[i] == "_"):
                i += 1
            tokens.append(("NUM", src[start:i], start, i))
            continue
        # Punctuation
        tokens.append(("PUNCT", ch, i, i + 1))
        i += 1
    return tokens


def match_delim(tokens: Sequence[Token], open_idx: int, open_ch: str, close_ch: str) -> int:
    """Return index of matching closing delimiter token, or len(tokens) - 1 if unbalanced."""
    depth = 0
    i = open_idx
    n = len(tokens)
    while i < n:
        txt = tokens[i][1]
        if txt == open_ch:
            depth += 1
        elif txt == close_ch:
            depth -= 1
            if depth == 0:
                return i
        i += 1
    return n - 1


def is_outer_attr(tokens: Sequence[Token], idx: int) -> Optional[Tuple[int, List[str]]]:
    """If tokens[idx] starts `#[...]`, return (close_bracket_idx, inner_token_texts)."""
    if idx + 1 >= len(tokens):
        return None
    if tokens[idx][1] != "#" or tokens[idx + 1][1] != "[":
        return None
    end = match_delim(tokens, idx + 1, "[", "]")
    inner = [t[1] for t in tokens[idx + 2 : end]]
    return end, inner


def is_test_attr(inner: Sequence[str]) -> bool:
    if list(inner) == ["test"]:
        return True
    if len(inner) >= 3 and list(inner[-3:]) == [":", ":", "test"] and "(" not in inner:
        return True
    return False


def is_cfg_test_attr(inner: Sequence[str]) -> bool:
    return list(inner) == ["cfg", "(", "test", ")"]


def find_item_end(tokens: Sequence[Token], start_after_attrs: int) -> int:
    """Find the inclusive token index ending the Rust item/statement starting at start_after_attrs."""
    n = len(tokens)
    i = start_after_attrs
    # Skip any stacked outer attributes
    while i < n:
        attr = is_outer_attr(tokens, i)
        if attr is None:
            break
        i = attr[0] + 1
    if i >= n:
        return n - 1

    first_kw = tokens[i][1]
    must_end_semicolon = first_kw in ("let", "const", "static", "type", "use")
    is_if_stmt = first_kw == "if"

    brace_depth = 0
    paren_depth = 0
    bracket_depth = 0

    while i < n:
        txt = tokens[i][1]
        if txt == "(":
            paren_depth += 1
        elif txt == ")":
            paren_depth = max(0, paren_depth - 1)
        elif txt == "[":
            bracket_depth += 1
        elif txt == "]":
            bracket_depth = max(0, bracket_depth - 1)
        elif txt == "{":
            brace_depth += 1
        elif txt == "}":
            brace_depth = max(0, brace_depth - 1)
            if brace_depth == 0 and paren_depth == 0 and bracket_depth == 0 and not must_end_semicolon:
                if is_if_stmt and i + 1 < n and tokens[i + 1][1] == "else":
                    i += 2
                    continue
                return i
        elif txt == ";" and brace_depth == 0 and paren_depth == 0 and bracket_depth == 0:
            return i
        i += 1
    return n - 1


def extract_rust_tests(tokens: Sequence[Token]) -> List[Tuple[str, Tuple[str, ...]]]:
    """Return list of (fn_name, fn_token_signature) for every #[test] function."""
    results: List[Tuple[str, Tuple[str, ...]]] = []
    n = len(tokens)
    i = 0
    while i < n:
        attr = is_outer_attr(tokens, i)
        if attr is None or not is_test_attr(attr[1]):
            i += 1
            continue
        # Found #[test]; scan stacked attributes and fn qualifiers
        j = attr[0] + 1
        while j < n:
            next_attr = is_outer_attr(tokens, j)
            if next_attr is not None:
                j = next_attr[0] + 1
                continue
            kw = tokens[j][1]
            if kw == "pub":
                j += 1
                if j < n and tokens[j][1] == "(":
                    j = match_delim(tokens, j, "(", ")") + 1
                continue
            if kw in ("async", "unsafe", "const"):
                j += 1
                continue
            if kw == "extern":
                j += 1
                if j < n and tokens[j][0] == "STR":
                    j += 1
                continue
            break
        if j + 1 < n and tokens[j][1] == "fn" and tokens[j + 1][0] == "IDENT":
            fn_name = tokens[j + 1][1]
            fn_end = find_item_end(tokens, j)
            sig = tuple(t[1] for t in tokens[j : fn_end + 1])
            results.append((fn_name, sig))
            i = fn_end + 1
        else:
            i = attr[0] + 1
    return results


def split_rust_non_test_and_test(src: str, tokens: Sequence[Token]) -> Tuple[str, List[str]]:
    """Split a src/*.rs file into (non_test_source_text, test_mod_tokens).

    - non_test_source_text preserves exact source text outside #[cfg(test)] items
      and standalone #[test] functions so any non-test change in src/ is caught.
    - test_mod_tokens holds non-comment tokens from #[cfg(test)] mod blocks (that
      contain at least one #[test]) and standalone #[test] functions so editing a
      #[cfg(test)] hook or comment cannot satisfy Lock 3 without a real test change.
    """
    test_spans: List[Tuple[int, int]] = []
    test_mod_tokens: List[str] = []
    n = len(tokens)
    i = 0
    while i < n:
        attr = is_outer_attr(tokens, i)
        if attr is not None and (is_cfg_test_attr(attr[1]) or is_test_attr(attr[1])):
            end_idx = find_item_end(tokens, i)
            start_off = tokens[i][2]
            end_off = tokens[end_idx][3]
            test_spans.append((start_off, end_off))
            item_tokens = tokens[i : end_idx + 1]
            # Check if this is a #[test] fn or a #[cfg(test)] mod containing #[test]
            after = attr[0] + 1
            while after < end_idx:
                nxt = is_outer_attr(tokens, after)
                if nxt is None:
                    break
                after = nxt[0] + 1
            is_mod = after <= end_idx and (
                tokens[after][1] == "mod"
                or (
                    tokens[after][1] == "pub"
                    and after + 1 <= end_idx
                    and tokens[after + 1][1] == "mod"
                )
            )
            if is_test_attr(attr[1]) or (is_mod and extract_rust_tests(item_tokens)):
                test_mod_tokens.extend(t[1] for t in item_tokens)
            i = end_idx + 1
            continue
        i += 1

    if not test_spans:
        return src, []

    non_test_parts: List[str] = []
    pos = 0
    for s, e in test_spans:
        if s > pos:
            non_test_parts.append(src[pos:s])
        pos = max(pos, e)
    if pos < len(src):
        non_test_parts.append(src[pos:])
    return "".join(non_test_parts), test_mod_tokens


# ── Robot test & picture collection ─────────────────────────────────────────

ROBOT_TEST_SINGLE = re.compile(r"^[ \t]*Test[ \t]+'((?:[^']|'')+)'[ \t]*\{")
ROBOT_TEST_DOUBLE = re.compile(r'^[ \t]*Test[ \t]+"((?:[^"`]|`.)+)"[ \t]*\{')


def extract_robot_tests(ps1_text: str) -> List[str]:
    names: List[str] = []
    for line in ps1_text.splitlines():
        stripped = line.lstrip()
        if stripped.startswith("#"):
            continue
        m = ROBOT_TEST_SINGLE.match(line)
        if m:
            names.append(m.group(1).replace("''", "'"))
            continue
        m = ROBOT_TEST_DOUBLE.match(line)
        if m:
            names.append(m.group(1))
    return names


def ps1_non_comment_lines(ps1_text: str) -> List[str]:
    out: List[str] = []
    for line in ps1_text.splitlines():
        s = line.strip()
        if not s or s.startswith("#"):
            continue
        out.append(s)
    return out


def has_added_or_replaced(old_seq: Sequence[str], new_seq: Sequence[str]) -> bool:
    """True only if new_seq adds or modifies elements compared to old_seq (pure deletion is False)."""
    sm = difflib.SequenceMatcher(None, old_seq, new_seq)
    for tag, _i1, _i2, _j1, _j2 in sm.get_opcodes():
        if tag in ("insert", "replace"):
            return True
    return False


# ── Collecting all tests at a git revision ──────────────────────────────────

class RevSnapshot:
    def __init__(self, repo: str, rev: str) -> None:
        self.repo = repo
        self.rev = rev
        self.files = git_lines(repo, "ls-tree", "-r", "--name-only", rev)
        self.rust_tests: List[Tuple[str, str, Tuple[str, ...]]] = []  # (rel_path, fn_name, sig)
        self.robot_tests: List[Tuple[str, str]] = []  # (rel_path, test_name)
        self.pictures: List[str] = []  # rel_path under tests/robot/pictures/

        for rel in self.files:
            if (rel.startswith("src/") or rel.startswith("tests/")) and rel.endswith(".rs"):
                src = git_show_text(repo, rev, rel)
                tokens = tokenize_rust(src)
                for fn_name, sig in extract_rust_tests(tokens):
                    self.rust_tests.append((rel, fn_name, sig))
            elif rel.startswith("tests/robot/") and rel.endswith(".ps1"):
                ps1 = git_show_text(repo, rev, rel)
                for name in extract_robot_tests(ps1):
                    self.robot_tests.append((rel, name))
            elif rel.startswith("tests/robot/pictures/"):
                self.pictures.append(rel)


# ── Lock 1: Disappeared tests ───────────────────────────────────────────────

def check_lock1(base_snap: RevSnapshot, head_snap: RevSnapshot, explained: Dict[str, str]) -> Tuple[List[str], List[str]]:
    """Return (failures, info_lines)."""
    failures: List[str] = []
    info: List[str] = []

    # 1a. Rust #[test] functions (multiset by fn_name so duplicates cannot hide removal)
    base_rust_counts = collections.Counter(fn for _rel, fn, _sig in base_snap.rust_tests)
    head_rust_counts = collections.Counter(fn for _rel, fn, _sig in head_snap.rust_tests)
    base_rust_paths: Dict[str, List[str]] = collections.defaultdict(list)
    for rel, fn, _sig in base_snap.rust_tests:
        base_rust_paths[fn].append(rel)

    for fn_name in sorted(base_rust_counts):
        missing = base_rust_counts[fn_name] - head_rust_counts[fn_name]
        if missing <= 0:
            continue
        paths = base_rust_paths[fn_name]
        candidates = [fn_name] + [f"{p}::{fn_name}" for p in paths]
        matched = next((c for c in candidates if c in explained), None)
        if matched is not None:
            info.append(f"  [ALLOWED] removed Rust test '{fn_name}': {explained[matched]}")
        else:
            failures.append(
                f"FAIL [lock1_removed_test]: Rust test removed or renamed: {fn_name} (was in {', '.join(paths)})"
            )
            failures.append(f"  If intentional, add to PR description: Removed test: {fn_name} - <reason>")

    # 1b. Named robot tests
    base_robot_counts = collections.Counter(name for _rel, name in base_snap.robot_tests)
    head_robot_counts = collections.Counter(name for _rel, name in head_snap.robot_tests)
    for name in sorted(base_robot_counts):
        if base_robot_counts[name] <= head_robot_counts[name]:
            continue
        if name in explained:
            info.append(f"  [ALLOWED] removed robot test '{name}': {explained[name]}")
        else:
            failures.append(f"FAIL [lock1_removed_test]: robot test removed or renamed: {name}")
            failures.append(f"  If intentional, add to PR description: Removed test: {name} - <reason>")

    # 1c. Approved pictures in tests/robot/pictures/
    head_pics = set(head_snap.pictures)
    for pic in sorted(base_snap.pictures):
        if pic in head_pics:
            continue
        short_name = Path(pic).name
        matched = pic if pic in explained else (short_name if short_name in explained else None)
        if matched is not None:
            info.append(f"  [ALLOWED] removed approved picture '{pic}': {explained[matched]}")
        else:
            failures.append(f"FAIL [lock1_removed_test]: approved picture removed or renamed: {pic}")
            failures.append(f"  If intentional, add to PR description: Removed test: {pic} - <reason>")

    return failures, info


# ── Lock 3: App code in src/ without a new or changed test ──────────────────

def check_lock3(
    repo: str,
    merge_base: str,
    head: str,
    base_snap: RevSnapshot,
    head_snap: RevSnapshot,
    no_test_reason: Optional[str],
) -> Tuple[List[str], List[str]]:
    changed_src = git_lines(repo, "diff", "--name-only", merge_base, head, "--", "src/")
    base_files = set(base_snap.files)
    head_files = set(head_snap.files)

    app_changed_files: List[str] = []
    src_test_code_added_or_changed = False

    for rel in changed_src:
        old_src = git_show_text(repo, merge_base, rel) if rel in base_files else ""
        new_src = git_show_text(repo, head, rel) if rel in head_files else ""
        if not rel.endswith(".rs"):
            if old_src != new_src:
                app_changed_files.append(rel)
            continue
        old_toks = tokenize_rust(old_src) if old_src else []
        new_toks = tokenize_rust(new_src) if new_src else []
        old_app, old_test_toks = split_rust_non_test_and_test(old_src, old_toks)
        new_app, new_test_toks = split_rust_non_test_and_test(new_src, new_toks)
        if old_app != new_app:
            app_changed_files.append(rel)
        if has_added_or_replaced(old_test_toks, new_test_toks):
            src_test_code_added_or_changed = True

    if not app_changed_files:
        return [], ["PASS [lock3_app_needs_test]: no non-test changes in src/."]

    # Check if at least one test is new or changed in src/, tests/, or tests/robot/
    test_changed_reasons: List[str] = []

    # 1. Any new or modified #[test] function in src/ or tests/
    base_test_sigs: Dict[str, List[Tuple[str, ...]]] = collections.defaultdict(list)
    for _rel, fn, sig in base_snap.rust_tests:
        base_test_sigs[fn].append(sig)
    for rel, fn, sig in head_snap.rust_tests:
        if sig not in base_test_sigs.get(fn, []):
            test_changed_reasons.append(f"Rust #[test] {rel}::{fn}")
            break

    # 2. Non-comment test code added/changed inside #[cfg(test)] in src/*.rs (when file has tests)
    if not test_changed_reasons and src_test_code_added_or_changed:
        test_changed_reasons.append("test code in src/ (#[cfg(test)])")

    # 3. Any non-comment code added/changed in tests/*.rs
    if not test_changed_reasons:
        changed_tests = git_lines(repo, "diff", "--name-only", merge_base, head, "--", "tests/")
        for rel in changed_tests:
            if rel.endswith(".rs") and rel in head_files:
                old_t = tokenize_rust(git_show_text(repo, merge_base, rel)) if rel in base_files else []
                new_t = tokenize_rust(git_show_text(repo, head, rel))
                if has_added_or_replaced([t[1] for t in old_t], [t[1] for t in new_t]):
                    test_changed_reasons.append(f"integration test file {rel}")
                    break
            elif rel.startswith("tests/robot/") and rel.endswith(".ps1") and rel in head_files:
                old_l = ps1_non_comment_lines(git_show_text(repo, merge_base, rel)) if rel in base_files else []
                new_l = ps1_non_comment_lines(git_show_text(repo, head, rel))
                if has_added_or_replaced(old_l, new_l):
                    test_changed_reasons.append(f"robot test file {rel}")
                    break
            elif rel.startswith("tests/robot/pictures/") and rel in head_files:
                old_b = git_show_bytes(repo, merge_base, rel) if rel in base_files else None
                new_b = git_show_bytes(repo, head, rel)
                if old_b != new_b:
                    test_changed_reasons.append(f"approved picture {rel}")
                    break

    if test_changed_reasons:
        return [], [
            f"PASS [lock3_app_needs_test]: src/ changed ({', '.join(app_changed_files)}) with test change ({test_changed_reasons[0]})."
        ]

    if no_test_reason is not None:
        return [], [
            f"PASS [lock3_app_needs_test]: src/ changed ({', '.join(app_changed_files)}), allowed by PR description: No test: {no_test_reason}"
        ]

    return [
        f"FAIL [lock3_app_needs_test]: app code changed in src/ ({', '.join(app_changed_files)}) without a new or updated test in src/, tests/, or tests/robot/.",
        "  Add or update a test, or explain why none is needed in the PR description: No test: <reason>",
    ], []


BANNED_OLD_WORDS = ("before restore", "from before this windows", "kept entries")


def check_old_words_in_src(repo_root: str) -> int:
    """Count customer-visible string literals in src/ containing retired wording.

    Comments and #[cfg(test)] / #[test] code are excluded via the shared Rust parser.
    Prints violation details to stderr and the integer count to stdout.
    """
    src_dir = Path(repo_root) / "src"
    if not src_dir.is_dir():
        print(0)
        return 0
    hits = 0
    for rs_path in sorted(src_dir.rglob("*.rs")):
        try:
            text = rs_path.read_text(encoding="utf-8-sig")
        except (OSError, UnicodeDecodeError) as exc:
            raise CheckError(f"cannot read {rs_path}: {exc}") from exc
        non_test_src, _ = split_rust_non_test_and_test(text, tokenize_rust(text))
        for kind, tok, start, _end in tokenize_rust(non_test_src):
            if kind != "STR":
                continue
            low = tok.lower()
            for phrase in BANNED_OLD_WORDS:
                if phrase in low:
                    hits += 1
                    line_no = non_test_src.count("\n", 0, start) + 1
                    rel = rs_path.relative_to(Path(repo_root))
                    print(f"  [old_words] {rel}:{line_no}: contains '{phrase}'", file=sys.stderr)
                    break
    print(hits)
    return 0


def main(argv: Sequence[str]) -> int:
    parser = argparse.ArgumentParser(description="LRGEX Restore PR description & test locks")
    parser.add_argument("--check-old-words", metavar="ROOT", help="Count banned old words in customer-visible src/ strings")
    parser.add_argument("--repo-root", default=".", help="Path to git repository root")
    parser.add_argument("--base", help="PR base commit or ref")
    parser.add_argument("--head", default="HEAD", help="PR head commit or ref")
    parser.add_argument("--gh-repo", help="GitHub owner/repo for live PR description read")
    parser.add_argument("--pr-number", help="GitHub PR number for live PR description read")
    parser.add_argument("--pr-body-file", help="Path to PR description text file (for selftests)")
    parser.add_argument("--pr-author", default="contributor", help="PR author login (with --pr-body-file)")
    args = parser.parse_args(list(argv))

    try:
        if args.check_old_words is not None:
            return check_old_words_in_src(args.check_old_words)

        if not args.base:
            raise CheckError("--base is required")
        using_gh = bool(args.gh_repo or args.pr_number)
        using_file = bool(args.pr_body_file)
        if using_gh == using_file:
            raise CheckError("specify either (--gh-repo and --pr-number) or --pr-body-file")
        if using_gh:
            if not (args.gh_repo and args.pr_number):
                raise CheckError("--gh-repo and --pr-number must be provided together")
            pr_body, pr_author = read_pr_live(args.gh_repo, args.pr_number)
        else:
            pr_body, pr_author = read_pr_file(args.pr_body_file, args.pr_author)

        merge_base = run_cmd(["git", "-C", args.repo_root, "merge-base", args.base, args.head]).strip()
        if not merge_base:
            raise CheckError("git merge-base returned empty output")

        clean_body = strip_html_comments(pr_body)
        failures: List[str] = []

        # 1. Before / After check
        ba_failures = check_before_after(clean_body, pr_author)
        if ba_failures:
            failures.extend(ba_failures)
        elif pr_author == "dependabot[bot]":
            print("PASS [pr_description]: Dependabot PR (Before / After skipped).")
        else:
            print("PASS [pr_description]: PR description includes Before and After sections.")

        # Collect snapshots once for Lock 1 and Lock 3
        base_snap = RevSnapshot(args.repo_root, merge_base)
        head_snap = RevSnapshot(args.repo_root, args.head)

        # 2. Lock 1 (removed/renamed tests)
        explained_removed = parse_removed_test_lines(clean_body)
        lock1_failures, lock1_info = check_lock1(base_snap, head_snap, explained_removed)
        for line in lock1_info:
            print(line)
        if lock1_failures:
            failures.extend(lock1_failures)
        else:
            print(
                f"PASS [lock1_removed_test]: no unexplained removed tests "
                f"(Rust: {len(base_snap.rust_tests)}->{len(head_snap.rust_tests)}, "
                f"robot: {len(base_snap.robot_tests)}->{len(head_snap.robot_tests)}, "
                f"pictures: {len(base_snap.pictures)}->{len(head_snap.pictures)})."
            )

        # 3. Lock 3 (app code in src/ without a test)
        no_test_reason = parse_no_test_reason(clean_body)
        lock3_failures, lock3_info = check_lock3(
            args.repo_root, merge_base, args.head, base_snap, head_snap, no_test_reason
        )
        for line in lock3_info:
            print(line)
        if lock3_failures:
            failures.extend(lock3_failures)

        if failures:
            for line in failures:
                print(line)
            return 1
        return 0

    except CheckError as exc:
        print(f"FAIL [fail_closed]: {exc}")
        return 1
    except Exception as exc:  # fail-closed on any unexpected error
        print(f"FAIL [fail_closed]: unexpected error: {exc}")
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
