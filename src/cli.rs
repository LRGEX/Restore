//! Command-line frontend for LRGEX Restore (Steps 4, 5a, 5b, 6: read, change, restore, init).
//!
//! Pure CLI layer: parses arguments, handles confirmations and live stderr
//! progress, resolves the home directory without creating files when
//! uninitialized, calls `crate::ops`, and formats stdout/stderr.
//! Zero business logic lives here.

use serde::Serialize;
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::config;
use crate::ops;
use crate::synclog;

pub const EXIT_OK: i32 = 0;
pub const EXIT_ERR: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_NOT_INIT: i32 = 3;

const NOT_INIT_MSG: &str = "Run 'lr init <backup-folder>' or open LRGEX Restore.";

/// Returns `true` when `args` (including `argv[0]`) should be handled by the CLI
/// rather than the 1.7.5 GUI / `-sync` / `-autorestore` / `-link` paths.
///
/// - No arguments -> `false` (GUI).
/// - Pure 1.7.5 legacy flags (`-sync`, `-autorestore`, `-link <path>`) -> `false`.
/// - Anything else (known CLI commands, `--help`, `--version`, or unknown args) -> `true`
///   so unknown commands exit `2` instead of opening the GUI.
pub fn is_cli_invocation(args: &[String]) -> bool {
    if args.len() <= 1 {
        return false;
    }
    let mut i = 1;
    let mut has_legacy = false;
    while i < args.len() {
        match args[i].as_str() {
            "-sync" | "-autorestore" => {
                has_legacy = true;
            }
            "-link" => {
                has_legacy = true;
                if i + 1 < args.len() {
                    i += 1;
                }
            }
            _ => return true,
        }
        i += 1;
    }
    !has_legacy
}

/// If launched from an interactive console without redirected std handles (because
/// `LRGEXRestore.exe` uses `windows_subsystem = "windows"`), attach to the parent
/// console so output is visible. When stdout or stderr is already piped/redirected,
/// leave the inherited handles untouched.
pub fn ensure_console_if_unattached() {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Console::{
            AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
            STD_OUTPUT_HANDLE,
        };
        unsafe {
            let out = GetStdHandle(STD_OUTPUT_HANDLE);
            let err = GetStdHandle(STD_ERROR_HANDLE);
            let valid = |h: windows_sys::Win32::Foundation::HANDLE| {
                !h.is_null() && h != INVALID_HANDLE_VALUE
            };
            if !valid(out) && !valid(err) {
                let _ = AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
    }
}

/// Write UTF-8 to stdout, ignoring broken/closed pipe errors (never panics).
fn write_stdout(s: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(s.as_bytes());
    let _ = out.flush();
}

/// Write raw UTF-8 to stderr, ignoring broken/closed pipe errors (never panics).
fn write_stderr_raw(s: &str) {
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(s.as_bytes());
    let _ = err.flush();
}

/// Write a UTF-8 line to stderr, ignoring broken/closed pipe errors (never panics).
pub fn write_stderr_line(s: &str) {
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(s.as_bytes());
    let _ = err.write_all(b"\n");
    let _ = err.flush();
}

/// Returns true when the given Win32 standard handle is attached to an interactive console.
fn is_std_handle_tty(std_handle_id: u32) -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Console::{GetConsoleMode, GetStdHandle};
        unsafe {
            let h = GetStdHandle(std_handle_id);
            if h.is_null() || h == INVALID_HANDLE_VALUE {
                return false;
            }
            let mut mode: u32 = 0;
            GetConsoleMode(h, &mut mode) != 0
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = std_handle_id;
        false
    }
}

fn is_stdin_tty() -> bool {
    #[cfg(target_os = "windows")]
    {
        is_std_handle_tty(windows_sys::Win32::System::Console::STD_INPUT_HANDLE)
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

fn is_stderr_tty() -> bool {
    #[cfg(target_os = "windows")]
    {
        is_std_handle_tty(windows_sys::Win32::System::Console::STD_ERROR_HANDLE)
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Ask for interactive confirmation (default No) when at a real terminal.
/// Never asks in `--json` mode or when stdin is not a terminal: exits 2 and
/// changes nothing unless `--yes` was passed.
fn require_confirmation(prompt: &str, action_desc: &str, yes: bool, json: bool) -> Result<(), i32> {
    if yes {
        return Ok(());
    }
    if json || !is_stdin_tty() {
        return Err(emit_error(
            &format!(
                "Confirmation required to {}. Re-run with --yes to confirm.",
                action_desc
            ),
            EXIT_USAGE,
            json,
        ));
    }
    write_stderr_raw(&format!("{} [y/N]: ", prompt));
    let mut line = String::new();
    let read_ok = std::io::stdin().lock().read_line(&mut line).is_ok();
    let ans = line.trim().to_ascii_lowercase();
    if read_ok && (ans == "y" || ans == "yes") {
        Ok(())
    } else {
        write_stderr_line("Cancelled — nothing changed.");
        Err(EXIT_ERR)
    }
}

/// Live single-line progress reporter on stderr for long-running CLI operations.
/// Suppressed automatically when `--quiet` or `--json` is active.
struct ProgressPrinter {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl ProgressPrinter {
    fn start(quiet: bool, json: bool) -> Self {
        if quiet || json {
            return Self {
                stop: Arc::new(AtomicBool::new(true)),
                handle: None,
            };
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let is_tty = is_stderr_tty();
        let my_pid = std::process::id();
        let handle = std::thread::spawn(move || {
            let mut last_line = String::new();
            let mut last_label = String::new();
            while !stop_bg.load(Ordering::Relaxed) {
                if let Some(st) = synclog::read_status() {
                    if st.pid == my_pid && st.phase < 3 {
                        if is_tty {
                            let line = if st.bytes_total > 0 {
                                let pct = (st.bytes_done * 100 / st.bytes_total).min(100);
                                format!(
                                    "  {} — {}% ({}/{})",
                                    st.label,
                                    pct,
                                    format_bytes(st.bytes_done),
                                    format_bytes(st.bytes_total)
                                )
                            } else if st.files_done > 0 {
                                format!("  {} — {} files", st.label, st.files_done)
                            } else {
                                format!("  Syncing {}...", st.label)
                            };
                            if line != last_line {
                                let pad = last_line.len().saturating_sub(line.len());
                                write_stderr_raw(&format!("\r{}{}", line, " ".repeat(pad)));
                                last_line = line;
                            }
                        } else if !st.label.is_empty() && st.label != last_label {
                            write_stderr_line(&format!("Syncing {}...", st.label));
                            last_label = st.label;
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            if is_tty && !last_line.is_empty() {
                write_stderr_raw(&format!("\r{}\r", " ".repeat(last_line.len())));
            }
        });
        Self {
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for ProgressPrinter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[derive(Serialize)]
struct JsonError<'a> {
    error: &'a str,
    exit_code: i32,
}

#[derive(Serialize)]
struct JsonVersion<'a> {
    name: &'a str,
    version: &'a str,
}

#[derive(Serialize)]
struct JsonHelpCommand<'a> {
    name: &'a str,
    usage: &'a str,
    summary: &'a str,
}

#[derive(Serialize)]
struct JsonHelp<'a> {
    usage: &'a str,
    commands: Vec<JsonHelpCommand<'a>>,
    options: Vec<&'a str>,
}

#[derive(Serialize)]
struct JsonVersions {
    name: String,
    path: String,
    count: usize,
    versions: Vec<ops::VersionInfo>,
}

#[derive(Serialize)]
struct JsonLog {
    tail: usize,
    count: usize,
    lines: Vec<String>,
}

#[derive(Serialize)]
struct JsonScan {
    count: usize,
    found: Vec<ops::FoundSaveInfo>,
}

#[derive(Serialize)]
struct JsonAdd {
    path: String,
    name: String,
    already_tracked: bool,
    auto_restore: bool,
    synced: bool,
    sync_ok: Option<bool>,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    exit_code: i32,
}

#[derive(Serialize)]
struct JsonRemove {
    path: String,
    name: String,
    had_backup: bool,
    backup_deleted: bool,
    message: String,
    exit_code: i32,
}

#[derive(Serialize)]
struct JsonSync {
    results: Vec<ops::SyncPairResult>,
    ok_count: usize,
    restored_count: usize,
    skipped_count: usize,
    fail_count: usize,
    aborted: bool,
    exit_code: i32,
}

#[derive(Serialize)]
struct JsonRepair {
    name: String,
    old_path: String,
    new_path: String,
    exit_code: i32,
}

#[derive(Serialize)]
struct JsonScanAddItem {
    name: String,
    path: String,
    added: bool,
    backed_up: bool,
    message: String,
}

#[derive(Serialize)]
struct JsonScanAdd {
    count: usize,
    found: Vec<ops::FoundSaveInfo>,
    results: Vec<JsonScanAddItem>,
    added_count: usize,
    fail_count: usize,
    exit_code: i32,
}

#[derive(Serialize)]
struct JsonSetInterval {
    setting: &'static str,
    sync_interval_minutes: i32,
    task_registered: bool,
    exit_code: i32,
}

#[derive(Serialize)]
struct JsonSetMaxVersions {
    setting: &'static str,
    max_versions: i32,
    exit_code: i32,
}

#[derive(Serialize)]
struct JsonSetExclusions {
    setting: &'static str,
    excluded_names: Vec<String>,
    exit_code: i32,
}

#[derive(Serialize)]
struct JsonSetAutoRestore {
    setting: &'static str,
    name: String,
    path: String,
    auto_restore: bool,
    exit_code: i32,
}

#[derive(Serialize)]
struct JsonConfigFile {
    file: String,
    folder_count: usize,
    exit_code: i32,
}

#[derive(Serialize)]
struct JsonRestore {
    aborted: bool,
    precheck_skipped: Vec<ops::RestoreSkip>,
    results: Vec<ops::RestorePairResult>,
    ok_count: usize,
    skipped_count: usize,
    fail_count: usize,
    exit_code: i32,
}

#[derive(Serialize)]
struct JsonVersionRestore {
    name: String,
    path: String,
    version_id: String,
    message: String,
    exit_code: i32,
}

#[derive(Serialize)]
struct JsonInit {
    home: String,
    exe_path: String,
    reconnected: bool,
    switched_from: Option<String>,
    existing_folders: Option<usize>,
    list_unreadable: bool,
    exe_updated: bool,
    schedule_registered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    schedule_note: Option<&'static str>,
    right_click_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    exit_code: i32,
}

fn emit_json<T: Serialize>(value: &T) {
    if let Ok(text) = serde_json::to_string_pretty(value) {
        write_stdout(&format!("{}\n", text));
    }
}

fn emit_error(msg: &str, code: i32, json: bool) -> i32 {
    if json {
        emit_json(&JsonError {
            error: msg,
            exit_code: code,
        });
    } else {
        write_stderr_line(msg);
    }
    code
}

fn require_home(json: bool) -> Result<(), i32> {
    match config::resolve_cli_home() {
        Some(home) => {
            config::set_home_override(Some(home));
            Ok(())
        }
        None => Err(emit_error(NOT_INIT_MSG, EXIT_NOT_INIT, json)),
    }
}

/// Entry point for CLI commands (`args` excludes `argv[0]`). Returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    // First scan for global flags (`--json`, `--quiet`/`-q`, `--yes`/`-y`, `--help`/`-h`,
    // `--version`/`-V`) before any `--` separator so `--json` works in any position.
    let mut json = false;
    let mut quiet = false;
    let mut yes = false;
    let mut want_help = false;
    let mut want_version = false;
    let mut filtered: Vec<String> = Vec::with_capacity(args.len());
    let mut after_double_dash = false;

    for arg in args {
        if after_double_dash {
            filtered.push(arg.clone());
            continue;
        }
        match arg.as_str() {
            "--" => {
                after_double_dash = true;
                filtered.push(arg.clone());
            }
            "--json" => json = true,
            "--quiet" | "-q" => quiet = true,
            "--yes" | "-y" => yes = true,
            "--help" | "-h" => want_help = true,
            "--version" | "-V" => want_version = true,
            _ => filtered.push(arg.clone()),
        }
    }

    // Separate leading `--` if any for command dispatch
    let cmd_tokens: Vec<&str> = filtered.iter().map(|s| s.as_str()).collect();

    if want_help {
        let topic = cmd_tokens
            .iter()
            .copied()
            .find(|t| *t != "--" && !t.starts_with('-'));
        return cmd_help(topic, json);
    }

    if want_version {
        let extra = cmd_tokens
            .iter()
            .copied()
            .filter(|t| *t != "--" && *t != "version")
            .next();
        if let Some(tok) = extra {
            return emit_error(
                &format!("Unexpected argument '{}' with --version.", tok),
                EXIT_USAGE,
                json,
            );
        }
        return cmd_version(json);
    }

    let Some(&cmd) = cmd_tokens.first() else {
        return emit_error(
            "No command provided. Run 'lr help' for available commands.",
            EXIT_USAGE,
            json,
        );
    };

    if cmd.starts_with('-') {
        return emit_error(
            &format!("Unknown option '{}'. Run 'lr help' for available options.", cmd),
            EXIT_USAGE,
            json,
        );
    }

    let rest = &cmd_tokens[1..];
    match cmd {
        "help" => {
            let mut pos = Vec::new();
            for &t in rest {
                if t == "--" {
                    continue;
                }
                if t.starts_with('-') {
                    return emit_error(
                        &format!("Unknown option '{}' for 'help'.", t),
                        EXIT_USAGE,
                        json,
                    );
                }
                pos.push(t);
            }
            if pos.len() > 1 {
                return emit_error("Usage: lr help [command]", EXIT_USAGE, json);
            }
            cmd_help(pos.first().copied(), json)
        }
        "version" => {
            if let Some(&bad) = rest.first() {
                return emit_error(
                    &format!("Unexpected argument '{}' for 'version'.", bad),
                    EXIT_USAGE,
                    json,
                );
            }
            cmd_version(json)
        }
        "status" => {
            if let Some(&bad) = rest.first() {
                return emit_error(
                    &format!("Unexpected argument '{}' for 'status'. Usage: lr status [--json]", bad),
                    EXIT_USAGE,
                    json,
                );
            }
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_status(json)
        }
        "list" => {
            if let Some(&bad) = rest.first() {
                return emit_error(
                    &format!("Unexpected argument '{}' for 'list'. Usage: lr list [--json]", bad),
                    EXIT_USAGE,
                    json,
                );
            }
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_list(json, quiet)
        }
        "restore" => {
            let mut all = false;
            let mut pos = Vec::new();
            let mut dd = false;
            for &t in rest {
                if !dd && t == "--" {
                    dd = true;
                    continue;
                }
                if !dd && t == "--all" {
                    all = true;
                } else if !dd && t.starts_with('-') {
                    return emit_error(
                        &format!(
                            "Unknown option '{}' for 'restore'. Usage: lr restore <target> | --all [--yes] [--json]",
                            t
                        ),
                        EXIT_USAGE,
                        json,
                    );
                } else {
                    pos.push(t);
                }
            }
            if (all && !pos.is_empty()) || (!all && pos.len() != 1) {
                return emit_error(
                    "Usage: lr restore <target> | --all [--yes] [--json]",
                    EXIT_USAGE,
                    json,
                );
            }
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_restore(pos.first().copied(), all, yes, json, quiet)
        }
        "versions" => {
            // Note: a customer may have a protected folder literally named `restore`.
            // - `lr versions restore` (1 arg) or `lr versions -- restore` lists versions of folder `restore`.
            // - `lr versions restore <target> <id>` (3 args, `restore` before `--`) restores one version.
            let mut pos: Vec<(&str, bool)> = Vec::new();
            let mut dd = false;
            for &t in rest {
                if !dd && t == "--" {
                    dd = true;
                    continue;
                }
                if !dd && t.starts_with('-') {
                    return emit_error(
                        &format!(
                            "Unknown option '{}' for 'versions'. Usage: lr versions <target> | lr versions restore <target> <id> [--yes] [--json]",
                            t
                        ),
                        EXIT_USAGE,
                        json,
                    );
                }
                pos.push((t, dd));
            }
            if pos.len() == 1 {
                if let Err(code) = require_home(json) {
                    return code;
                }
                return cmd_versions(pos[0].0, json);
            }
            if pos.len() >= 2 && pos[0].0 == "restore" && !pos[0].1 {
                if pos.len() != 3 {
                    return emit_error(
                        "Usage: lr versions restore <target> <id> [--yes] [--json]",
                        EXIT_USAGE,
                        json,
                    );
                }
                if let Err(code) = require_home(json) {
                    return code;
                }
                return cmd_versions_restore(pos[1].0, pos[2].0, yes, json);
            }
            emit_error(
                "Usage: lr versions <target> | lr versions restore <target> <id> [--yes] [--json]",
                EXIT_USAGE,
                json,
            )
        }
        "log" => {
            let mut tail: usize = 30;
            let mut i = 0;
            while i < rest.len() {
                let t = rest[i];
                if t == "--tail" {
                    let Some(&val) = rest.get(i + 1) else {
                        return emit_error(
                            "Missing value for --tail. Usage: lr log [--tail N] [--json]",
                            EXIT_USAGE,
                            json,
                        );
                    };
                    match parse_positive_usize(val) {
                        Some(n) => tail = n,
                        None => {
                            return emit_error(
                                &format!("Invalid --tail value '{}' (must be a positive integer).", val),
                                EXIT_USAGE,
                                json,
                            );
                        }
                    }
                    i += 2;
                } else if let Some(val) = t.strip_prefix("--tail=") {
                    match parse_positive_usize(val) {
                        Some(n) => tail = n,
                        None => {
                            return emit_error(
                                &format!("Invalid --tail value '{}' (must be a positive integer).", val),
                                EXIT_USAGE,
                                json,
                            );
                        }
                    }
                    i += 1;
                } else if t.starts_with('-') {
                    return emit_error(
                        &format!("Unknown option '{}' for 'log'. Usage: lr log [--tail N] [--json]", t),
                        EXIT_USAGE,
                        json,
                    );
                } else {
                    return emit_error(
                        &format!("Unexpected argument '{}' for 'log'. Usage: lr log [--tail N] [--json]", t),
                        EXIT_USAGE,
                        json,
                    );
                }
            }
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_log(tail, json, quiet)
        }
        "add" => {
            let mut no_sync = false;
            let mut no_ar = false;
            let mut pos = Vec::new();
            let mut dd = false;
            for &t in rest {
                if !dd && t == "--" {
                    dd = true;
                    continue;
                }
                if !dd && t == "--no-sync" {
                    no_sync = true;
                } else if !dd && t == "--no-ar" {
                    no_ar = true;
                } else if !dd && t.starts_with('-') {
                    return emit_error(
                        &format!(
                            "Unknown option '{}' for 'add'. Usage: lr add <path> [--no-sync] [--no-ar] [--json]",
                            t
                        ),
                        EXIT_USAGE,
                        json,
                    );
                } else {
                    pos.push(t);
                }
            }
            if pos.len() != 1 {
                return emit_error(
                    "Usage: lr add <path> [--no-sync] [--no-ar] [--json]",
                    EXIT_USAGE,
                    json,
                );
            }
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_add(pos[0], !no_sync, !no_ar, json, quiet)
        }
        "remove" => {
            let mut delete_backup = false;
            let mut pos = Vec::new();
            let mut dd = false;
            for &t in rest {
                if !dd && t == "--" {
                    dd = true;
                    continue;
                }
                if !dd && t == "--delete-backup" {
                    delete_backup = true;
                } else if !dd && t.starts_with('-') {
                    return emit_error(
                        &format!(
                            "Unknown option '{}' for 'remove'. Usage: lr remove <target> [--delete-backup] [--yes] [--json]",
                            t
                        ),
                        EXIT_USAGE,
                        json,
                    );
                } else {
                    pos.push(t);
                }
            }
            if pos.len() != 1 {
                return emit_error(
                    "Usage: lr remove <target> [--delete-backup] [--yes] [--json]",
                    EXIT_USAGE,
                    json,
                );
            }
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_remove(pos[0], delete_backup, yes, json)
        }
        "sync" => {
            let mut force = false;
            let mut pos = Vec::new();
            let mut dd = false;
            for &t in rest {
                if !dd && t == "--" {
                    dd = true;
                    continue;
                }
                if !dd && t == "--force" {
                    force = true;
                } else if !dd && t.starts_with('-') {
                    return emit_error(
                        &format!(
                            "Unknown option '{}' for 'sync'. Usage: lr sync [target] [--force] [--json]",
                            t
                        ),
                        EXIT_USAGE,
                        json,
                    );
                } else {
                    pos.push(t);
                }
            }
            if pos.len() > 1 {
                return emit_error(
                    "Usage: lr sync [target] [--force] [--json]",
                    EXIT_USAGE,
                    json,
                );
            }
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_sync(pos.first().copied(), force, json, quiet)
        }
        "repair" => {
            let mut pos = Vec::new();
            let mut dd = false;
            for &t in rest {
                if !dd && t == "--" {
                    dd = true;
                    continue;
                }
                if !dd && t.starts_with('-') {
                    return emit_error(
                        &format!(
                            "Unknown option '{}' for 'repair'. Usage: lr repair <target> <new-path> [--json]",
                            t
                        ),
                        EXIT_USAGE,
                        json,
                    );
                }
                pos.push(t);
            }
            if pos.len() != 2 {
                return emit_error(
                    "Usage: lr repair <target> <new-path> [--json]",
                    EXIT_USAGE,
                    json,
                );
            }
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_repair(pos[0], pos[1], json)
        }
        "config" => {
            let Some(&sub) = rest.first() else {
                return emit_error(
                    "Usage: lr config <show|set|export|import> ... [--json]",
                    EXIT_USAGE,
                    json,
                );
            };
            let sub_rest = &rest[1..];
            match sub {
                "show" => {
                    if let Some(&bad) = sub_rest.first() {
                        return emit_error(
                            &format!(
                                "Unexpected argument '{}' for 'config show'. Usage: lr config show [--json]",
                                bad
                            ),
                            EXIT_USAGE,
                            json,
                        );
                    }
                    if let Err(code) = require_home(json) {
                        return code;
                    }
                    cmd_config_show(json)
                }
                "set" => {
                    let Some(&key) = sub_rest.first() else {
                        return emit_error(
                            "Usage: lr config set <interval|max-versions|exclusions|auto-restore> ...",
                            EXIT_USAGE,
                            json,
                        );
                    };
                    let key_rest = &sub_rest[1..];
                    match key {
                        "interval" => {
                            if key_rest.len() != 1 {
                                return emit_error(
                                    "Usage: lr config set interval <minutes> [--json]",
                                    EXIT_USAGE,
                                    json,
                                );
                            }
                            let Ok(mins) = key_rest[0].trim().parse::<i32>() else {
                                return emit_error(
                                    &format!(
                                        "Invalid interval '{}' (must be an integer from 1 to 44640).",
                                        key_rest[0]
                                    ),
                                    EXIT_USAGE,
                                    json,
                                );
                            };
                            if !(1..=44640).contains(&mins) {
                                return emit_error(
                                    "Interval must be between 1 and 44640 minutes (31 days max).",
                                    EXIT_USAGE,
                                    json,
                                );
                            }
                            if let Err(code) = require_home(json) {
                                return code;
                            }
                            cmd_config_set_interval(mins, json)
                        }
                        "max-versions" => {
                            if key_rest.len() != 1 {
                                return emit_error(
                                    "Usage: lr config set max-versions <n> [--json]",
                                    EXIT_USAGE,
                                    json,
                                );
                            }
                            let Ok(n) = key_rest[0].trim().parse::<i32>() else {
                                return emit_error(
                                    &format!(
                                        "Invalid max-versions '{}' (must be an integer >= 1).",
                                        key_rest[0]
                                    ),
                                    EXIT_USAGE,
                                    json,
                                );
                            };
                            if n < 1 {
                                return emit_error(
                                    "Max versions must be 1 or more.",
                                    EXIT_USAGE,
                                    json,
                                );
                            }
                            if let Err(code) = require_home(json) {
                                return code;
                            }
                            cmd_config_set_max_versions(n, json)
                        }
                        "exclusions" => {
                            if key_rest.len() != 1 {
                                return emit_error(
                                    "Usage: lr config set exclusions <a,b,c> [--json]",
                                    EXIT_USAGE,
                                    json,
                                );
                            }
                            if let Err(code) = require_home(json) {
                                return code;
                            }
                            let names: Vec<String> = key_rest[0]
                                .split(',')
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                            cmd_config_set_exclusions(names, json)
                        }
                        "auto-restore" => {
                            let mut pos = Vec::new();
                            let mut dd = false;
                            for &t in key_rest {
                                if !dd && t == "--" {
                                    dd = true;
                                    continue;
                                }
                                if !dd && t.starts_with('-') {
                                    return emit_error(
                                        &format!(
                                            "Unknown option '{}' for 'config set auto-restore'. Usage: lr config set auto-restore <target> on|off [--json]",
                                            t
                                        ),
                                        EXIT_USAGE,
                                        json,
                                    );
                                }
                                pos.push(t);
                            }
                            if pos.len() != 2 {
                                return emit_error(
                                    "Usage: lr config set auto-restore <target> on|off [--json]",
                                    EXIT_USAGE,
                                    json,
                                );
                            }
                            let enabled = match pos[1].to_ascii_lowercase().as_str() {
                                "on" => true,
                                "off" => false,
                                other => {
                                    return emit_error(
                                        &format!(
                                            "Invalid value '{}' for auto-restore (expected 'on' or 'off').",
                                            other
                                        ),
                                        EXIT_USAGE,
                                        json,
                                    );
                                }
                            };
                            if let Err(code) = require_home(json) {
                                return code;
                            }
                            cmd_config_set_auto_restore(pos[0], enabled, json)
                        }
                        other => emit_error(
                            &format!(
                                "Unknown config setting '{}'. Expected: interval, max-versions, exclusions, auto-restore.",
                                other
                            ),
                            EXIT_USAGE,
                            json,
                        ),
                    }
                }
                "export" => {
                    let mut pos = Vec::new();
                    let mut dd = false;
                    for &t in sub_rest {
                        if !dd && t == "--" {
                            dd = true;
                            continue;
                        }
                        if !dd && t.starts_with('-') {
                            return emit_error(
                                &format!(
                                    "Unknown option '{}' for 'config export'. Usage: lr config export <file> [--json]",
                                    t
                                ),
                                EXIT_USAGE,
                                json,
                            );
                        }
                        pos.push(t);
                    }
                    if pos.len() != 1 {
                        return emit_error(
                            "Usage: lr config export <file> [--json]",
                            EXIT_USAGE,
                            json,
                        );
                    }
                    if let Err(code) = require_home(json) {
                        return code;
                    }
                    cmd_config_export(pos[0], json)
                }
                "import" => {
                    let mut pos = Vec::new();
                    let mut dd = false;
                    for &t in sub_rest {
                        if !dd && t == "--" {
                            dd = true;
                            continue;
                        }
                        if !dd && t.starts_with('-') {
                            return emit_error(
                                &format!(
                                    "Unknown option '{}' for 'config import'. Usage: lr config import <file> [--yes] [--json]",
                                    t
                                ),
                                EXIT_USAGE,
                                json,
                            );
                        }
                        pos.push(t);
                    }
                    if pos.len() != 1 {
                        return emit_error(
                            "Usage: lr config import <file> [--yes] [--json]",
                            EXIT_USAGE,
                            json,
                        );
                    }
                    if let Err(code) = require_home(json) {
                        return code;
                    }
                    cmd_config_import(pos[0], yes, json)
                }
                other => emit_error(
                    &format!(
                        "Unknown config subcommand '{}'. Usage: lr config <show|set|export|import>",
                        other
                    ),
                    EXIT_USAGE,
                    json,
                ),
            }
        }
        "scan" => {
            let mut add = false;
            for &t in rest {
                if t == "--add" {
                    add = true;
                } else {
                    return emit_error(
                        &format!(
                            "Unexpected argument '{}' for 'scan'. Usage: lr scan [--add] [--yes] [--json]",
                            t
                        ),
                        EXIT_USAGE,
                        json,
                    );
                }
            }
            if let Err(code) = require_home(json) {
                return code;
            }
            if add {
                cmd_scan_add(yes, json, quiet)
            } else {
                cmd_scan(json)
            }
        }
        "init" => {
            let mut direct = false;
            let mut no_schedule = false;
            let mut no_rightclick = false;
            let mut pos = Vec::new();
            let mut dd = false;
            for &t in rest {
                if !dd && t == "--" {
                    dd = true;
                    continue;
                }
                if !dd && t == "--direct" {
                    direct = true;
                } else if !dd && t == "--no-schedule" {
                    no_schedule = true;
                } else if !dd && t == "--no-rightclick" {
                    no_rightclick = true;
                } else if !dd && t.starts_with('-') {
                    return emit_error(
                        &format!(
                            "Unknown option '{}' for 'init'. Usage: lr init <folder> [--direct] [--no-schedule] [--no-rightclick] [--yes] [--json]",
                            t
                        ),
                        EXIT_USAGE,
                        json,
                    );
                } else {
                    pos.push(t);
                }
            }
            if pos.len() != 1 {
                return emit_error(
                    "Usage: lr init <folder> [--direct] [--no-schedule] [--no-rightclick] [--yes] [--json]",
                    EXIT_USAGE,
                    json,
                );
            }
            cmd_init(pos[0], direct, no_schedule, no_rightclick, yes, json)
        }
        other => emit_error(
            &format!("Unknown command '{}'. Run 'lr help' for available commands.", other),
            EXIT_USAGE,
            json,
        ),
    }
}

fn parse_positive_usize(s: &str) -> Option<usize> {
    let n = s.trim().parse::<usize>().ok()?;
    if n >= 1 { Some(n) } else { None }
}

// ==================== COMMAND HANDLERS ====================

fn cmd_version(json: bool) -> i32 {
    let version = env!("CARGO_PKG_VERSION");
    if json {
        emit_json(&JsonVersion {
            name: "LRGEX Restore",
            version,
        });
    } else {
        write_stdout(&format!("LRGEX Restore v{}\n", version));
    }
    EXIT_OK
}

fn cmd_help(topic: Option<&str>, json: bool) -> i32 {
    let commands = vec![
        JsonHelpCommand {
            name: "status",
            usage: "lr status [--json]",
            summary: "Show health, home folder, folder counts, waiting folders, and last sync",
        },
        JsonHelpCommand {
            name: "list",
            usage: "lr list [--json]",
            summary: "List configured folders with backup size, age, version count, and waiting state",
        },
        JsonHelpCommand {
            name: "add",
            usage: "lr add <path> [--no-sync] [--no-ar]",
            summary: "Protect a folder and optionally back it up immediately",
        },
        JsonHelpCommand {
            name: "remove",
            usage: "lr remove <target> [--delete-backup]",
            summary: "Stop protecting a folder (local files stay; backup kept unless --delete-backup)",
        },
        JsonHelpCommand {
            name: "sync",
            usage: "lr sync [target] [--force]",
            summary: "Back up all protected folders, or one folder",
        },
        JsonHelpCommand {
            name: "restore",
            usage: "lr restore <target> | --all",
            summary: "Restore the latest backup for one folder or all folders",
        },
        JsonHelpCommand {
            name: "versions",
            usage: "lr versions <target> | restore <target> <id>",
            summary: "List saved snapshot versions or restore one version",
        },
        JsonHelpCommand {
            name: "scan",
            usage: "lr scan [--add]",
            summary: "Scan the PC for unprotected game save folders (optionally add & back up)",
        },
        JsonHelpCommand {
            name: "repair",
            usage: "lr repair <target> <new-path>",
            summary: "Point a moved or missing folder to its new path",
        },
        JsonHelpCommand {
            name: "log",
            usage: "lr log [--tail N] [--json]",
            summary: "Show the last N lines of sync.log (default 30)",
        },
        JsonHelpCommand {
            name: "config",
            usage: "lr config <show|set|export|import>",
            summary: "Show, update, export, or import configuration settings",
        },
        JsonHelpCommand {
            name: "init",
            usage: "lr init <folder> [--direct] [--no-schedule] [--no-rightclick]",
            summary: "Initialize a new cloud backup home or reconnect an existing one",
        },
        JsonHelpCommand {
            name: "help",
            usage: "lr help [command]",
            summary: "Show help for all commands or one command",
        },
        JsonHelpCommand {
            name: "version",
            usage: "lr version [--json]",
            summary: "Show application version",
        },
    ];

    if let Some(name) = topic {
        let lower = name.to_lowercase();
        let Some(entry) = commands.iter().find(|c| c.name == lower) else {
            return emit_error(
                &format!("Unknown command '{}'. Run 'lr help' for available commands.", name),
                EXIT_USAGE,
                json,
            );
        };
        if json {
            emit_json(entry);
        } else {
            write_stdout(&format!("{}\n  {}\n", entry.usage, entry.summary));
        }
        return EXIT_OK;
    }

    let options = vec![
        "--json        Output a single valid JSON value on stdout",
        "--yes, -y     Skip confirmations",
        "--quiet, -q   Suppress progress lines and non-essential output",
        "--help, -h    Show help",
        "--version, -V Show version",
    ];

    if json {
        emit_json(&JsonHelp {
            usage: "lr <command> [options]",
            commands,
            options,
        });
    } else {
        let mut out = String::new();
        out.push_str("Usage: lr <command> [options]\n\nCommands:\n");
        for c in &commands {
            out.push_str(&format!("  {:<32} {}\n", c.usage, c.summary));
        }
        out.push_str("\nOptions:\n");
        for o in &options {
            out.push_str(&format!("  {}\n", o));
        }
        write_stdout(&out);
    }
    EXIT_OK
}

fn cmd_status(json: bool) -> i32 {
    let st = match ops::try_status() {
        Ok(st) => st,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };
    if json {
        emit_json(&st);
        return EXIT_OK;
    }

    let mut out = String::new();
    out.push_str(&format!("Health:       {} — {}\n", st.health_status, st.health_label));
    out.push_str(&format!("Home:         {}\n", st.home));
    out.push_str(&format!(
        "Folders:      {} total ({} backed up, {} no backup, {} waiting)\n",
        st.folder_count, st.backed_up_count, st.no_backup_count, st.waiting_count
    ));
    match &st.last_sync {
        Some(ts) => out.push_str(&format!(
            "Last sync:    {} ({} ok, {} failed)\n",
            ts, st.last_ok, st.last_fail
        )),
        None => out.push_str("Last sync:    never\n"),
    }
    out.push_str(&format!(
        "Schedule:     every {} min ({})\n",
        st.sync_interval_minutes,
        if st.task_registered {
            "registered"
        } else {
            "not registered"
        }
    ));
    out.push_str(&format!(
        "Right-click:  {}\n",
        if st.right_click_enabled {
            "enabled"
        } else {
            "disabled"
        }
    ));
    out.push_str(&format!("Max versions: {}\n", st.max_versions));

    if !st.missing_source_folders.is_empty() {
        out.push_str(&format!(
            "Missing source folders ({}):\n",
            st.missing_source_count
        ));
        for m in &st.missing_source_folders {
            out.push_str(&format!("  - {} — {}\n", m.name, m.path));
        }
    }

    if !st.waiting_folders.is_empty() {
        out.push_str("Waiting (not backed up — cloud drive is locking the backup):\n");
        for w in &st.waiting_folders {
            let overdue_tag = if w.overdue { ", overdue >=24h" } else { "" };
            out.push_str(&format!(
                "  - {} ({}{}) — {}\n",
                w.name,
                format_duration(w.waiting_secs),
                overdue_tag,
                w.path
            ));
        }
    }

    write_stdout(&out);
    EXIT_OK
}

fn cmd_list(json: bool, quiet: bool) -> i32 {
    let report = match ops::try_list_report() {
        Ok(r) => r,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };

    if json {
        emit_json(&report);
        return EXIT_OK;
    }

    if report.folders.is_empty() {
        if !quiet {
            write_stdout("No folders configured.\n");
        }
        return EXIT_OK;
    }

    let mut out = String::new();
    if !quiet {
        out.push_str(&format!(
            "{} total ({} backed up, {} no backup, {} waiting):\n",
            report.folder_count,
            report.backed_up_count,
            report.no_backup_count,
            report.waiting_count
        ));
    }
    for f in &report.folders {
        let ar = if f.auto_restore { "on" } else { "off" };
        let game = if f.is_game { "  game" } else { "" };
        if f.waiting_for_move {
            let wait = format_duration(f.waiting_secs.unwrap_or(0));
            out.push_str(&format!(
                "  {}  [WAITING {} — not backed up, cloud drive is locking the backup]  auto-restore:{}{}\n    {}\n",
                f.name, wait, ar, game, f.path
            ));
        } else {
            let backup_info = if f.has_backup == Some(true) {
                let age = f
                    .backup_age_secs
                    .map(|s| format!("{} ago", format_duration(s)))
                    .unwrap_or_else(|| "unknown age".into());
                let vc = f.version_count.unwrap_or(0);
                format!(
                    "{}, {}, {} {}",
                    format_bytes(f.backup_size_bytes.unwrap_or(0)),
                    age,
                    vc,
                    if vc == 1 { "version" } else { "versions" }
                )
            } else {
                "no backup".into()
            };
            let src = match f.source_exists {
                Some(true) => "source OK",
                Some(false) => "source MISSING",
                None => "source unchecked",
            };
            out.push_str(&format!(
                "  {}  [{} | {}]  auto-restore:{}{}\n    {}\n",
                f.name, backup_info, src, ar, game, f.path
            ));
        }
    }

    write_stdout(&out);
    EXIT_OK
}

fn cmd_versions(target: &str, json: bool) -> i32 {
    match ops::list_versions(target) {
        Ok((source, versions)) => {
            let name = ops::leaf_name(&source);
            if json {
                emit_json(&JsonVersions {
                    name,
                    path: source,
                    count: versions.len(),
                    versions,
                });
            } else if versions.is_empty() {
                write_stdout(&format!("No saved versions for '{}' ({}).\n", name, source));
            } else {
                let mut out = format!("Versions for {} ({}):\n", name, source);
                for v in &versions {
                    out.push_str(&format!(
                        "  {}  {}  {}\n",
                        v.id,
                        v.display,
                        format_bytes(v.size_bytes)
                    ));
                }
                write_stdout(&out);
            }
            EXIT_OK
        }
        Err(msg) => emit_error(&msg, EXIT_ERR, json),
    }
}

fn cmd_log(tail: usize, json: bool, quiet: bool) -> i32 {
    let lines = ops::read_log(tail);
    if json {
        emit_json(&JsonLog {
            tail,
            count: lines.len(),
            lines,
        });
        return EXIT_OK;
    }
    if lines.is_empty() {
        if !quiet {
            write_stdout("No log entries yet.\n");
        }
        return EXIT_OK;
    }
    let mut out = String::new();
    for line in &lines {
        out.push_str(line);
        out.push('\n');
    }
    write_stdout(&out);
    EXIT_OK
}

fn cmd_config_show(json: bool) -> i32 {
    let cfg = match ops::try_get_config() {
        Ok(c) => c,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };
    if json {
        emit_json(&cfg);
        return EXIT_OK;
    }
    let exclusions = if cfg.excluded_names.is_empty() {
        "(none)".to_string()
    } else {
        cfg.excluded_names.join(", ")
    };
    let mut out = String::new();
    out.push_str(&format!("Sync interval: {} min\n", cfg.sync_interval_minutes));
    out.push_str(&format!("Max versions:  {}\n", cfg.max_versions));
    out.push_str(&format!("Exclusions:    {}\n", exclusions));
    out.push_str(&format!("Folders:       {}\n", cfg.folder_count));
    out.push_str(&format!(
        "Right-click:   {}\n",
        if cfg.right_click_enabled {
            "enabled"
        } else {
            "disabled"
        }
    ));
    write_stdout(&out);
    EXIT_OK
}

fn cmd_scan(json: bool) -> i32 {
    let found = match ops::try_scan_games() {
        Ok(f) => f,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };
    if json {
        emit_json(&JsonScan {
            count: found.len(),
            found,
        });
        return EXIT_OK;
    }
    if found.is_empty() {
        write_stdout("No new game save locations found.\n");
        return EXIT_OK;
    }
    let mut out = format!(
        "Found {} game save {}:\n",
        found.len(),
        if found.len() == 1 { "location" } else { "locations" }
    );
    for f in &found {
        out.push_str(&format!("  {}  [{}]\n    {}\n", f.name, f.reason, f.protect_path));
    }
    write_stdout(&out);
    EXIT_OK
}

fn cmd_add(raw_path: &str, sync_now: bool, auto_restore: bool, json: bool, quiet: bool) -> i32 {
    let progress = if sync_now {
        Some(ProgressPrinter::start(quiet, json))
    } else {
        None
    };
    let res = ops::add_folder(raw_path, auto_restore, false, sync_now);
    drop(progress);

    let res = match res {
        Ok(r) => r,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };

    if res.already_tracked {
        if json {
            emit_json(&JsonAdd {
                path: res.path,
                name: res.name,
                already_tracked: true,
                auto_restore: res.auto_restore,
                synced: false,
                sync_ok: None,
                message: res.message,
                error: None,
                exit_code: EXIT_OK,
            });
        } else {
            write_stdout(&format!("{}\n", res.message));
        }
        return EXIT_OK;
    }

    if !sync_now {
        if json {
            emit_json(&JsonAdd {
                path: res.path,
                name: res.name,
                already_tracked: false,
                auto_restore: res.auto_restore,
                synced: false,
                sync_ok: None,
                message: res.message,
                error: None,
                exit_code: EXIT_OK,
            });
        } else {
            write_stdout(&format!(
                "Added '{}' ({}) — not backed up yet (--no-sync).\n",
                res.name, res.path
            ));
        }
        return EXIT_OK;
    }

    if res.sync_ok {
        if json {
            emit_json(&JsonAdd {
                path: res.path,
                name: res.name,
                already_tracked: false,
                auto_restore: res.auto_restore,
                synced: true,
                sync_ok: Some(true),
                message: res.message,
                error: None,
                exit_code: EXIT_OK,
            });
        } else {
            write_stdout(&format!("Added and backed up '{}' ({}).\n", res.name, res.path));
        }
        EXIT_OK
    } else {
        let err_text = format!(
            "Added '{}' ({}) to the list, but it is NOT backed up yet: {}",
            res.name, res.path, res.message
        );
        if json {
            emit_json(&JsonAdd {
                path: res.path,
                name: res.name,
                already_tracked: false,
                auto_restore: res.auto_restore,
                synced: false,
                sync_ok: Some(false),
                message: res.message,
                error: Some(err_text),
                exit_code: EXIT_ERR,
            });
        } else {
            write_stderr_line(&err_text);
        }
        EXIT_ERR
    }
}

fn cmd_remove(target: &str, delete_backup: bool, yes: bool, json: bool) -> i32 {
    let resolved_target = if delete_backup {
        // Resolve the target FIRST: unreadable list, unknown target, or ambiguous
        // leaf name all exit 1 before asking, and the prompt shows the exact full path.
        let (full_path, _name) = match ops::resolve_folder_path(target) {
            Ok(v) => v,
            Err(msg) => return emit_error(&msg, EXIT_ERR, json),
        };
        if let Err(code) = require_confirmation(
            &format!("Remove '{}' and permanently delete its backup files?", full_path),
            "delete backup files",
            yes,
            json,
        ) {
            return code;
        }
        full_path
    } else {
        target.to_string()
    };

    let res = match ops::remove_folder(&resolved_target, delete_backup) {
        Ok(r) => r,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };

    if json {
        emit_json(&JsonRemove {
            path: res.path,
            name: res.name,
            had_backup: res.had_backup,
            backup_deleted: res.backup_deleted,
            message: res.message,
            exit_code: EXIT_OK,
        });
    } else {
        write_stdout(&format!("{}\n", res.message));
    }
    EXIT_OK
}

fn cmd_sync(target: Option<&str>, force: bool, json: bool, quiet: bool) -> i32 {
    let progress = ProgressPrinter::start(quiet, json);
    let report = ops::sync(target, force);
    drop(progress);

    let report = match report {
        Ok(r) => r,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };

    if report.aborted
        && report.results.len() == 1
        && report.results[0].name == "junction-config.json"
    {
        return emit_error(&report.results[0].message, EXIT_ERR, json);
    }

    let exit_code = if !report.aborted && report.fail_count == 0 && report.skipped_count == 0 {
        EXIT_OK
    } else {
        EXIT_ERR
    };

    if json {
        emit_json(&JsonSync {
            results: report.results,
            ok_count: report.ok_count,
            restored_count: report.restored_count,
            skipped_count: report.skipped_count,
            fail_count: report.fail_count,
            aborted: report.aborted,
            exit_code,
        });
        return exit_code;
    }

    if report.results.is_empty() {
        write_stdout("No folders configured.\n");
        return exit_code;
    }

    let mut out = String::new();
    for r in &report.results {
        let tag = match r.outcome.as_str() {
            "ok" => "[OK]      ",
            "restored" => "[RESTORED]",
            "skipped" => "[SKIPPED] ",
            _ => "[FAILED]  ",
        };
        let detail = if r.message.is_empty() {
            String::new()
        } else {
            format!(" — {}", r.message)
        };
        out.push_str(&format!("  {} {}{} ({})\n", tag, r.name, detail, r.path));
    }
    if report.aborted {
        out.push_str(&format!(
            "Sync aborted: {} ok, {} restored, {} skipped, {} failed.\n",
            report.ok_count, report.restored_count, report.skipped_count, report.fail_count
        ));
    } else {
        out.push_str(&format!(
            "Sync finished: {} ok, {} restored, {} skipped, {} failed.\n",
            report.ok_count, report.restored_count, report.skipped_count, report.fail_count
        ));
    }
    write_stdout(&out);
    exit_code
}

fn cmd_repair(target: &str, new_path: &str, json: bool) -> i32 {
    let res = match ops::repair_folder(target, new_path) {
        Ok(r) => r,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };
    let name = ops::leaf_name(&res.new_path);
    if json {
        emit_json(&JsonRepair {
            name,
            old_path: res.old_path,
            new_path: res.new_path,
            exit_code: EXIT_OK,
        });
    } else {
        write_stdout(&format!(
            "Repaired '{}': {} -> {}\n",
            name, res.old_path, res.new_path
        ));
    }
    EXIT_OK
}

fn cmd_scan_add(yes: bool, json: bool, quiet: bool) -> i32 {
    let found = match ops::try_scan_games() {
        Ok(f) => f,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };

    if found.is_empty() {
        if json {
            emit_json(&JsonScanAdd {
                count: 0,
                found: vec![],
                results: vec![],
                added_count: 0,
                fail_count: 0,
                exit_code: EXIT_OK,
            });
        } else {
            write_stdout("No new game save locations found.\n");
        }
        return EXIT_OK;
    }

    // Section 6: show the found list first before asking.
    if !json {
        let mut preview = format!(
            "Found {} game save {}:\n",
            found.len(),
            if found.len() == 1 { "location" } else { "locations" }
        );
        for f in &found {
            preview.push_str(&format!(
                "  {}  [{}]\n    {}\n",
                f.name, f.reason, f.protect_path
            ));
        }
        write_stdout(&preview);
    }

    if let Err(code) = require_confirmation(
        &format!(
            "Add and back up {} game save {}?",
            found.len(),
            if found.len() == 1 { "folder" } else { "folders" }
        ),
        "add scanned game save folders",
        yes,
        json,
    ) {
        return code;
    }

    let progress = ProgressPrinter::start(quiet, json);
    let mut results = Vec::with_capacity(found.len());
    let mut added_count = 0usize;
    let mut fail_count = 0usize;

    for f in &found {
        match ops::add_folder(&f.protect_path, true, true, true) {
            Ok(r) if r.sync_ok => {
                added_count += 1;
                results.push(JsonScanAddItem {
                    name: r.name,
                    path: r.path,
                    added: true,
                    backed_up: r.synced || r.already_tracked,
                    message: r.message,
                });
            }
            Ok(r) => {
                fail_count += 1;
                results.push(JsonScanAddItem {
                    name: r.name,
                    path: r.path,
                    added: true,
                    backed_up: false,
                    message: format!("added to list, NOT backed up yet: {}", r.message),
                });
            }
            Err(err) => {
                fail_count += 1;
                results.push(JsonScanAddItem {
                    name: f.name.clone(),
                    path: f.protect_path.clone(),
                    added: false,
                    backed_up: false,
                    message: err,
                });
            }
        }
    }
    drop(progress);

    let exit_code = if fail_count == 0 { EXIT_OK } else { EXIT_ERR };
    if json {
        emit_json(&JsonScanAdd {
            count: found.len(),
            found,
            results,
            added_count,
            fail_count,
            exit_code,
        });
    } else {
        let mut out = String::new();
        for item in &results {
            let tag = if item.backed_up { "[OK]    " } else { "[FAILED]" };
            out.push_str(&format!(
                "  {} {} — {} ({})\n",
                tag, item.name, item.message, item.path
            ));
        }
        out.push_str(&format!(
            "Scan add finished: {} backed up, {} failed.\n",
            added_count, fail_count
        ));
        write_stdout(&out);
    }
    exit_code
}

fn cmd_config_set_interval(minutes: i32, json: bool) -> i32 {
    match ops::set_interval(minutes, true) {
        Ok((m, true)) => {
            if json {
                emit_json(&JsonSetInterval {
                    setting: "interval",
                    sync_interval_minutes: m,
                    task_registered: true,
                    exit_code: EXIT_OK,
                });
            } else {
                write_stdout(&format!("Sync interval set to {} minute(s).\n", m));
            }
            EXIT_OK
        }
        Ok((_, false)) => emit_error(
            "Failed to register the scheduled task — interval NOT applied.",
            EXIT_ERR,
            json,
        ),
        Err(msg) => emit_error(&msg, EXIT_ERR, json),
    }
}

fn cmd_config_set_max_versions(n: i32, json: bool) -> i32 {
    match ops::set_max_versions(n) {
        Ok(val) => {
            if json {
                emit_json(&JsonSetMaxVersions {
                    setting: "max_versions",
                    max_versions: val,
                    exit_code: EXIT_OK,
                });
            } else {
                write_stdout(&format!("Max versions set to {}.\n", val));
            }
            EXIT_OK
        }
        Err(msg) => emit_error(&msg, EXIT_ERR, json),
    }
}

fn cmd_config_set_exclusions(names: Vec<String>, json: bool) -> i32 {
    match ops::set_exclusions(names) {
        Ok(cleaned) => {
            if json {
                emit_json(&JsonSetExclusions {
                    setting: "exclusions",
                    excluded_names: cleaned,
                    exit_code: EXIT_OK,
                });
            } else {
                let display = if cleaned.is_empty() {
                    "(none)".to_string()
                } else {
                    cleaned.join(", ")
                };
                write_stdout(&format!("Exclusions set to: {}.\n", display));
            }
            EXIT_OK
        }
        Err(msg) => emit_error(&msg, EXIT_ERR, json),
    }
}

fn cmd_config_set_auto_restore(target: &str, enabled: bool, json: bool) -> i32 {
    match ops::set_auto_restore(target, enabled) {
        Ok((path, val)) => {
            let name = ops::leaf_name(&path);
            if json {
                emit_json(&JsonSetAutoRestore {
                    setting: "auto_restore",
                    name,
                    path,
                    auto_restore: val,
                    exit_code: EXIT_OK,
                });
            } else {
                write_stdout(&format!(
                    "Auto-restore for '{}' set to {}.\n",
                    name,
                    if val { "on" } else { "off" }
                ));
            }
            EXIT_OK
        }
        Err(msg) => emit_error(&msg, EXIT_ERR, json),
    }
}

fn cmd_config_export(file: &str, json: bool) -> i32 {
    match ops::export_config(Path::new(file)) {
        Ok(count) => {
            if json {
                emit_json(&JsonConfigFile {
                    file: file.to_string(),
                    folder_count: count,
                    exit_code: EXIT_OK,
                });
            } else {
                write_stdout(&format!("Exported {} folder(s) to {}.\n", count, file));
            }
            EXIT_OK
        }
        Err(msg) => emit_error(&msg, EXIT_ERR, json),
    }
}

fn cmd_config_import(file: &str, yes: bool, json: bool) -> i32 {
    if let Err(code) = require_confirmation(
        &format!("Replace current folder list with '{}'?", file),
        "import configuration",
        yes,
        json,
    ) {
        return code;
    }
    match ops::import_config(Path::new(file)) {
        Ok(count) => {
            if json {
                emit_json(&JsonConfigFile {
                    file: file.to_string(),
                    folder_count: count,
                    exit_code: EXIT_OK,
                });
            } else {
                write_stdout(&format!("Imported {} folder(s) from {}.\n", count, file));
            }
            EXIT_OK
        }
        Err(msg) => emit_error(&msg, EXIT_ERR, json),
    }
}

/// Ask for confirmation before overwriting one or more non-empty destination
/// folders during `restore` or `versions restore`. Lists every non-empty folder
/// with its full path and explains honestly that files not in the backup will be
/// permanently lost. Exits 2 without touching anything when `--yes` is missing
/// in `--json` mode or without an interactive terminal.
fn confirm_restore_overwrite(non_empty: &[String], yes: bool, json: bool) -> Result<(), i32> {
    if non_empty.is_empty() || yes {
        return Ok(());
    }
    let folder_list = non_empty
        .iter()
        .map(|p| format!("  {}", p))
        .collect::<Vec<_>>()
        .join("\n");
    let warning = format!(
        "Restore replaces the entire folder — any files not in the backup will be permanently lost:\n{}",
        folder_list
    );
    if json || !is_stdin_tty() {
        return Err(emit_error(
            &format!("{}\nRe-run with --yes to confirm.", warning),
            EXIT_USAGE,
            json,
        ));
    }
    write_stderr_line(&warning);
    write_stderr_raw("Continue? [y/N]: ");
    let mut line = String::new();
    let read_ok = std::io::stdin().lock().read_line(&mut line).is_ok();
    let ans = line.trim().to_ascii_lowercase();
    if read_ok && (ans == "y" || ans == "yes") {
        Ok(())
    } else {
        write_stderr_line("Cancelled — nothing changed.");
        Err(EXIT_ERR)
    }
}

fn cmd_restore(target: Option<&str>, all: bool, yes: bool, json: bool, quiet: bool) -> i32 {
    let targets = match ops::resolve_restore_targets(target, all) {
        Ok(t) => t,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };

    let non_empty = ops::non_empty_destinations(&targets);
    if let Err(code) = confirm_restore_overwrite(&non_empty, yes, json) {
        return code;
    }

    let show_progress = !quiet && !json;
    let is_tty = show_progress && is_stderr_tty();
    let mut last_progress_len = 0usize;
    let report = ops::restore_targets_with_progress(&targets, |i, total, leaf| {
        if show_progress {
            let line = format!("Restoring {}/{}: {}...", i + 1, total, leaf);
            if is_tty {
                let pad = last_progress_len.saturating_sub(line.len());
                write_stderr_raw(&format!("\r{}{}", line, " ".repeat(pad)));
                last_progress_len = line.len();
            } else {
                write_stderr_line(&line);
            }
        }
    });
    if is_tty && last_progress_len > 0 {
        write_stderr_raw(&format!("\r{}\r", " ".repeat(last_progress_len)));
    }

    let skipped_count = report.precheck_skipped.len();
    let exit_code = if !report.aborted
        && skipped_count == 0
        && report.fail_count == 0
        && report.ok_count == targets.len()
    {
        EXIT_OK
    } else {
        EXIT_ERR
    };

    if json {
        emit_json(&JsonRestore {
            aborted: report.aborted,
            precheck_skipped: report.precheck_skipped,
            results: report.results,
            ok_count: report.ok_count,
            skipped_count,
            fail_count: report.fail_count,
            exit_code,
        });
        return exit_code;
    }

    let mut out = String::new();
    for s in &report.precheck_skipped {
        out.push_str(&format!(
            "  [SKIPPED]  {} — {} ({})\n",
            s.name, s.reason, s.path
        ));
    }
    for r in &report.results {
        if r.ok {
            let detail = if r.message.is_empty() {
                String::new()
            } else {
                format!(" — {}", r.message)
            };
            out.push_str(&format!("  [OK]       {}{} ({})\n", r.name, detail, r.path));
        } else {
            let detail = if r.message.is_empty() {
                "restore failed".to_string()
            } else {
                r.message.clone()
            };
            out.push_str(&format!(
                "  [FAILED]   {} — {} ({})\n",
                r.name, detail, r.path
            ));
        }
    }
    if report.aborted {
        out.push_str(&format!(
            "Restore aborted: {} restored, {} skipped, {} failed.\n",
            report.ok_count, skipped_count, report.fail_count
        ));
    } else {
        out.push_str(&format!(
            "Restore finished: {} restored, {} skipped, {} failed.\n",
            report.ok_count, skipped_count, report.fail_count
        ));
    }
    write_stdout(&out);
    exit_code
}

fn cmd_versions_restore(target: &str, version_id: &str, yes: bool, json: bool) -> i32 {
    // Validate list readability, target resolution, waiting state, and exact version ID
    // BEFORE asking for overwrite confirmation.
    let (source, versions) = match ops::list_versions(target) {
        Ok(v) => v,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };
    let name = ops::leaf_name(&source);
    if versions.is_empty() {
        return emit_error(
            &format!("No versions saved for '{}' yet.", name),
            EXIT_ERR,
            json,
        );
    }
    let needle = version_id.trim();
    if !versions.iter().any(|v| v.id == needle) {
        let available: Vec<&str> = versions.iter().map(|v| v.id.as_str()).collect();
        return emit_error(
            &format!(
                "Version '{}' not found for '{}'. Available: {}",
                version_id,
                name,
                available.join(", ")
            ),
            EXIT_ERR,
            json,
        );
    }

    let non_empty = ops::non_empty_destinations(std::slice::from_ref(&source));
    if let Err(code) = confirm_restore_overwrite(&non_empty, yes, json) {
        return code;
    }

    match ops::restore_version(&source, needle) {
        Ok(message) => {
            if json {
                emit_json(&JsonVersionRestore {
                    name,
                    path: source,
                    version_id: needle.to_string(),
                    message,
                    exit_code: EXIT_OK,
                });
            } else {
                write_stdout(&format!("{} ({})\n", message, source));
            }
            EXIT_OK
        }
        Err(msg) => emit_error(&msg, EXIT_ERR, json),
    }
}

fn prompt_default_yes(prompt: &str) -> Result<bool, i32> {
    write_stderr_raw(&format!("{} [Y/n]: ", prompt));
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) | Err(_) => {
            write_stderr_line("Cancelled — nothing changed.");
            Err(EXIT_ERR)
        }
        Ok(_) => {
            let ans = line.trim().to_ascii_lowercase();
            Ok(ans.is_empty() || ans == "y" || ans == "yes")
        }
    }
}

fn confirm_switch_home(
    old_home: &Path,
    new_home: &Path,
    yes: bool,
    json: bool,
) -> Result<(), i32> {
    if yes {
        return Ok(());
    }
    let warning = format!(
        "This PC is already set up with another home:\n  Current home: {}\n  New home:     {}\nYour old backups will stay in the previous home, but they will no longer be updated.",
        old_home.display(),
        new_home.display()
    );
    if json || !is_stdin_tty() {
        return Err(emit_error(
            &format!("{}\nRe-run with --yes to switch homes.", warning),
            EXIT_USAGE,
            json,
        ));
    }
    write_stderr_line(&warning);
    write_stderr_raw("Switch to the new home? [y/N]: ");
    let mut line = String::new();
    let read_ok = std::io::stdin().lock().read_line(&mut line).is_ok();
    let ans = line.trim().to_ascii_lowercase();
    if read_ok && (ans == "y" || ans == "yes") {
        Ok(())
    } else {
        write_stderr_line("Cancelled — nothing changed.");
        Err(EXIT_ERR)
    }
}

fn cmd_init(
    folder: &str,
    direct: bool,
    no_schedule: bool,
    no_rightclick: bool,
    yes: bool,
    json: bool,
) -> i32 {
    let mut plan = match ops::plan_init(Path::new(folder), direct) {
        Ok(p) => p,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };

    let mut use_direct = direct;
    let mut register_schedule = !no_schedule;
    let mut enable_right_click = !no_rightclick;

    if plan.reconnected {
        if let Some(ref old_home) = plan.switching_from {
            if let Err(code) = confirm_switch_home(old_home, &plan.target_home, yes, json) {
                return code;
            }
        }
    } else if json || !is_stdin_tty() {
        if let Some(ref old_home) = plan.switching_from {
            if let Err(code) = confirm_switch_home(old_home, &plan.target_home, yes, json) {
                return code;
            }
        }
        let any_unanswered = !yes && (!direct || !no_schedule || !no_rightclick);
        if any_unanswered {
            return emit_error(
                &format!(
                    "Confirmation required to initialize a new home at '{}'. Re-run with --yes to confirm.",
                    plan.target_home.display()
                ),
                EXIT_USAGE,
                json,
            );
        }
    } else {
        if !direct && !yes {
            match prompt_default_yes(&format!(
                "Create a dedicated 'LRGEX-Restore' subfolder inside '{}'?",
                plan.picked.display()
            )) {
                Ok(use_sub) => {
                    if !use_sub {
                        use_direct = true;
                        plan = match ops::plan_init(Path::new(folder), true) {
                            Ok(p) => p,
                            Err(msg) => return emit_error(&msg, EXIT_ERR, json),
                        };
                    }
                }
                Err(code) => return code,
            }
        }
        if let Some(ref old_home) = plan.switching_from {
            if let Err(code) = confirm_switch_home(old_home, &plan.target_home, yes, json) {
                return code;
            }
        }
        if !no_schedule && !yes {
            match prompt_default_yes("Register automatic background backup schedule?") {
                Ok(v) => register_schedule = v,
                Err(code) => return code,
            }
        }
        if !no_rightclick && !yes {
            match prompt_default_yes(
                "Add 'Add to LRGEX Restore' to the folder right-click menu?",
            ) {
                Ok(v) => enable_right_click = v,
                Err(code) => return code,
            }
        }
    }

    let opts = ops::InitOptions {
        direct: use_direct,
        detect_existing: true,
        register_schedule,
        enable_right_click,
        copy_exe: true,
        write_system_hooks: true,
    };

    match ops::init_home(Path::new(folder), &opts) {
        Ok(res) => {
            let exit_code = if res.list_unreadable {
                EXIT_ERR
            } else {
                EXIT_OK
            };
            let unread_error = if res.list_unreadable {
                Some(format!(
                    "Connected to '{}', but the folder list can't be read right now. Your backups are not deleted, and the schedule was not registered.",
                    res.home
                ))
            } else {
                None
            };
            let schedule_note = if !res.list_unreadable && !res.schedule_registered {
                Some("Opening the LRGEX Restore window turns the schedule on again.")
            } else {
                None
            };

            if json {
                emit_json(&JsonInit {
                    home: res.home,
                    exe_path: res.exe_path,
                    reconnected: res.reconnected,
                    switched_from: res.switched_from,
                    existing_folders: res.existing_folders,
                    list_unreadable: res.list_unreadable,
                    exe_updated: res.exe_updated,
                    schedule_registered: res.schedule_registered,
                    schedule_note,
                    right_click_enabled: res.right_click_enabled,
                    error: unread_error,
                    exit_code,
                });
                return exit_code;
            }

            let mut out = String::new();
            if res.list_unreadable {
                out.push_str(&format!("Connected to existing home: {}\n", res.home));
            } else if res.reconnected {
                let count = res.existing_folders.unwrap_or(0);
                out.push_str(&format!(
                    "Reconnected to existing home: {} ({} folder(s))\n",
                    res.home, count
                ));
            } else {
                out.push_str(&format!("Initialized new home: {}\n", res.home));
            }
            if let Some(ref old) = res.switched_from {
                out.push_str(&format!(
                    "Switched from: {} (old backups remain there, no longer updated)\n",
                    old
                ));
            }
            if res.list_unreadable {
                out.push_str("Folder list: unreadable (not read yet — schedule not registered)\n");
            }
            out.push_str(&format!(
                "Executable: {} ({})\n",
                if res.exe_updated {
                    "updated"
                } else {
                    "kept existing"
                },
                res.exe_path
            ));
            out.push_str(&format!(
                "Schedule: {}\n",
                if res.list_unreadable {
                    "not registered (folder list unreadable)"
                } else if res.schedule_registered {
                    "registered"
                } else {
                    "skipped (note: opening the LRGEX Restore window turns the schedule on again)"
                }
            ));
            out.push_str(&format!(
                "Right-click menu: {}\n",
                if res.right_click_enabled {
                    "enabled"
                } else {
                    "skipped"
                }
            ));
            write_stdout(&out);
            if let Some(ref err) = unread_error {
                write_stderr_line(err);
            }
            exit_code
        }
        Err(msg) => emit_error(&msg, EXIT_ERR, json),
    }
}

// ==================== FORMATTERS ====================

fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{}s", secs)
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m == 0 {
            format!("{}h", h)
        } else {
            format!("{}h {}m", h, m)
        }
    } else {
        let d = secs / 86_400;
        let h = (secs % 86_400) / 3600;
        if h == 0 {
            format!("{}d", d)
        } else {
            format!("{}d {}h", d, h)
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1_048_576 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1_073_741_824 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else {
        format!("{:.2} GB", bytes as f64 / 1_073_741_824.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn test_is_cli_invocation_preserves_gui_and_legacy_flags() {
        // No args -> GUI
        assert!(!is_cli_invocation(&s(&["LRGEXRestore.exe"])));
        // Exact 1.7.5 legacy flags -> NOT CLI
        assert!(!is_cli_invocation(&s(&["LRGEXRestore.exe", "-sync"])));
        assert!(!is_cli_invocation(&s(&["LRGEXRestore.exe", "-autorestore"])));
        assert!(!is_cli_invocation(&s(&[
            "LRGEXRestore.exe",
            "-link",
            r"C:\Games\Saves",
        ])));
        // Known CLI commands -> CLI
        assert!(is_cli_invocation(&s(&["LRGEXRestore.exe", "status"])));
        assert!(is_cli_invocation(&s(&["LRGEXRestore.exe", "--help"])));
        assert!(is_cli_invocation(&s(&["LRGEXRestore.exe", "-V"])));
        assert!(is_cli_invocation(&s(&["LRGEXRestore.exe", "--json", "list"])));
        // Unknown command -> CLI (must exit 2, never open GUI)
        assert!(is_cli_invocation(&s(&["LRGEXRestore.exe", "unknown"])));
        assert!(is_cli_invocation(&s(&["LRGEXRestore.exe", "--bogus"])));
    }
}
