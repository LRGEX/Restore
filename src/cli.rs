//! Command-line frontend for LRGEX Restore (Steps 4, 5a, 5b, 6: read, change, restore, init).
//!
//! Pure CLI layer: parses arguments, handles confirmations and live stderr
//! progress, resolves the home directory without creating files when
//! uninitialized, calls `crate::ops`, and formats stdout/stderr.
//! Zero business logic lives here.

use serde::Serialize;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::cmdline;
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
/// - No arguments -> `false` (GUI). `lr` alone shows the help page instead (`main.rs`).
/// - Pure 1.7.5 legacy flags (`-sync`, `-autorestore`, `-link <path>`) -> `false`.
/// - Anything else (known CLI commands, `--help`, `--version`, or unknown args) -> `true`
///   so unknown commands exit `2` instead of opening the GUI.
pub fn is_cli_invocation(args: &[String]) -> bool {
    if args.len() <= 1 {
        return false;
    }
    // Windows toast notification click invokes `"LRGEXRestore.exe" "lrgex-restore:open"`.
    if args.len() == 2 && args[1].to_ascii_lowercase().starts_with("lrgex-restore:") {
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
                                    ops::format_bytes(st.bytes_done),
                                    ops::format_bytes(st.bytes_total)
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
struct JsonHelpOption {
    flag: &'static str,
    description: &'static str,
}

#[derive(Serialize)]
struct JsonHelpExitCode {
    code: i32,
    meaning: &'static str,
}

#[derive(Serialize)]
struct JsonHelpFirstStep {
    command: &'static str,
    summary: &'static str,
}

#[derive(Serialize)]
struct JsonHelpCommand {
    name: &'static str,
    group: &'static str,
    usage: &'static str,
    summary: &'static str,
    description: &'static str,
    options: Vec<JsonHelpOption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    good_to_know: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_help: Option<&'static str>,
    examples: Vec<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    subcommands: Vec<JsonHelpCommand>,
}

#[derive(Serialize)]
struct JsonHelp {
    description: &'static str,
    backup_folder_note: &'static str,
    usage: &'static str,
    first_steps: Vec<JsonHelpFirstStep>,
    commands: Vec<JsonHelpCommand>,
    options: Vec<String>,
    examples: Vec<&'static str>,
    exit_codes: Vec<JsonHelpExitCode>,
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
    /// Found, but not sure enough to add without a choice.
    not_added_count: usize,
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
    total_kept_files: usize,
    exit_code: i32,
}

#[derive(Serialize)]
struct JsonVersionRestore {
    name: String,
    path: String,
    version_id: String,
    message: String,
    kept_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    before_restore_id: Option<String>,
    exit_code: i32,
}

#[derive(Serialize)]
struct JsonVersionDelete {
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
    found_backup_folders: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    found_backup_note: Option<String>,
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

/// Resolve the active home AND connect this Windows through `config::connect_home`
/// before any mutating CLI command runs (e.g. `LRGEXRestore.exe sync`, `add`,
/// `restore` started directly inside a backup folder on an unconnected Windows).
/// If connecting fails, emits the error and touches nothing.
fn require_connected_home(json: bool) -> Result<(), i32> {
    require_home(json)?;
    match config::ensure_home_connected_for_command(&config::script_dir(), true) {
        Ok(()) => Ok(()),
        Err(config::CommandHomeError::WrongHome(err)) => Err(emit_error(&err, EXIT_USAGE, json)),
        Err(config::CommandHomeError::ConnectFailed(err)) => Err(emit_error(&err, EXIT_ERR, json)),
    }
}

// ==================== SINGLE-SOURCE HELP TABLE ====================

struct HelpOption {
    flag: &'static str,
    description: &'static str,
}

struct HelpSpec {
    name: &'static str,
    group: &'static str,
    short_usage: &'static str,
    usage: &'static str,
    summary: &'static str,
    description: &'static str,
    options: &'static [HelpOption],
    warning: Option<&'static str>,
    good_to_know: Option<&'static str>,
    uses_target: bool,
    examples: &'static [&'static str],
}

const APP_TAGLINE: &str =
    "LRGEX Restore - Back up your folders to a cloud drive and restore them later.";

const BACKUP_FOLDER_NOTE: &str =
    "Your backup folder is one folder (for example in OneDrive or Google Drive)\nthat holds the app, your backups, and your settings.";

const TARGET_HELP: &str =
    "<target> can be a folder name (like \"Saves\"), a relative path, or a full\npath. If two folders have the same name, both paths are shown so you can\nuse the full path instead. Always put paths in quotes.";

const HELP_GROUPS: &[&str] = &["Start", "Back up", "Restore", "Settings", "Information"];

const FIRST_STEPS: &[(&str, &str)] = &[
    (
        r#"lr init "D:\CloudDrive""#,
        "Set up or reconnect your backup folder",
    ),
    (
        r#"lr add "C:\Games\MyGame\Saves""#,
        "Protect a folder and back it up now",
    ),
    ("lr status", "Check your backup health"),
    (
        r#"lr restore "Saves""#,
        "Restore the latest backup if needed",
    ),
];

const GLOBAL_OPTIONS: &[HelpOption] = &[
    HelpOption {
        flag: "--json",
        description: "Print machine-readable JSON output only",
    },
    HelpOption {
        flag: "--yes, -y",
        description: "Answer yes to confirmation prompts (for scripts)",
    },
    HelpOption {
        flag: "--quiet, -q",
        description: "Hide progress lines",
    },
    HelpOption {
        flag: "--help, -h",
        description: "Show help for lr or for a specific command",
    },
    HelpOption {
        flag: "--version, -V",
        description: "Show the app version",
    },
];

const EXIT_CODES: &[(i32, &str)] = &[
    (0, "Success"),
    (
        1,
        "Command failed (or one or more folders failed to back up or restore)",
    ),
    (
        2,
        "Wrong command or options, or missing --yes without a terminal",
    ),
    (3, "Not set up yet (run 'lr init <folder>' first)"),
];

const HELP_COMMANDS: &[HelpSpec] = &[
    HelpSpec {
        name: "init",
        group: "Start",
        short_usage: "init <folder>",
        usage: "lr init <folder> [--direct] [--no-schedule] [--no-rightclick]",
        summary: "Set up or reconnect your backup folder",
        description: "Set up a new backup folder or reconnect an existing one (for example\nafter reinstalling Windows). If <folder> or <folder>\\LRGEX-Restore\nalready has backups or settings, lr reconnects to it instead of making\na second one.",
        options: &[
            HelpOption {
                flag: "--direct",
                description: "Put files directly in <folder> (no LRGEX-Restore folder)",
            },
            HelpOption {
                flag: "--no-schedule",
                description: "Skip automatic backups (opening the window turns it on)",
            },
            HelpOption {
                flag: "--no-rightclick",
                description: "Do not add 'Add to LRGEX Restore' to right-click menu",
            },
            HelpOption {
                flag: "--yes, -y",
                description: "Use defaults or confirm switching backup folders",
            },
        ],
        warning: Some(
            "If this PC already uses another backup folder, switching stops updating\nthe old one (your old backups stay there). Without a terminal or with\n--json, pass --yes to skip confirmation prompts.",
        ),
        good_to_know: None,
        uses_target: false,
        examples: &[
            r#"lr init "D:\CloudDrive""#,
            r#"lr init "D:\CloudDrive\LRGEX-Restore" --direct --yes"#,
            r#"lr init "D:\CloudDrive" --no-schedule --no-rightclick --yes"#,
        ],
    },
    HelpSpec {
        name: "add",
        group: "Back up",
        short_usage: "add <path>",
        usage: "lr add <path> [--no-sync] [--no-ar]",
        summary: "Protect a folder and back it up now",
        description: "Add a folder on this PC to your protected list and back it up right\naway. Auto-restore is turned on by default so the folder can be\nrestored automatically if it is missing or empty later.",
        options: &[
            HelpOption {
                flag: "--no-sync",
                description: "Add the folder to the list without backing it up now",
            },
            HelpOption {
                flag: "--no-ar",
                description: "Turn off auto-restore for this folder",
            },
        ],
        warning: None,
        good_to_know: None,
        uses_target: false,
        examples: &[
            r#"lr add "C:\Games\MyGame\Saves""#,
            r#"lr add "C:\Work\Notes" --no-sync --no-ar"#,
        ],
    },
    HelpSpec {
        name: "sync",
        group: "Back up",
        short_usage: "sync [target]",
        usage: "lr sync [target] [--force]",
        summary: "Back up all protected folders, or just one",
        description: "Back up every protected folder, or only the one you name. By default,\nfolders whose files have not changed since the last backup are skipped.",
        options: &[HelpOption {
            flag: "--force",
            description: "Back up even if nothing changed",
        }],
        warning: None,
        good_to_know: Some(
            "Plain 'lr sync' already backs up everything that changed, so --force is\nrarely needed. Your existing files on this PC are never overwritten or\ndeleted.\nWith --force, lr also backs up folders where nothing changed. Each\nforced backup takes one of your older version places, so running it many\ntimes in a row can replace older versions with copies of the same files.\nWhen all folders are backed up ('lr sync'), a missing or empty folder\nwith auto-restore on gets its files back from the backup, also with\n--force. 'lr sync <target> --force' (or 'lr sync --force' when\nauto-restore is off) saves an empty folder as empty, and the backup\nbefore it stays as an older version.",
        ),
        uses_target: true,
        examples: &["lr sync", r#"lr sync "Saves" --force"#],
    },
    HelpSpec {
        name: "scan",
        group: "Back up",
        short_usage: "scan [--add]",
        usage: "lr scan [--add]",
        summary: "Find game save folders on this PC",
        description: "Search common game save locations on this PC for folders that are not\nprotected yet, with the size of each one. Without --add, nothing is\nchanged.",
        options: &[
            HelpOption {
                flag: "--add",
                description: "Show what was found, ask to confirm, then add & back up",
            },
            HelpOption {
                flag: "--yes, -y",
                description: "Skip the confirmation prompt when used with --add",
            },
        ],
        warning: None,
        good_to_know: Some(
            "\"Maybe a game\" means that only one sign was found. --add leaves these\nout, add them with 'lr add <path>' if you want them. Saves inside a folder\nof a game store (Steam, Ubisoft, GOG Galaxy, Game Pass) are not shown,\nthe store keeps them.",
        ),
        uses_target: false,
        examples: &["lr scan", "lr scan --add --yes"],
    },
    HelpSpec {
        name: "remove",
        group: "Back up",
        short_usage: "remove <target>",
        usage: "lr remove <target> [--delete-backup]",
        summary: "Stop protecting a folder (local files stay)",
        description: "Remove a folder from your protected list. Your local files on this PC\nare never touched, and your backup files are kept unless you pass\n--delete-backup.",
        options: &[
            HelpOption {
                flag: "--delete-backup",
                description: "Permanently delete this folder's backup & saved versions",
            },
            HelpOption {
                flag: "--yes, -y",
                description: "Skip the confirmation prompt for --delete-backup",
            },
        ],
        warning: Some(
            "With --delete-backup, all backup files and saved versions for this\nfolder are permanently deleted from your backup folder. Passing --yes\nskips the confirmation prompt.",
        ),
        good_to_know: None,
        uses_target: true,
        examples: &[
            r#"lr remove "Saves""#,
            r#"lr remove "C:\Games\OldGame\Saves" --delete-backup --yes"#,
        ],
    },
    HelpSpec {
        name: "restore",
        group: "Restore",
        short_usage: "restore <target> | --all",
        usage: "lr restore <target> | --all",
        summary: "Restore the latest backup of one or all folders",
        description: "Restore the latest backup for one protected folder or for every\nprotected folder. Missing or empty folders are restored without asking.",
        options: &[
            HelpOption {
                flag: "--all",
                description: "Restore every protected folder (not used with <target>)",
            },
            HelpOption {
                flag: "--yes, -y",
                description: "Skip the overwrite prompt when a folder has files",
            },
        ],
        warning: Some(
            "Restoring overwrites files from the backup. New files on this PC stay in\nnormal folders, and replaced files are kept in Versions \"Before restore\".\nGame folders are replaced after keeping the current save. When a folder\nhas files, lr lists its full path and asks first; --yes skips this prompt.",
        ),
        good_to_know: None,
        uses_target: true,
        examples: &[r#"lr restore "Saves""#, "lr restore --all --yes"],
    },
    HelpSpec {
        name: "versions",
        group: "Restore",
        short_usage: "versions <target>",
        usage: "lr versions <target> | versions restore | versions delete",
        summary: "List older saved versions of a folder",
        description: "List older saved versions and any 'Before restore' copies kept for a\nfolder, restore one using its exact ID, or delete a 'Before restore'\nentry. Run 'lr help versions restore' or 'lr help versions delete'.",
        options: &[HelpOption {
            flag: "--yes, -y",
            description: "Skip the confirmation prompt for restore or delete",
        }],
        warning: Some(
            "'versions restore' replaces the folder after keeping replaced or removed\nfiles in 'Before restore'. 'versions delete' permanently deletes a\n'Before restore' entry. Passing --yes skips the confirmation prompt.",
        ),
        good_to_know: None,
        uses_target: true,
        examples: &[
            r#"lr versions "Saves""#,
            r#"lr versions restore "Saves" 20261222_143000"#,
            r#"lr versions delete "Saves" before_restore_20261224_150000 --yes"#,
        ],
    },
    HelpSpec {
        name: "repair",
        group: "Restore",
        short_usage: "repair <target> <new-path>",
        usage: "lr repair <target> <new-path>",
        summary: "Point a moved or missing folder to its new path",
        description: "Update a protected folder's path when you moved it to a new drive or\nlocation on this PC, and move its stored backup to match.",
        options: &[],
        warning: None,
        good_to_know: None,
        uses_target: true,
        examples: &[
            r#"lr repair "Saves" "D:\Games\MyGame\Saves""#,
            r#"lr repair "C:\Old\Notes" "D:\New\Notes""#,
        ],
    },
    HelpSpec {
        name: "config",
        group: "Settings",
        short_usage: "config <subcommand>",
        usage: "lr config <show|set|export|import>",
        summary: "View, change, export, or import settings",
        description: "View or change backup settings, or export and import your folder list.\nRun 'lr help config <subcommand>' (for example 'lr help config set\ninterval') for full details and examples.",
        options: &[HelpOption {
            flag: "--yes, -y",
            description: "Skip the confirmation prompt when running 'config import'",
        }],
        warning: Some(
            "'config import' replaces your current settings and folder list with\nthe imported file (your backup files stay untouched). Passing --yes\nskips the confirmation prompt.\nLowering max-versions permanently deletes the extra older versions of\neach folder at its next new backup.",
        ),
        good_to_know: None,
        uses_target: true,
        examples: &[
            "lr config show",
            "lr config set interval 60",
            "lr config set max-versions 5",
            r#"lr config set exclusions "cache,temp""#,
            r#"lr config set auto-restore "Saves" on"#,
            r#"lr config export "C:\Temp\backup-list.json""#,
            r#"lr config import "C:\Temp\backup-list.json" --yes"#,
        ],
    },
    HelpSpec {
        name: "status",
        group: "Information",
        short_usage: "status",
        usage: "lr status",
        summary: "Show backup health and summary",
        description: "Show overall backup health, your backup folder location, how many\nfolders are backed up, have no backup yet, or are waiting on a cloud\ndrive lock, and the last backup result.",
        options: &[],
        warning: None,
        good_to_know: None,
        uses_target: false,
        examples: &["lr status", "lr status --json"],
    },
    HelpSpec {
        name: "list",
        group: "Information",
        short_usage: "list",
        usage: "lr list",
        summary: "List all protected folders and backup details",
        description: "List every protected folder with its backup status, size, age, number\nof saved versions, auto-restore state, and full path.",
        options: &[],
        warning: None,
        good_to_know: None,
        uses_target: false,
        examples: &["lr list", "lr list --json"],
    },
    HelpSpec {
        name: "log",
        group: "Information",
        short_usage: "log [--tail N]",
        usage: "lr log [--tail N]",
        summary: "Show recent lines from the backup log",
        description: "Print the most recent lines from sync.log inside your backup folder.\nShows the last 30 lines by default.",
        options: &[HelpOption {
            flag: "--tail N",
            description: "Show the last N lines (default 30; --tail=N also works)",
        }],
        warning: None,
        good_to_know: None,
        uses_target: false,
        examples: &["lr log", "lr log --tail 100"],
    },
    HelpSpec {
        name: "help",
        group: "Information",
        short_usage: "help [command]",
        usage: "lr help [command]",
        summary: "Show this help or help for one command",
        description: "Show the main help screen or detailed help for any command or\nsubcommand.",
        options: &[],
        warning: None,
        good_to_know: None,
        uses_target: false,
        examples: &[
            "lr help",
            "lr help restore",
            "lr help config set interval",
        ],
    },
    HelpSpec {
        name: "version",
        group: "Information",
        short_usage: "version",
        usage: "lr version",
        summary: "Show the app version",
        description: "Print the installed LRGEX Restore version number.",
        options: &[],
        warning: None,
        good_to_know: None,
        uses_target: false,
        examples: &["lr version", "lr version --json"],
    },
];

const HELP_SUBCOMMANDS: &[HelpSpec] = &[
    HelpSpec {
        name: "versions restore",
        group: "Restore",
        short_usage: "versions restore <target> <id>",
        usage: "lr versions restore <target> <id>",
        summary: "Restore one older saved version",
        description: "Restore a specific older saved version of a protected folder using an\nexact version ID shown by 'lr versions <target>'.",
        options: &[HelpOption {
            flag: "--yes, -y",
            description: "Skip the overwrite prompt when the folder has files",
        }],
        warning: Some(
            "Restoring an older version makes the folder match that version; any\nreplaced or removed files are kept in Versions -> \"Before restore\".\nPassing --yes skips the confirmation prompt.",
        ),
        good_to_know: None,
        uses_target: true,
        examples: &[
            r#"lr versions restore "Saves" 20261222_143000"#,
            r#"lr versions restore "Saves" 20261222_143000 --yes"#,
        ],
    },
    HelpSpec {
        name: "versions delete",
        group: "Restore",
        short_usage: "versions delete <target> <id>",
        usage: "lr versions delete <target> <id>",
        summary: "Delete a kept version entry",
        description: "Permanently delete a 'Before restore' or 'From before this Windows'\nentry shown by 'lr versions <target>'. Works only on kept entries,\nnever on normal older versions.",
        options: &[HelpOption {
            flag: "--yes, -y",
            description: "Skip the confirmation prompt before deleting",
        }],
        warning: Some(
            "Permanently deletes the kept files in that 'Before restore' or\n'From before this Windows' entry. Normal saved versions cannot be\ndeleted here. Passing --yes skips the confirmation prompt.",
        ),
        good_to_know: None,
        uses_target: true,
        examples: &[
            r#"lr versions delete "Saves" before_restore_20261224_150000"#,
            r#"lr versions delete "Saves" before_restore_20261224_150000 --yes"#,
        ],
    },
    HelpSpec {
        name: "config show",
        group: "Settings",
        short_usage: "config show",
        usage: "lr config show",
        summary: "Show current backup settings",
        description: "Show your backup schedule interval, max saved versions, excluded names,\nprotected folder count, and right-click menu state.",
        options: &[],
        warning: None,
        good_to_know: None,
        uses_target: false,
        examples: &["lr config show", "lr config show --json"],
    },
    HelpSpec {
        name: "config set",
        group: "Settings",
        short_usage: "config set <setting> ...",
        usage: "lr config set <interval|max-versions|exclusions|auto-restore> ...",
        summary: "Change a backup setting",
        description: "Change one setting using one of the subcommands below.",
        options: &[],
        warning: Some(
            "Lowering max-versions permanently deletes the extra older versions of\neach folder at its next new backup.",
        ),
        good_to_know: None,
        uses_target: true,
        examples: &[
            "lr config set interval 60",
            "lr config set max-versions 5",
            r#"lr config set exclusions "cache,temp""#,
            r#"lr config set auto-restore "Saves" on"#,
        ],
    },
    HelpSpec {
        name: "config set interval",
        group: "Settings",
        short_usage: "config set interval <minutes>",
        usage: "lr config set interval <minutes>",
        summary: "Auto-backup every N min (1-44640)",
        description: "Set the automatic backup interval in minutes (from 1 to 44640, up to\n31 days) and update the Windows background schedule.",
        options: &[],
        warning: None,
        good_to_know: None,
        uses_target: false,
        examples: &[
            "lr config set interval 60",
            "lr config set interval 1440",
        ],
    },
    HelpSpec {
        name: "config set max-versions",
        group: "Settings",
        short_usage: "config set max-versions <n>",
        usage: "lr config set max-versions <n>",
        summary: "Older versions to keep (1 or more)",
        description: "Set how many older saved versions to keep for each protected folder\n(must be 1 or more; default is 2).",
        options: &[],
        warning: Some(
            "Lowering max-versions permanently deletes the extra older versions of\neach folder at its next new backup.",
        ),
        good_to_know: None,
        uses_target: false,
        examples: &[
            "lr config set max-versions 5",
            "lr config set max-versions 2",
        ],
    },
    HelpSpec {
        name: "config set exclusions",
        group: "Settings",
        short_usage: "config set exclusions <a,b,c>",
        usage: "lr config set exclusions <a,b,c>",
        summary: "Names to skip (\" \" to clear)",
        description: "Set a comma-separated list of file or folder names that should be\nskipped when backing up. Pass \" \" (a space in quotes) to clear all\nexclusions.",
        options: &[],
        warning: None,
        good_to_know: None,
        uses_target: false,
        examples: &[
            r#"lr config set exclusions "cache,temp,logs""#,
            r#"lr config set exclusions " ""#,
        ],
    },
    HelpSpec {
        name: "config set auto-restore",
        group: "Settings",
        short_usage: "config set auto-restore <target> on|off",
        usage: "lr config set auto-restore <target> on|off",
        summary: "Auto-restore for one folder",
        description: "Choose whether one protected folder is restored automatically when it\nis missing or empty on this PC (pass 'on' or 'off').",
        options: &[],
        warning: None,
        good_to_know: None,
        uses_target: true,
        examples: &[
            r#"lr config set auto-restore "Saves" on"#,
            r#"lr config set auto-restore "C:\Games\MyGame\Saves" off"#,
        ],
    },
    HelpSpec {
        name: "config export",
        group: "Settings",
        short_usage: "config export <file>",
        usage: "lr config export <file>",
        summary: "Save settings and folder list",
        description: "Write a copy of your current settings and protected folder list to a\nJSON file so you can back it up or copy it to another PC.",
        options: &[],
        warning: None,
        good_to_know: None,
        uses_target: false,
        examples: &[
            r#"lr config export "C:\Temp\backup-list.json""#,
            r#"lr config export "settings.json" --json"#,
        ],
    },
    HelpSpec {
        name: "config import",
        group: "Settings",
        short_usage: "config import <file>",
        usage: "lr config import <file>",
        summary: "Replace settings and folder list",
        description: "Load settings and a protected folder list from a saved file. Updates\nthe Windows backup schedule if the interval changed.",
        options: &[HelpOption {
            flag: "--yes, -y",
            description: "Skip confirmation prompt before replacing your list",
        }],
        warning: Some(
            "Importing replaces your current settings and folder list with the file\ncontents (your backup files stay untouched). Passing --yes skips the\nconfirmation prompt.",
        ),
        good_to_know: None,
        uses_target: false,
        examples: &[
            r#"lr config import "C:\Temp\backup-list.json""#,
            r#"lr config import "C:\Temp\backup-list.json" --yes"#,
        ],
    },
];

fn find_help_spec(topic: &str) -> Option<&'static HelpSpec> {
    let lower = topic.trim().to_ascii_lowercase();
    HELP_COMMANDS
        .iter()
        .chain(HELP_SUBCOMMANDS.iter())
        .find(|s| s.name == lower)
}

fn usage_for(name: &str) -> &'static str {
    find_help_spec(name)
        .map(|s| s.usage)
        .unwrap_or("lr <command> [options]")
}

fn resolve_help_topic(tokens: &[&str], allow_fallback_first: bool) -> Result<Option<String>, String> {
    if tokens.is_empty() {
        return Ok(None);
    }
    let joined = tokens
        .iter()
        .map(|t| t.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    if find_help_spec(&joined).is_some() {
        return Ok(Some(joined));
    }
    if allow_fallback_first {
        for len in (1..tokens.len()).rev() {
            let prefix = tokens[..len]
                .iter()
                .map(|t| t.to_ascii_lowercase())
                .collect::<Vec<_>>()
                .join(" ");
            if find_help_spec(&prefix).is_some() {
                return Ok(Some(prefix));
            }
        }
    }
    if tokens.len() == 1 {
        Err(format!(
            "Unknown command '{}'. Run 'lr help' for available commands.",
            tokens[0]
        ))
    } else {
        Err(format!("Usage: {}", usage_for("help")))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ParsedCommand {
    Help {
        topic: Option<String>,
        json: bool,
    },
    Version {
        json: bool,
    },
    Status {
        json: bool,
    },
    List {
        json: bool,
        quiet: bool,
    },
    Restore {
        target: Option<String>,
        all: bool,
        yes: bool,
        json: bool,
        quiet: bool,
    },
    Versions {
        target: String,
        json: bool,
    },
    VersionsRestore {
        target: String,
        version_id: String,
        yes: bool,
        json: bool,
    },
    VersionsDelete {
        target: String,
        version_id: String,
        yes: bool,
        json: bool,
    },
    Log {
        tail: usize,
        json: bool,
        quiet: bool,
    },
    Add {
        path: String,
        sync_now: bool,
        auto_restore: bool,
        json: bool,
        quiet: bool,
    },
    Remove {
        target: String,
        delete_backup: bool,
        yes: bool,
        json: bool,
    },
    Sync {
        target: Option<String>,
        force: bool,
        json: bool,
        quiet: bool,
    },
    Repair {
        target: String,
        new_path: String,
        json: bool,
    },
    ConfigShow {
        json: bool,
    },
    ConfigSetInterval {
        minutes: i32,
        json: bool,
    },
    ConfigSetMaxVersions {
        n: i32,
        json: bool,
    },
    ConfigSetExclusions {
        names: Vec<String>,
        json: bool,
    },
    ConfigSetAutoRestore {
        target: String,
        enabled: bool,
        json: bool,
    },
    ConfigExport {
        file: String,
        json: bool,
    },
    ConfigImport {
        file: String,
        yes: bool,
        json: bool,
    },
    Scan {
        add: bool,
        yes: bool,
        json: bool,
        quiet: bool,
    },
    Init {
        folder: String,
        direct: bool,
        no_schedule: bool,
        no_rightclick: bool,
        yes: bool,
        json: bool,
    },
}

/// Pure argument parser for all CLI commands (zero filesystem or OS side effects).
/// Used both by `cli::run` and by automated tests that verify every help example.
fn parse_cli_args(args: &[String]) -> Result<ParsedCommand, (String, i32, bool)> {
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

    let cmd_tokens: Vec<&str> = filtered.iter().map(|s| s.as_str()).collect();

    if want_help {
        let mut topic_tokens = Vec::new();
        for &t in &cmd_tokens {
            if t == "--" {
                break;
            }
            if !t.starts_with('-') {
                topic_tokens.push(t);
            }
        }
        let topic = resolve_help_topic(&topic_tokens, true)
            .map_err(|msg| (msg, EXIT_USAGE, json))?;
        return Ok(ParsedCommand::Help { topic, json });
    }

    if want_version {
        let extra = cmd_tokens
            .iter()
            .copied()
            .find(|t| *t != "--" && *t != "version");
        if let Some(tok) = extra {
            return Err((
                format!("Unexpected argument '{}' with --version.", tok),
                EXIT_USAGE,
                json,
            ));
        }
        return Ok(ParsedCommand::Version { json });
    }

    let Some(&cmd) = cmd_tokens.first() else {
        return Err((
            "No command provided. Run 'lr help' for available commands.".into(),
            EXIT_USAGE,
            json,
        ));
    };

    if cmd.starts_with('-') {
        return Err((
            format!("Unknown option '{}'. Run 'lr help' for available options.", cmd),
            EXIT_USAGE,
            json,
        ));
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
                    return Err((
                        format!("Unknown option '{}' for 'help'.", t),
                        EXIT_USAGE,
                        json,
                    ));
                }
                pos.push(t);
            }
            let topic = resolve_help_topic(&pos, false).map_err(|msg| (msg, EXIT_USAGE, json))?;
            Ok(ParsedCommand::Help { topic, json })
        }
        "version" => {
            if let Some(&bad) = rest.first() {
                return Err((
                    format!("Unexpected argument '{}' for 'version'.", bad),
                    EXIT_USAGE,
                    json,
                ));
            }
            Ok(ParsedCommand::Version { json })
        }
        "status" => {
            if let Some(&bad) = rest.first() {
                return Err((
                    format!(
                        "Unexpected argument '{}' for 'status'. Usage: {}",
                        bad,
                        usage_for("status")
                    ),
                    EXIT_USAGE,
                    json,
                ));
            }
            Ok(ParsedCommand::Status { json })
        }
        "list" => {
            if let Some(&bad) = rest.first() {
                return Err((
                    format!(
                        "Unexpected argument '{}' for 'list'. Usage: {}",
                        bad,
                        usage_for("list")
                    ),
                    EXIT_USAGE,
                    json,
                ));
            }
            Ok(ParsedCommand::List { json, quiet })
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
                    return Err((
                        format!(
                            "Unknown option '{}' for 'restore'. Usage: {}",
                            t,
                            usage_for("restore")
                        ),
                        EXIT_USAGE,
                        json,
                    ));
                } else {
                    pos.push(t);
                }
            }
            if (all && !pos.is_empty()) || (!all && pos.len() != 1) {
                return Err((
                    format!("Usage: {}", usage_for("restore")),
                    EXIT_USAGE,
                    json,
                ));
            }
            Ok(ParsedCommand::Restore {
                target: pos.first().map(|s| (*s).to_string()),
                all,
                yes,
                json,
                quiet,
            })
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
                    return Err((
                        format!(
                            "Unknown option '{}' for 'versions'. Usage: {}",
                            t,
                            usage_for("versions")
                        ),
                        EXIT_USAGE,
                        json,
                    ));
                }
                pos.push((t, dd));
            }
            if pos.len() == 1 {
                return Ok(ParsedCommand::Versions {
                    target: pos[0].0.to_string(),
                    json,
                });
            }
            if pos.len() >= 2 && pos[0].0 == "restore" && !pos[0].1 {
                if pos.len() != 3 {
                    return Err((
                        format!("Usage: {}", usage_for("versions restore")),
                        EXIT_USAGE,
                        json,
                    ));
                }
                return Ok(ParsedCommand::VersionsRestore {
                    target: pos[1].0.to_string(),
                    version_id: pos[2].0.to_string(),
                    yes,
                    json,
                });
            }
            if pos.len() >= 2 && pos[0].0 == "delete" && !pos[0].1 {
                if pos.len() != 3 {
                    return Err((
                        format!("Usage: {}", usage_for("versions delete")),
                        EXIT_USAGE,
                        json,
                    ));
                }
                return Ok(ParsedCommand::VersionsDelete {
                    target: pos[1].0.to_string(),
                    version_id: pos[2].0.to_string(),
                    yes,
                    json,
                });
            }
            Err((
                format!("Usage: {}", usage_for("versions")),
                EXIT_USAGE,
                json,
            ))
        }
        "log" => {
            let mut tail: usize = 30;
            let mut i = 0;
            while i < rest.len() {
                let t = rest[i];
                if t == "--tail" {
                    let Some(&val) = rest.get(i + 1) else {
                        return Err((
                            format!("Missing value for --tail. Usage: {}", usage_for("log")),
                            EXIT_USAGE,
                            json,
                        ));
                    };
                    match parse_positive_usize(val) {
                        Some(n) => tail = n,
                        None => {
                            return Err((
                                format!(
                                    "Invalid --tail value '{}' (must be a positive integer).",
                                    val
                                ),
                                EXIT_USAGE,
                                json,
                            ));
                        }
                    }
                    i += 2;
                } else if let Some(val) = t.strip_prefix("--tail=") {
                    match parse_positive_usize(val) {
                        Some(n) => tail = n,
                        None => {
                            return Err((
                                format!(
                                    "Invalid --tail value '{}' (must be a positive integer).",
                                    val
                                ),
                                EXIT_USAGE,
                                json,
                            ));
                        }
                    }
                    i += 1;
                } else if t.starts_with('-') {
                    return Err((
                        format!(
                            "Unknown option '{}' for 'log'. Usage: {}",
                            t,
                            usage_for("log")
                        ),
                        EXIT_USAGE,
                        json,
                    ));
                } else {
                    return Err((
                        format!(
                            "Unexpected argument '{}' for 'log'. Usage: {}",
                            t,
                            usage_for("log")
                        ),
                        EXIT_USAGE,
                        json,
                    ));
                }
            }
            Ok(ParsedCommand::Log { tail, json, quiet })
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
                    return Err((
                        format!(
                            "Unknown option '{}' for 'add'. Usage: {}",
                            t,
                            usage_for("add")
                        ),
                        EXIT_USAGE,
                        json,
                    ));
                } else {
                    pos.push(t);
                }
            }
            if pos.len() != 1 {
                return Err((format!("Usage: {}", usage_for("add")), EXIT_USAGE, json));
            }
            Ok(ParsedCommand::Add {
                path: pos[0].to_string(),
                sync_now: !no_sync,
                auto_restore: !no_ar,
                json,
                quiet,
            })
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
                    return Err((
                        format!(
                            "Unknown option '{}' for 'remove'. Usage: {}",
                            t,
                            usage_for("remove")
                        ),
                        EXIT_USAGE,
                        json,
                    ));
                } else {
                    pos.push(t);
                }
            }
            if pos.len() != 1 {
                return Err((
                    format!("Usage: {}", usage_for("remove")),
                    EXIT_USAGE,
                    json,
                ));
            }
            Ok(ParsedCommand::Remove {
                target: pos[0].to_string(),
                delete_backup,
                yes,
                json,
            })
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
                    return Err((
                        format!(
                            "Unknown option '{}' for 'sync'. Usage: {}",
                            t,
                            usage_for("sync")
                        ),
                        EXIT_USAGE,
                        json,
                    ));
                } else {
                    pos.push(t);
                }
            }
            if pos.len() > 1 {
                return Err((format!("Usage: {}", usage_for("sync")), EXIT_USAGE, json));
            }
            Ok(ParsedCommand::Sync {
                target: pos.first().map(|s| (*s).to_string()),
                force,
                json,
                quiet,
            })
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
                    return Err((
                        format!(
                            "Unknown option '{}' for 'repair'. Usage: {}",
                            t,
                            usage_for("repair")
                        ),
                        EXIT_USAGE,
                        json,
                    ));
                }
                pos.push(t);
            }
            if pos.len() != 2 {
                return Err((
                    format!("Usage: {}", usage_for("repair")),
                    EXIT_USAGE,
                    json,
                ));
            }
            Ok(ParsedCommand::Repair {
                target: pos[0].to_string(),
                new_path: pos[1].to_string(),
                json,
            })
        }
        "config" => {
            let Some(&sub) = rest.first() else {
                return Err((
                    format!("Usage: {}", usage_for("config")),
                    EXIT_USAGE,
                    json,
                ));
            };
            let sub_rest = &rest[1..];
            match sub {
                "show" => {
                    if let Some(&bad) = sub_rest.first() {
                        return Err((
                            format!(
                                "Unexpected argument '{}' for 'config show'. Usage: {}",
                                bad,
                                usage_for("config show")
                            ),
                            EXIT_USAGE,
                            json,
                        ));
                    }
                    Ok(ParsedCommand::ConfigShow { json })
                }
                "set" => {
                    let Some(&key) = sub_rest.first() else {
                        return Err((
                            format!("Usage: {}", usage_for("config set")),
                            EXIT_USAGE,
                            json,
                        ));
                    };
                    let key_rest = &sub_rest[1..];
                    match key {
                        "interval" => {
                            if key_rest.len() != 1 {
                                return Err((
                                    format!("Usage: {}", usage_for("config set interval")),
                                    EXIT_USAGE,
                                    json,
                                ));
                            }
                            let Ok(mins) = key_rest[0].trim().parse::<i32>() else {
                                return Err((
                                    format!(
                                        "Invalid interval '{}' (must be an integer from 1 to 44640).",
                                        key_rest[0]
                                    ),
                                    EXIT_USAGE,
                                    json,
                                ));
                            };
                            if !(1..=44640).contains(&mins) {
                                return Err((
                                    "Interval must be between 1 and 44640 minutes (31 days max)."
                                        .into(),
                                    EXIT_USAGE,
                                    json,
                                ));
                            }
                            Ok(ParsedCommand::ConfigSetInterval {
                                minutes: mins,
                                json,
                            })
                        }
                        "max-versions" => {
                            if key_rest.len() != 1 {
                                return Err((
                                    format!("Usage: {}", usage_for("config set max-versions")),
                                    EXIT_USAGE,
                                    json,
                                ));
                            }
                            let Ok(n) = key_rest[0].trim().parse::<i32>() else {
                                return Err((
                                    format!(
                                        "Invalid max-versions '{}' (must be an integer >= 1).",
                                        key_rest[0]
                                    ),
                                    EXIT_USAGE,
                                    json,
                                ));
                            };
                            if n < 1 {
                                return Err((
                                    "Max versions must be 1 or more.".into(),
                                    EXIT_USAGE,
                                    json,
                                ));
                            }
                            Ok(ParsedCommand::ConfigSetMaxVersions { n, json })
                        }
                        "exclusions" => {
                            if key_rest.len() != 1 {
                                return Err((
                                    format!("Usage: {}", usage_for("config set exclusions")),
                                    EXIT_USAGE,
                                    json,
                                ));
                            }
                            let names: Vec<String> = key_rest[0]
                                .split(',')
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                            Ok(ParsedCommand::ConfigSetExclusions { names, json })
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
                                    return Err((
                                        format!(
                                            "Unknown option '{}' for 'config set auto-restore'. Usage: {}",
                                            t,
                                            usage_for("config set auto-restore")
                                        ),
                                        EXIT_USAGE,
                                        json,
                                    ));
                                }
                                pos.push(t);
                            }
                            if pos.len() != 2 {
                                return Err((
                                    format!("Usage: {}", usage_for("config set auto-restore")),
                                    EXIT_USAGE,
                                    json,
                                ));
                            }
                            let enabled = match pos[1].to_ascii_lowercase().as_str() {
                                "on" => true,
                                "off" => false,
                                other => {
                                    return Err((
                                        format!(
                                            "Invalid value '{}' for auto-restore (expected 'on' or 'off').",
                                            other
                                        ),
                                        EXIT_USAGE,
                                        json,
                                    ));
                                }
                            };
                            Ok(ParsedCommand::ConfigSetAutoRestore {
                                target: pos[0].to_string(),
                                enabled,
                                json,
                            })
                        }
                        other => Err((
                            format!(
                                "Unknown config setting '{}'. Expected: interval, max-versions, exclusions, auto-restore.",
                                other
                            ),
                            EXIT_USAGE,
                            json,
                        )),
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
                            return Err((
                                format!(
                                    "Unknown option '{}' for 'config export'. Usage: {}",
                                    t,
                                    usage_for("config export")
                                ),
                                EXIT_USAGE,
                                json,
                            ));
                        }
                        pos.push(t);
                    }
                    if pos.len() != 1 {
                        return Err((
                            format!("Usage: {}", usage_for("config export")),
                            EXIT_USAGE,
                            json,
                        ));
                    }
                    Ok(ParsedCommand::ConfigExport {
                        file: pos[0].to_string(),
                        json,
                    })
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
                            return Err((
                                format!(
                                    "Unknown option '{}' for 'config import'. Usage: {}",
                                    t,
                                    usage_for("config import")
                                ),
                                EXIT_USAGE,
                                json,
                            ));
                        }
                        pos.push(t);
                    }
                    if pos.len() != 1 {
                        return Err((
                            format!("Usage: {}", usage_for("config import")),
                            EXIT_USAGE,
                            json,
                        ));
                    }
                    Ok(ParsedCommand::ConfigImport {
                        file: pos[0].to_string(),
                        yes,
                        json,
                    })
                }
                other => Err((
                    format!(
                        "Unknown config subcommand '{}'. Usage: {}",
                        other,
                        usage_for("config")
                    ),
                    EXIT_USAGE,
                    json,
                )),
            }
        }
        "scan" => {
            let mut add = false;
            for &t in rest {
                if t == "--add" {
                    add = true;
                } else {
                    return Err((
                        format!(
                            "Unexpected argument '{}' for 'scan'. Usage: {}",
                            t,
                            usage_for("scan")
                        ),
                        EXIT_USAGE,
                        json,
                    ));
                }
            }
            Ok(ParsedCommand::Scan {
                add,
                yes,
                json,
                quiet,
            })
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
                    return Err((
                        format!(
                            "Unknown option '{}' for 'init'. Usage: {}",
                            t,
                            usage_for("init")
                        ),
                        EXIT_USAGE,
                        json,
                    ));
                } else {
                    pos.push(t);
                }
            }
            if pos.len() != 1 {
                return Err((format!("Usage: {}", usage_for("init")), EXIT_USAGE, json));
            }
            Ok(ParsedCommand::Init {
                folder: pos[0].to_string(),
                direct,
                no_schedule,
                no_rightclick,
                yes,
                json,
            })
        }
        other => Err((
            format!(
                "Unknown command '{}'. Run 'lr help' for available commands.",
                other
            ),
            EXIT_USAGE,
            json,
        )),
    }
}

impl ParsedCommand {
    /// Every path or target of this command, and whether it is a file.
    fn typed_paths(&self) -> (Vec<&str>, bool) {
        match self {
            Self::Add { path, .. } => (vec![path], false),
            Self::Remove { target, .. }
            | Self::Versions { target, .. }
            | Self::VersionsRestore { target, .. }
            | Self::VersionsDelete { target, .. }
            | Self::ConfigSetAutoRestore { target, .. } => (vec![target], false),
            Self::Sync { target, .. } | Self::Restore { target, .. } => {
                (target.as_deref().into_iter().collect(), false)
            }
            Self::Repair { target, new_path, .. } => (vec![target, new_path], false),
            Self::Init { folder, .. } => (vec![folder], false),
            Self::ConfigExport { file, .. } | Self::ConfigImport { file, .. } => (vec![file], true),
            Self::Help { .. }
            | Self::Version { .. }
            | Self::Status { .. }
            | Self::List { .. }
            | Self::Log { .. }
            | Self::ConfigShow { .. }
            | Self::ConfigSetInterval { .. }
            | Self::ConfigSetMaxVersions { .. }
            | Self::ConfigSetExclusions { .. }
            | Self::Scan { .. } => (Vec::new(), false),
        }
    }

    /// Changes something without showing a question with the full path first.
    fn needs_quotes(&self) -> bool {
        matches!(
            self,
            Self::Restore { yes: true, .. }
                | Self::VersionsRestore { yes: true, .. }
                | Self::VersionsDelete { yes: true, .. }
                | Self::Remove { .. }
                | Self::Repair { .. }
                | Self::ConfigExport { .. }
                | Self::ConfigImport { yes: true, .. }
                | Self::Init { yes: true, .. }
        )
    }
}

/// Stop before anything is touched when CMD may have cut a path that was typed without
/// quotes and another folder could be the one that was meant (`C:\R` and `C:\R&D`).
/// When `R&D` no longer exists anywhere, nothing shows that the path was cut. So `lr`
/// (`via_lr`) takes a path only in quotes when no question shows it first.
fn refuse_cut_path(parsed: &ParsedCommand, unsure: &[String], via_lr: bool) -> Result<(), String> {
    let (paths, files_too) = parsed.typed_paths();
    let paths: Vec<&str> = paths
        .into_iter()
        .filter(|p| unsure.iter().any(|u| u == p))
        .collect();
    if paths.is_empty() {
        return Ok(());
    }
    // `init` picks a new home, so the list of the current one says nothing about it.
    let list = match (parsed, config::resolve_cli_home()) {
        (ParsedCommand::Init { .. }, _) | (_, None) => Vec::new(),
        (_, Some(home)) => {
            config::set_home_override(Some(home));
            config::try_load_config()
                .map(|cfg| cfg.junctions.into_iter().map(|j| j.source_path).collect())
                .unwrap_or_default()
        }
    };
    for path in &paths {
        if let Some(meant) = cmdline::find_cut_path(path, &list, files_too) {
            return Err(format!(
                "Did you mean \"{}\"? Put the path in quotes and try again. If you mean \"{}\", put that in quotes. Nothing was changed.",
                meant.display(),
                path
            ));
        }
    }
    if via_lr && parsed.needs_quotes() {
        let quoted: Vec<String> = paths.iter().map(|p| format!("\"{}\"", p)).collect();
        return Err(format!(
            "Put it in quotes: {}. Without quotes, CMD can cut it. Nothing was changed.",
            quoted.join(" ")
        ));
    }
    Ok(())
}

/// The command line could not be read for sure: say so and touch nothing.
pub fn refuse_unclear(msg: &str) -> i32 {
    emit_error(msg, EXIT_USAGE, false)
}

/// Entry point for CLI commands (`args` excludes `argv[0]`). Returns the process exit code.
/// `unsure` and `via_lr`: see `cmdline::Typed`.
pub fn run(args: &[String], unsure: &[String], via_lr: bool) -> i32 {
    let parsed = match parse_cli_args(args) {
        Ok(cmd) => cmd,
        Err((msg, code, json)) => return emit_error(&msg, code, json),
    };
    if let Err(msg) = refuse_cut_path(&parsed, unsure, via_lr) {
        let json = args.iter().take_while(|a| *a != "--").any(|a| a == "--json");
        return emit_error(&msg, EXIT_USAGE, json);
    }

    match parsed {
        ParsedCommand::Help { topic, json } => cmd_help(topic.as_deref(), json),
        ParsedCommand::Version { json } => cmd_version(json),
        ParsedCommand::Status { json } => {
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_status(json)
        }
        ParsedCommand::List { json, quiet } => {
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_list(json, quiet)
        }
        ParsedCommand::Restore {
            target,
            all,
            yes,
            json,
            quiet,
        } => {
            if let Err(code) = require_connected_home(json) {
                return code;
            }
            cmd_restore(target.as_deref(), all, yes, json, quiet)
        }
        ParsedCommand::Versions { target, json } => {
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_versions(&target, json)
        }
        ParsedCommand::VersionsRestore {
            target,
            version_id,
            yes,
            json,
        } => {
            if let Err(code) = require_connected_home(json) {
                return code;
            }
            cmd_versions_restore(&target, &version_id, yes, json)
        }
        ParsedCommand::VersionsDelete {
            target,
            version_id,
            yes,
            json,
        } => {
            if let Err(code) = require_connected_home(json) {
                return code;
            }
            cmd_versions_delete(&target, &version_id, yes, json)
        }
        ParsedCommand::Log { tail, json, quiet } => {
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_log(tail, json, quiet)
        }
        ParsedCommand::Add {
            path,
            sync_now,
            auto_restore,
            json,
            quiet,
        } => {
            if let Err(code) = require_connected_home(json) {
                return code;
            }
            cmd_add(&path, sync_now, auto_restore, json, quiet)
        }
        ParsedCommand::Remove {
            target,
            delete_backup,
            yes,
            json,
        } => {
            if let Err(code) = require_connected_home(json) {
                return code;
            }
            cmd_remove(&target, delete_backup, yes, json)
        }
        ParsedCommand::Sync {
            target,
            force,
            json,
            quiet,
        } => {
            if let Err(code) = require_connected_home(json) {
                return code;
            }
            cmd_sync(target.as_deref(), force, json, quiet)
        }
        ParsedCommand::Repair {
            target,
            new_path,
            json,
        } => {
            if let Err(code) = require_connected_home(json) {
                return code;
            }
            cmd_repair(&target, &new_path, json)
        }
        ParsedCommand::ConfigShow { json } => {
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_config_show(json)
        }
        ParsedCommand::ConfigSetInterval { minutes, json } => {
            if let Err(code) = require_connected_home(json) {
                return code;
            }
            cmd_config_set_interval(minutes, json)
        }
        ParsedCommand::ConfigSetMaxVersions { n, json } => {
            if let Err(code) = require_connected_home(json) {
                return code;
            }
            cmd_config_set_max_versions(n, json)
        }
        ParsedCommand::ConfigSetExclusions { names, json } => {
            if let Err(code) = require_connected_home(json) {
                return code;
            }
            cmd_config_set_exclusions(names, json)
        }
        ParsedCommand::ConfigSetAutoRestore {
            target,
            enabled,
            json,
        } => {
            if let Err(code) = require_connected_home(json) {
                return code;
            }
            cmd_config_set_auto_restore(&target, enabled, json)
        }
        ParsedCommand::ConfigExport { file, json } => {
            if let Err(code) = require_home(json) {
                return code;
            }
            cmd_config_export(&file, json)
        }
        ParsedCommand::ConfigImport { file, yes, json } => {
            if let Err(code) = require_connected_home(json) {
                return code;
            }
            cmd_config_import(&file, yes, json)
        }
        ParsedCommand::Scan {
            add,
            yes,
            json,
            quiet,
        } => {
            if add {
                if let Err(code) = require_connected_home(json) {
                    return code;
                }
                cmd_scan_add(yes, json, quiet)
            } else {
                if let Err(code) = require_home(json) {
                    return code;
                }
                cmd_scan(json)
            }
        }
        ParsedCommand::Init {
            folder,
            direct,
            no_schedule,
            no_rightclick,
            yes,
            json,
        } => cmd_init(&folder, direct, no_schedule, no_rightclick, yes, json),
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

fn spec_to_json(spec: &HelpSpec, include_subs: bool) -> JsonHelpCommand {
    let subcommands = if include_subs {
        let prefix = format!("{} ", spec.name);
        HELP_SUBCOMMANDS
            .iter()
            .filter(|s| s.name.starts_with(&prefix))
            .map(|s| spec_to_json(s, false))
            .collect()
    } else {
        Vec::new()
    };
    JsonHelpCommand {
        name: spec.name,
        group: spec.group,
        usage: spec.usage,
        summary: spec.summary,
        description: spec.description,
        options: spec
            .options
            .iter()
            .map(|o| JsonHelpOption {
                flag: o.flag,
                description: o.description,
            })
            .collect(),
        warning: spec.warning,
        good_to_know: spec.good_to_know,
        target_help: if spec.uses_target {
            Some(TARGET_HELP)
        } else {
            None
        },
        examples: spec.examples.to_vec(),
        subcommands,
    }
}

fn push_help_entry_line(out: &mut String, label: &str, summary: &str, col_width: usize) {
    if label.len() < col_width {
        out.push_str(&format!("  {:<width$}{}\n", label, summary, width = col_width));
    } else {
        out.push_str(&format!("  {}  {}\n", label, summary));
    }
}

fn push_help_entry_options(out: &mut String, options: &[HelpOption]) {
    for opt in options {
        out.push_str(&format!("    {:<16} {}\n", opt.flag, opt.description));
    }
}

fn render_main_help() -> String {
    let mut out = String::new();
    out.push_str(APP_TAGLINE);
    out.push('\n');
    out.push_str(BACKUP_FOLDER_NOTE);
    out.push_str("\n\nFirst steps:\n");
    for (cmd, desc) in FIRST_STEPS {
        out.push_str(&format!("  {:<33} {}\n", cmd, desc));
    }
    out.push_str("\nUsage: lr <command> [options]\n");
    for &group in HELP_GROUPS {
        out.push_str(&format!("\n{}:\n", group));
        for spec in HELP_COMMANDS.iter().filter(|s| s.group == group) {
            if spec.name == "config" {
                // List every concrete config subcommand directly from HELP_SUBCOMMANDS (one source).
                for sub in HELP_SUBCOMMANDS
                    .iter()
                    .filter(|s| s.name.starts_with("config ") && s.name != "config set")
                {
                    push_help_entry_line(&mut out, sub.short_usage, sub.summary, 30);
                    push_help_entry_options(&mut out, sub.options);
                }
                continue;
            }
            push_help_entry_line(&mut out, spec.short_usage, spec.summary, 30);
            if spec.name == "versions" {
                // Show `versions restore` and its options directly under `versions`.
                for sub in HELP_SUBCOMMANDS
                    .iter()
                    .filter(|s| s.name.starts_with("versions "))
                {
                    push_help_entry_line(&mut out, sub.short_usage, sub.summary, 30);
                    push_help_entry_options(&mut out, sub.options);
                }
            } else {
                push_help_entry_options(&mut out, spec.options);
            }
        }
    }
    out.push_str("\nGeneral options:\n");
    for opt in GLOBAL_OPTIONS {
        out.push_str(&format!("  {:<15} {}\n", opt.flag, opt.description));
    }
    out.push_str("\nExit codes:\n");
    for (code, meaning) in EXIT_CODES {
        out.push_str(&format!("  {}  {}\n", code, meaning));
    }
    out.push_str(
        "\nRun 'lr help <command>' (or 'lr <command> --help') for details and examples.\n",
    );
    out
}

fn render_topic_help(spec: &HelpSpec) -> String {
    let mut out = String::new();
    out.push_str(&format!("lr {} - {}\n\n", spec.name, spec.summary));
    out.push_str(&format!("Usage:\n  {}\n\n", spec.usage));
    out.push_str(spec.description);
    out.push('\n');

    // Render subcommands dynamically from HELP_SUBCOMMANDS (single source of truth).
    if spec.name == "config" || spec.name == "config set" {
        out.push_str("\nSubcommands:\n");
        for sub in HELP_SUBCOMMANDS.iter().filter(|s| {
            if spec.name == "config" {
                s.name.starts_with("config ") && s.name != "config set"
            } else {
                s.name.starts_with("config set ")
            }
        }) {
            push_help_entry_line(&mut out, sub.usage, sub.summary, 35);
        }
    }

    if !spec.options.is_empty() {
        out.push_str("\nOptions:\n");
        for opt in spec.options {
            out.push_str(&format!("  {:<17} {}\n", opt.flag, opt.description));
        }
    }

    if let Some(warn) = spec.warning {
        out.push_str("\nWarning:\n");
        for line in warn.lines() {
            out.push_str(&format!("  {}\n", line));
        }
    }

    if let Some(note) = spec.good_to_know {
        out.push_str("\nGood to know:\n");
        for line in note.lines() {
            out.push_str(&format!("  {}\n", line));
        }
    }

    if spec.uses_target {
        out.push_str("\nTarget:\n");
        for line in TARGET_HELP.lines() {
            out.push_str(&format!("  {}\n", line));
        }
    }

    out.push_str("\nExamples:\n");
    for ex in spec.examples {
        out.push_str(&format!("  {}\n", ex));
    }
    out.push_str("\nAlso accepts --json, --quiet (-q), and --help (-h).\n");
    out
}

fn cmd_help(topic: Option<&str>, json: bool) -> i32 {
    if let Some(name) = topic {
        let Some(spec) = find_help_spec(name) else {
            return emit_error(
                &format!(
                    "Unknown command '{}'. Run 'lr help' for available commands.",
                    name
                ),
                EXIT_USAGE,
                json,
            );
        };
        if json {
            emit_json(&spec_to_json(spec, true));
        } else {
            write_stdout(&render_topic_help(spec));
        }
        return EXIT_OK;
    }

    if json {
        let commands = HELP_COMMANDS
            .iter()
            .map(|s| spec_to_json(s, true))
            .collect();
        let options = GLOBAL_OPTIONS
            .iter()
            .map(|o| format!("{:<15} {}", o.flag, o.description))
            .collect();
        let first_steps = FIRST_STEPS
            .iter()
            .map(|(cmd, summary)| JsonHelpFirstStep {
                command: cmd,
                summary,
            })
            .collect();
        let examples = FIRST_STEPS.iter().map(|(cmd, _)| *cmd).collect();
        let exit_codes = EXIT_CODES
            .iter()
            .map(|(code, meaning)| JsonHelpExitCode {
                code: *code,
                meaning,
            })
            .collect();
        emit_json(&JsonHelp {
            description: APP_TAGLINE,
            backup_folder_note: BACKUP_FOLDER_NOTE,
            usage: "lr <command> [options]",
            first_steps,
            commands,
            options,
            examples,
            exit_codes,
        });
    } else {
        write_stdout(&render_main_help());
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

    if !st.problem_folders.is_empty() {
        out.push_str(&format!(
            "Folder problems ({}):\n",
            st.problem_folders.len()
        ));
        for p in &st.problem_folders {
            let tag = if p.overdue { "needs attention" } else { "retrying" };
            out.push_str(&format!(
                "  - {} [{}] — {} ({})\n",
                p.name, tag, p.reason, p.path
            ));
        }
    }

    if !st.waiting_folders.is_empty() {
        out.push_str("Waiting (not backed up — cloud drive is locking the backup):\n");
        for w in &st.waiting_folders {
            let overdue_tag = if w.overdue { ", overdue" } else { "" };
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
                    ops::format_bytes(f.backup_size_bytes.unwrap_or(0)),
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
            let has_btw = f.from_before_windows.unwrap_or(false);
            let br_count = f.before_restore_count.unwrap_or(0);
            let br_files = f.before_restore_files.unwrap_or(0);
            let kept_tag = match (has_btw, br_count > 0) {
                (false, false) => String::new(),
                (false, true) => format!(
                    "  [Before restore: {} {} kept]",
                    br_files,
                    if br_files == 1 { "file" } else { "files" }
                ),
                (true, false) => "  [From before this Windows]".into(),
                (true, true) => format!(
                    "  [From before this Windows; Before restore: {} {} kept]",
                    br_files,
                    if br_files == 1 { "file" } else { "files" }
                ),
            };
            out.push_str(&format!(
                "  {}  [{} | {}]  auto-restore:{}{}{}\n    {}\n",
                f.name, backup_info, src, ar, game, kept_tag, f.path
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
                        ops::format_bytes(v.size_bytes)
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

/// What Find Game Saves shows, with the sizes.
fn scan_games() -> Result<Vec<ops::FoundSaveInfo>, String> {
    let mut found = ops::try_scan_games()?;
    found.iter_mut().for_each(ops::measure_found_save);
    Ok(found)
}

fn found_saves_text(found: &[ops::FoundSaveInfo]) -> String {
    let mut out = format!(
        "Found {} game save {}:\n",
        found.len(),
        if found.len() == 1 { "location" } else { "locations" }
    );
    for f in found {
        let size = f.size_bytes.map(|b| format!(", {}", ops::format_bytes(b))).unwrap_or_default();
        out.push_str(&format!("  {}  [{}{}]\n    {}\n", f.name, f.reason, size, f.protect_path));
    }
    out
}

fn cmd_scan(json: bool) -> i32 {
    let found = match scan_games() {
        Ok(f) => f,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };
    if json {
        emit_json(&JsonScan {
            count: found.len(),
            found,
        });
    } else if found.is_empty() {
        write_stdout("No new game save locations found.\n");
    } else {
        write_stdout(&found_saves_text(&found));
    }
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
    let found = match scan_games() {
        Ok(f) => f,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };
    // The window does not select the unsure ones either
    let sure: Vec<&ops::FoundSaveInfo> = found.iter().filter(|f| f.sure).collect();
    let not_added_count = found.len() - sure.len();

    // Section 6: show the found list first before asking.
    if !json {
        let mut preview = if found.is_empty() {
            "No new game save locations found.\n".to_string()
        } else {
            found_saves_text(&found)
        };
        if not_added_count > 0 {
            preview.push_str(&format!(
                "{} marked \"Maybe a game\" will not be added. To add one: lr add \"<path>\"\n",
                not_added_count
            ));
        }
        write_stdout(&preview);
    }
    if sure.is_empty() {
        if json {
            emit_json(&JsonScanAdd {
                count: found.len(),
                found,
                results: vec![],
                not_added_count,
                added_count: 0,
                fail_count: 0,
                exit_code: EXIT_OK,
            });
        }
        return EXIT_OK;
    }

    if let Err(code) = require_confirmation(
        &format!(
            "Add and back up {} game save {}?",
            sure.len(),
            if sure.len() == 1 { "folder" } else { "folders" }
        ),
        "add scanned game save folders",
        yes,
        json,
    ) {
        return code;
    }

    let progress = ProgressPrinter::start(quiet, json);
    let mut results = Vec::with_capacity(sure.len());
    let mut added_count = 0usize;
    let mut fail_count = 0usize;

    for f in sure {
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
            not_added_count,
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
        "Restore will overwrite files from the backup in:\n{}\nReplaced files are kept in Versions -> \"Before restore\" (new files in normal folders stay).",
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
            total_kept_files: report.total_kept_files,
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
            let kept = if r.kept_count > 0 {
                format!(
                    " ({} {} kept in Before restore: {})",
                    r.kept_count,
                    if r.kept_count == 1 { "file" } else { "files" },
                    r.before_restore_id.as_deref().unwrap_or("")
                )
            } else {
                String::new()
            };
            out.push_str(&format!("  [OK]       {}{}{} ({})\n", r.name, detail, kept, r.path));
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
        if report.total_kept_files > 0 {
            out.push_str(&format!(
                "{} {} from this PC {} kept in Versions -> \"Before restore\".\n",
                report.total_kept_files,
                if report.total_kept_files == 1 { "file" } else { "files" },
                if report.total_kept_files == 1 { "was" } else { "were" }
            ));
        }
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

    match ops::restore_version_detailed(&source, needle) {
        Ok(outcome) => {
            if json {
                emit_json(&JsonVersionRestore {
                    name,
                    path: source,
                    version_id: needle.to_string(),
                    message: outcome.message,
                    kept_count: outcome.kept_count,
                    before_restore_id: outcome.before_restore_id,
                    exit_code: EXIT_OK,
                });
            } else {
                write_stdout(&format!("{} ({})\n", outcome.message, source));
            }
            EXIT_OK
        }
        Err(msg) => emit_error(&msg, EXIT_ERR, json),
    }
}

fn cmd_versions_delete(target: &str, version_id: &str, yes: bool, json: bool) -> i32 {
    // Validate list readability, target, and exact Before-restore ID BEFORE prompting.
    let (source, versions) = match ops::list_versions(target) {
        Ok(v) => v,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };
    let name = ops::leaf_name(&source);
    let needle = version_id.trim();
    let Some(snap) = versions.iter().find(|v| v.id == needle) else {
        let available: Vec<&str> = versions
            .iter()
            .filter(|v| v.is_kept())
            .map(|v| v.id.as_str())
            .collect();
        let msg = if available.is_empty() {
            format!(
                "No kept entries ('Before restore' or 'From before this Windows') found for '{}'.",
                name
            )
        } else {
            format!(
                "Kept entry '{}' not found for '{}'. Available: {}",
                version_id,
                name,
                available.join(", ")
            )
        };
        return emit_error(&msg, EXIT_ERR, json);
    };
    if !snap.is_kept() {
        return emit_error(
            "Delete works only on kept entries ('Before restore' or 'From before this Windows') — normal saved versions cannot be deleted here.",
            EXIT_ERR,
            json,
        );
    }

    if !yes {
        let kind_label = if snap.is_from_before_windows() {
            "From before this Windows"
        } else {
            "Before restore"
        };
        let prompt = format!(
            "Permanently delete '{}' entry '{}' ({}) for '{}' ({})?",
            kind_label, snap.id, snap.display, name, source
        );
        if json || !is_stdin_tty() {
            return emit_error(
                &format!("{} Re-run with --yes to confirm.", prompt),
                EXIT_USAGE,
                json,
            );
        }
        write_stderr_raw(&format!("{} [y/N]: ", prompt));
        let mut line = String::new();
        let read_ok = std::io::stdin().lock().read_line(&mut line).is_ok();
        let ans = line.trim().to_ascii_lowercase();
        if !read_ok || (ans != "y" && ans != "yes") {
            write_stderr_line("Cancelled — nothing changed.");
            return EXIT_ERR;
        }
    }

    match ops::delete_before_restore(&source, needle) {
        Ok(message) => {
            if json {
                emit_json(&JsonVersionDelete {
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
    let mut init_target = PathBuf::from(folder);
    let mut plan = match ops::plan_init(&init_target, direct) {
        Ok(p) => p,
        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
    };

    let mut use_direct = direct;
    let mut register_schedule = !no_schedule;
    let mut enable_right_click = !no_rightclick;
    let mut noted_deeper_homes: Vec<PathBuf> = Vec::new();

    if plan.reconnected {
        if let Some(ref old_home) = plan.switching_from {
            if let Err(code) = confirm_switch_home(old_home, &plan.target_home, yes, json) {
                return code;
            }
        }
    } else if json || !is_stdin_tty() || yes {
        let deeper = ops::find_existing_homes_below(&plan.picked);
        if let Some(ref old_home) = plan.switching_from {
            if let Err(code) = confirm_switch_home(old_home, &plan.target_home, yes, json) {
                return code;
            }
        }
        let any_unanswered = !yes && (!direct || !no_schedule || !no_rightclick);
        if any_unanswered {
            let extra = if deeper.is_empty() {
                String::new()
            } else {
                let paths = deeper
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("\nNote: found existing backup folder(s) below '{}': {}", plan.picked.display(), paths)
            };
            return emit_error(
                &format!(
                    "Confirmation required to initialize a new home at '{}'. Re-run with --yes to confirm.{}",
                    plan.target_home.display(),
                    extra
                ),
                EXIT_USAGE,
                json,
            );
        }
        noted_deeper_homes = deeper;
    } else {
        // Interactive terminal: search up to 3 levels below `picked` for existing homes.
        let deeper = ops::find_existing_homes_below(&plan.picked);
        if deeper.len() == 1 {
            let candidate = &deeper[0];
            match prompt_default_yes(&format!(
                "Found your backup folder:\n  {}\nUse it?",
                candidate.display()
            )) {
                Ok(true) => {
                    init_target = candidate.clone();
                    use_direct = true;
                    plan = match ops::plan_init(&init_target, true) {
                        Ok(p) => p,
                        Err(msg) => return emit_error(&msg, EXIT_ERR, json),
                    };
                }
                Ok(false) => {}
                Err(code) => return code,
            }
        } else if deeper.len() > 1 {
            let list = deeper
                .iter()
                .map(|p| format!("  - {}", p.display()))
                .collect::<Vec<_>>()
                .join("\n");
            return emit_error(
                &format!(
                    "More than one backup folder was found inside '{}':\n{}\nRun 'lr init \"<path>\"' with the one you want.",
                    plan.picked.display(),
                    list
                ),
                EXIT_ERR,
                json,
            );
        }

        if plan.reconnected {
            if let Some(ref old_home) = plan.switching_from {
                if let Err(code) = confirm_switch_home(old_home, &plan.target_home, yes, json) {
                    return code;
                }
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
                            plan = match ops::plan_init(&init_target, true) {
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
    }

    let opts = ops::InitOptions {
        direct: use_direct,
        detect_existing: true,
        register_schedule,
        enable_right_click,
        copy_exe: true,
        write_system_hooks: true,
    };

    match ops::init_home(&init_target, &opts) {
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
            let (found_backup_folders, found_backup_note) = if !res.reconnected
                && !noted_deeper_homes.is_empty()
            {
                let paths: Vec<String> = noted_deeper_homes
                    .iter()
                    .map(|p| p.to_string_lossy().to_string())
                    .collect();
                let note = if paths.len() == 1 {
                    format!(
                        "Found an existing backup folder at {}. Run 'lr init \"{}\"' if you meant to connect to it instead.",
                        paths[0], paths[0]
                    )
                } else {
                    format!(
                        "Found existing backup folders at: {}. Run 'lr init \"<path>\"' if you meant to connect to one of them instead.",
                        paths.join(", ")
                    )
                };
                (Some(paths), Some(note))
            } else {
                (None, None)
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
                    found_backup_folders,
                    found_backup_note,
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
            if let Some(ref note) = found_backup_note {
                out.push_str(&format!("Note: {}\n", note));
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

    /// Minimal quote-aware tokenizer for verifying `lr ...` help examples against `parse_cli_args`.
    fn split_example_args(example: &str) -> Vec<String> {
        let mut tokens = Vec::new();
        let mut cur = String::new();
        let mut in_quotes = false;
        let mut saw_quote = false;
        for ch in example.chars() {
            match ch {
                '"' => {
                    in_quotes = !in_quotes;
                    saw_quote = true;
                }
                c if c.is_whitespace() && !in_quotes => {
                    if !cur.is_empty() || saw_quote {
                        tokens.push(std::mem::take(&mut cur));
                        saw_quote = false;
                    }
                }
                c => cur.push(c),
            }
        }
        assert!(!in_quotes, "unclosed quote in example: {}", example);
        if !cur.is_empty() || saw_quote {
            tokens.push(cur);
        }
        assert_eq!(
            tokens.first().map(|s| s.as_str()),
            Some("lr"),
            "example must start with 'lr': {}",
            example
        );
        tokens.into_iter().skip(1).collect()
    }

    fn contains_word_ci(text: &str, word: &str) -> bool {
        let lower = text.to_ascii_lowercase();
        let target = word.to_ascii_lowercase();
        lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w == target)
    }

    #[test]
    fn test_help_all_examples_accepted_by_parser_and_all_options_explained() {
        // 1. Main help fits in 80 columns, has all 5 groups, exit codes, and no internal jargon.
        let main = render_main_help();
        for line in main.lines() {
            assert!(
                line.chars().count() <= 80,
                "main help line exceeds 80 cols ({} chars): {:?}",
                line.chars().count(),
                line
            );
        }
        for group in HELP_GROUPS {
            assert!(main.contains(&format!("{}:", group)), "main help missing group {}", group);
        }
        for (code, _) in EXIT_CODES {
            assert!(main.contains(&format!("  {}  ", code)), "main help missing exit code {}", code);
        }
        for forbidden in ["junction", "pair", "key", "seam", "snapshot"] {
            assert!(
                !contains_word_ci(&main, forbidden),
                "main help must not contain internal word '{}':\n{}",
                forbidden,
                main
            );
        }

        // 2. Every First Steps example parses cleanly through the real parser.
        for (ex, _) in FIRST_STEPS {
            let args = split_example_args(ex);
            assert!(
                parse_cli_args(&args).is_ok(),
                "First steps example rejected by parser: {} -> {:?}",
                ex,
                parse_cli_args(&args)
            );
        }

        // 3. Every command and subcommand help page:
        //    - fits in 80 columns
        //    - has >= 2 examples, each accepted by the real parser
        //    - has no forbidden internal words
        //    - explains <target> whenever usage mentions <target> or [target]
        for spec in HELP_COMMANDS.iter().chain(HELP_SUBCOMMANDS.iter()) {
            let rendered = render_topic_help(spec);
            for line in rendered.lines() {
                assert!(
                    line.chars().count() <= 80,
                    "help for '{}' has line > 80 cols ({} chars): {:?}",
                    spec.name,
                    line.chars().count(),
                    line
                );
            }
            for forbidden in ["junction", "pair", "key", "seam", "snapshot"] {
                assert!(
                    !contains_word_ci(&rendered, forbidden),
                    "help for '{}' must not contain internal word '{}':\n{}",
                    spec.name,
                    forbidden,
                    rendered
                );
            }
            assert!(
                spec.examples.len() >= 2,
                "help for '{}' must have at least 2 examples",
                spec.name
            );
            for &ex in spec.examples {
                let args = split_example_args(ex);
                assert!(
                    parse_cli_args(&args).is_ok(),
                    "help example for '{}' rejected by parser: {} -> {:?}",
                    spec.name,
                    ex,
                    parse_cli_args(&args)
                );
            }
            if spec.usage.contains("<target>") || spec.usage.contains("[target]") {
                assert!(
                    spec.uses_target && rendered.contains("Target:"),
                    "help for '{}' uses target in usage but does not explain <target>",
                    spec.name
                );
            }
        }

        // 4. Every command, every concrete subcommand, and every option the parser accepts
        //    is explained in its command's help AND on the main help page!
        for sub in HELP_SUBCOMMANDS.iter().filter(|s| s.name != "config set") {
            assert!(
                main.contains(sub.short_usage),
                "subcommand '{}' missing from main help page:\n{}",
                sub.short_usage,
                main
            );
        }
        let parser_options: &[(&str, &[&str])] = &[
            ("init", &["--direct", "--no-schedule", "--no-rightclick"]),
            ("add", &["--no-sync", "--no-ar"]),
            ("remove", &["--delete-backup"]),
            ("sync", &["--force"]),
            ("scan", &["--add"]),
            ("restore", &["--all"]),
            ("log", &["--tail"]),
        ];
        for (cmd, flags) in parser_options {
            let spec = find_help_spec(cmd).expect("command must exist in help table");
            let rendered = render_topic_help(spec);
            for &flag in *flags {
                assert!(
                    spec.options
                        .iter()
                        .any(|o| o.flag.contains(flag) && !o.description.trim().is_empty()),
                    "parser option '{}' for '{}' must be documented in HELP_COMMANDS.options",
                    flag,
                    cmd
                );
                assert!(
                    rendered.contains(flag),
                    "parser option '{}' missing from rendered help for '{}'",
                    flag,
                    cmd
                );
                assert!(
                    main.contains(flag),
                    "parser option '{}' for '{}' missing from main help page",
                    flag,
                    cmd
                );
            }
        }
        // All global flags explained in main help
        for flag in ["--json", "--yes", "-y", "--quiet", "-q", "--help", "-h", "--version", "-V"] {
            assert!(
                main.contains(flag),
                "global parser flag '{}' missing from main help",
                flag
            );
        }

        // 5. Destructive / switching commands that ask for confirmation warn clearly and explain --yes.
        for cmd in [
            "restore",
            "versions",
            "versions restore",
            "versions delete",
            "remove",
            "config",
            "config import",
            "init",
        ] {
            let spec = find_help_spec(cmd).expect("destructive command in help table");
            let rendered = render_topic_help(spec);
            assert!(
                spec.warning.is_some() && rendered.contains("Warning:") && rendered.contains("--yes"),
                "help for '{}' must include Warning: and explain --yes",
                cmd
            );
        }

        // 5b. Data-loss warnings for lowering max-versions (no confirmation prompt -> no --yes).
        for cmd in ["config set max-versions", "config set", "config"] {
            let spec = find_help_spec(cmd).expect("version-pruning command in help table");
            let warn = spec
                .warning
                .unwrap_or_else(|| panic!("help for '{}' must have a Warning section", cmd));
            let rendered = render_topic_help(spec);
            assert!(rendered.contains("Warning:"));
            let warn_lc = warn.to_ascii_lowercase();
            assert!(
                warn_lc.contains("older") && warn_lc.contains("deletes"),
                "warning for '{}' must say that older versions are deleted:\n{}",
                cmd,
                warn
            );
            if cmd != "config" {
                assert!(
                    !rendered.contains("--yes"),
                    "help for '{}' must not mention --yes (no confirmation prompt):\n{}",
                    cmd,
                    rendered
                );
            }
        }

        // 5c. Calm "Good to know" note on `lr help sync` (not a scary Warning, no --yes),
        //     honest --force option line, and "missing or empty" on add & auto-restore.
        {
            let spec = find_help_spec("sync").expect("sync in help table");
            let force_opt = spec
                .options
                .iter()
                .find(|o| o.flag == "--force")
                .expect("--force option on sync");
            assert!(
                !force_opt.description.to_ascii_lowercase().contains("empty"),
                "--force option summary must only say it backs up even if nothing changed: {}",
                force_opt.description
            );
            let note = spec
                .good_to_know
                .expect("sync must have a Good to know note");
            let rendered = render_topic_help(spec);
            assert!(rendered.contains("Good to know:"));
            assert!(!rendered.contains("Warning:"), "sync must use Good to know, not Warning");
            assert!(!rendered.contains("--yes"), "sync must not mention --yes");
            let note_lc = note.to_ascii_lowercase();
            assert!(note_lc.contains("rarely needed"));
            assert!(note_lc.contains("never overwritten or"));
            assert!(note_lc.contains("older version"));
            assert!(note_lc.contains("missing or empty"));
            assert!(note_lc.contains("auto-restore on"));
            assert!(note_lc.contains("lr sync <target> --force"));

            for cmd in ["add", "config set auto-restore"] {
                let s = find_help_spec(cmd).expect("auto-restore command in help table");
                assert!(
                    s.description.to_ascii_lowercase().contains("missing or empty"),
                    "help for '{}' must say 'missing or empty':\n{}",
                    cmd,
                    s.description
                );
            }
        }

        // 6. Single-source usage: parser error messages use the exact usage string from the table.
        let usage_probes: &[(&[&str], &str)] = &[
            (&["init"], "init"),
            (&["add"], "add"),
            (&["remove"], "remove"),
            (&["sync", "a", "b"], "sync"),
            (&["scan", "extra"], "scan"),
            (&["restore"], "restore"),
            (&["versions"], "versions"),
            (&["versions", "restore", "Saves"], "versions restore"),
            (&["versions", "delete", "Saves"], "versions delete"),
            (&["repair", "onlyone"], "repair"),
            (&["config"], "config"),
            (&["config", "show", "extra"], "config show"),
            (&["config", "set"], "config set"),
            (&["config", "set", "interval"], "config set interval"),
            (&["config", "set", "max-versions"], "config set max-versions"),
            (&["config", "set", "exclusions"], "config set exclusions"),
            (&["config", "set", "auto-restore", "onlyone"], "config set auto-restore"),
            (&["config", "export"], "config export"),
            (&["config", "import"], "config import"),
            (&["status", "extra"], "status"),
            (&["list", "extra"], "list"),
            (&["log", "--tail"], "log"),
            (&["help", "status", "extra"], "help"),
        ];
        for (bad_args, topic) in usage_probes {
            let args = s(bad_args);
            let (msg, code, _) = parse_cli_args(&args).expect_err("probe must fail");
            assert_eq!(code, EXIT_USAGE);
            let expected = format!("Usage: {}", usage_for(topic));
            assert!(
                msg.contains(&expected),
                "error for {:?} did not match single-source usage '{}': got '{}'",
                bad_args,
                expected,
                msg
            );
        }
    }
}
