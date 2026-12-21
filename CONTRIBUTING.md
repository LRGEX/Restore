# Contributing to LRGEX Restore

Thanks for helping improve **LRGEX Restore**!

## Branch & Pull Request Workflow
1. **Target `dev`** — all feature and bug-fix PRs must target the **`dev`** branch (never `master`; `master` is production and released by maintainers only).
2. **One PR = one logical change** — keep diffs focused and easy to review.
3. **Never commit private/local files or secrets** — `.nupkg`, `.pat`, `signing.key`, and local deploy scripts are blocked by CI.

## Testing & Quality Expectations
- Run `cargo test` locally before opening a PR.
- **Regression tests:** Any bug fix or new feature touching data safety, backups, restores, config/migration, path/drive healing, CLI behavior, or security should include a fast unit test that fails without the fix. *(Pure UI copy or layout tweaks do not need unit tests.)*
- Do not silence tests with `#[ignore]` — CI fails on unexpected skips.
- Every PR runs automated checks on GitHub Actions (`Lint & Actionlint` + `Build, Test & Installer` on `windows-latest`, including Inno Setup compilation).

## License & Trademark
- Code contributions are licensed under **GPL-3.0-or-later** (see [LICENSE](LICENSE)).
- The **LRGEX** name and logo are protected separately (see [TRADEMARK.md](TRADEMARK.md)).
