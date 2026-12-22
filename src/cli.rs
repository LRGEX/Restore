//! Command-line frontend for LRGEX Restore (Step 4: read-only commands).
//!
//! Pure CLI layer: parses arguments, resolves the home directory without creating
//! files when uninitialized, calls `crate::ops`, and formats stdout/stderr.
//! Zero business logic lives here.

use serde::Serialize;
use std::io::Write;

use crate::config;
use crate::ops;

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

/// Write a UTF-8 line to stderr, ignoring broken/closed pipe errors (never panics).
pub fn write_stderr_line(s: &str) {
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(s.as_bytes());
    let _ = err.write_all(b"\n");
    let _ = err.flush();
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
    // First scan for global flags (`--json`, `--quiet`/`-q`, `--help`/`-h`, `--version`/`-V`)
    // before any `--` separator so `--json` works in any position — including error output.
    let mut json = false;
    let mut quiet = false;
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
        "versions" => {
            let mut pos = Vec::new();
            let mut dd = false;
            for &t in rest {
                if !dd && t == "--" {
                    dd = true;
                    continue;
                }
                if !dd && t.starts_with('-') {
                    return emit_error(
                        &format!("Unknown option '{}' for 'versions'. Usage: lr versions <target> [--json]", t),
                        EXIT_USAGE,
                        json,
                    );
                }
                pos.push(t);
            }
            if pos.len() != 1 {
                return emit_error("Usage: lr versions <target> [--json]", EXIT_USAGE, json);
            }
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_versions(pos[0], json)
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
        "config" => {
            if rest.len() != 1 || rest[0] != "show" {
                return emit_error("Usage: lr config show [--json]", EXIT_USAGE, json);
            }
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_config_show(json)
        }
        "scan" => {
            if let Some(&bad) = rest.first() {
                return emit_error(
                    &format!("Unexpected argument '{}' for 'scan'. Usage: lr scan [--json]", bad),
                    EXIT_USAGE,
                    json,
                );
            }
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_scan(json)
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
            name: "versions",
            usage: "lr versions <target> [--json]",
            summary: "List saved snapshot versions for a configured folder",
        },
        JsonHelpCommand {
            name: "log",
            usage: "lr log [--tail N] [--json]",
            summary: "Show the last N lines of sync.log (default 30)",
        },
        JsonHelpCommand {
            name: "config",
            usage: "lr config show [--json]",
            summary: "Show current configuration settings",
        },
        JsonHelpCommand {
            name: "scan",
            usage: "lr scan [--json]",
            summary: "Scan the PC for unprotected game save folders (read-only)",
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
        "--quiet, -q   Suppress non-essential output",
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
