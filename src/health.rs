use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;

/// Minimum delay before a folder problem escalates from AMBER to RED + notification (2 days).
pub const MIN_PROBLEM_LIMIT_SECS: u64 = 2 * 86_400;
/// Maximum delay before a folder problem escalates from AMBER to RED + notification (7 days).
pub const MAX_PROBLEM_LIMIT_SECS: u64 = 7 * 86_400;
/// Minimum interval between repeated Windows notifications for an ongoing problem (7 days).
pub const WEEKLY_REMINDER_SECS: u64 = 7 * 86_400;

/// Compute the ONE unified problem limit in seconds: `Max Versions * sync interval`,
/// clamped to `[2 days, 7 days]`. No separate setting, no second clock.
pub fn problem_limit_secs(max_versions: i32, sync_interval_minutes: i32) -> u64 {
    let mv = max_versions.max(1) as u64;
    let iv_secs = sync_interval_minutes.max(1) as u64 * 60;
    mv.saturating_mul(iv_secs)
        .clamp(MIN_PROBLEM_LIMIT_SECS, MAX_PROBLEM_LIMIT_SECS)
}

/// Same unified problem limit expressed in whole local calendar days (`2..=7`),
/// so daily schedule jitter of a few seconds never delays a warning by an extra day.
pub fn problem_limit_days(max_versions: i32, sync_interval_minutes: i32) -> i64 {
    (problem_limit_secs(max_versions, sync_interval_minutes) / 86_400) as i64
}

/// Maximum age of the last good backup before the bar turns AMBER when there are
/// no failed tries: the larger of the problem limit (2–7 days) and 2× the backup
/// interval, so weekly/monthly schedules stay green during normal operation.
pub fn stale_backup_limit_secs(max_versions: i32, sync_interval_minutes: i32) -> u64 {
    let prob = problem_limit_secs(max_versions, sync_interval_minutes);
    let twice_interval = (sync_interval_minutes.max(1) as u64)
        .saturating_mul(60)
        .saturating_mul(2);
    prob.max(twice_interval)
}

#[derive(Serialize, Deserialize)]
pub struct SyncStatus {
    pub last_sync: String,
    pub ok: i32,
    pub fail: i32,
    pub restored: i32,
    pub restored_names: String,
}

pub struct HealthResult {
    pub status: String,
    pub label: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemKind {
    SyncFailed,
    WaitingMove,
    SkippedFiles,
    UnreadableSubfolder,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderProblemSummary {
    pub name: String,
    pub path: String,
    pub overdue: bool,
    pub kind: ProblemKind,
    pub reason: String,
    pub skipped_names: Vec<String>,
    pub unreadable_dirs: Vec<String>,
    pub first_seen_ts: u64,
    pub distinct_days: usize,
}

#[derive(Debug, Clone)]
pub struct HealthEvaluation {
    pub status: String,
    pub label: String,
    pub reason: String,
    pub limit_secs: u64,
    pub stale_backup: bool,
    pub overdue_problems: Vec<FolderProblemSummary>,
    pub pending_problems: Vec<FolderProblemSummary>,
}

// ==================== PER-PC PROBLEM & NOTIFICATION STATE ====================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProblemClock {
    pub first_seen_ts: u64,
    /// Distinct local calendar dates (`"YYYY-MM-DD"`) on which this problem occurred.
    pub days: Vec<String>,
    #[serde(default)]
    pub last_reason: String,
}

impl ProblemClock {
    fn start(now: u64, today: &str, reason: String) -> Self {
        Self {
            first_seen_ts: now,
            days: vec![today.to_string()],
            last_reason: reason,
        }
    }

    /// Record an occurrence; returns `true` only if the stored state changed.
    fn record(&mut self, now: u64, today: &str, reason: String) -> bool {
        let mut changed = false;
        if now < self.first_seen_ts {
            // Backward clock jump must never hide a warning forever.
            self.first_seen_ts = now;
            changed = true;
        }
        if self.last_reason != reason {
            self.last_reason = reason;
            changed = true;
        }
        if !self.days.iter().any(|d| d == today) {
            self.days.push(today.to_string());
            changed = true;
        }
        changed
    }

    fn is_overdue(&self, now: u64, limit_days: i64) -> bool {
        let first_date = crate::config::local_datetime_for_unix(self.first_seen_ts).date_naive();
        let now_date = crate::config::local_datetime_for_unix(now).date_naive();
        let days_elapsed = now_date.signed_duration_since(first_date).num_days();
        days_elapsed >= limit_days && self.days.len() >= 2
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedItemClock {
    pub display_path: String,
    pub is_unreadable_dir: bool,
    pub clock: ProblemClock,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FolderProblemState {
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_fail: Option<ProblemClock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_move: Option<ProblemClock>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skipped_items: BTreeMap<String, SkippedItemClock>,
}

impl FolderProblemState {
    fn is_empty(&self) -> bool {
        self.sync_fail.is_none() && self.waiting_move.is_none() && self.skipped_items.is_empty()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PcHealthState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_good_sync_ts: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_notified_ts: Option<u64>,
    #[serde(default)]
    pub folders: BTreeMap<String, FolderProblemState>,
}

#[cfg(test)]
thread_local! {
    static TEST_PC_STATE_DIR: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_test_pc_state_dir(dir: Option<PathBuf>) {
    TEST_PC_STATE_DIR.with(|c| *c.borrow_mut() = dir);
}

#[cfg(test)]
pub(crate) fn set_test_window_open(open: Option<bool>) {
    crate::notify::enable_test_capture(open.is_some());
    crate::notify::set_test_window_open(open);
}

#[cfg(test)]
pub(crate) fn take_test_notifications() -> Vec<(String, String)> {
    crate::notify::enable_test_capture(true);
    crate::notify::take_test_notifications()
}

/// Per-PC local state directory (`%LOCALAPPDATA%\LRGEX\Restore\`), matching `games_list.rs`.
/// Never inside the shared cloud backup folder, so two PCs never mix problem states.
pub fn pc_state_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = TEST_PC_STATE_DIR.with(|c| c.borrow().clone()) {
        return dir;
    }
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("LRGEX_TEST_LOCAL_STATE_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    #[cfg(debug_assertions)]
    if let Some(seam_path) = crate::config::test_os_seam::active_path() {
        return seam_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join(".lrgex-test-pc-state");
    }
    // `LRGEX_RESTORE_HOME` is test-only: keep test runs out of the host PC's %LOCALAPPDATA%.
    if let Some(test_home) = std::env::var_os("LRGEX_RESTORE_HOME") {
        if !test_home.is_empty() {
            return PathBuf::from(test_home).join(".lrgex-test-pc-state");
        }
    }
    #[cfg(test)]
    {
        // Keep unit tests isolated from the host PC's real %LOCALAPPDATA% even when
        // a test did not explicitly set TEST_PC_STATE_DIR.
        return crate::config::script_dir().join(".lrgex-test-pc-state");
    }
    #[cfg(not(test))]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join("LRGEX").join("Restore");
        }
        crate::config::data_dir()
    }
}

/// Path of the per-PC problem & notification record for the active backup home.
pub fn pc_state_path() -> PathBuf {
    pc_state_dir().join(format!(
        "problem-state-{}.json",
        crate::config::active_home_hash()
    ))
}

/// Remove the active home's per-PC state files (called on Unlink from Windows).
pub fn remove_pc_state_file() {
    let _ = std::fs::remove_file(pc_state_path());
    crate::config::remove_last_sync_marker();
    crate::config::remove_old_backups_list();
    crate::config::remove_pc_connected_home_id();
}

pub fn load_pc_state() -> PcHealthState {
    let path = pc_state_path();
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<PcHealthState>(&raw).ok())
        .unwrap_or_default()
}

pub fn save_pc_state(state: &PcHealthState) {
    let path = pc_state_path();
    if let Ok(json) = serde_json::to_string_pretty(state) {
        let _ = crate::config::write_atomic(&path, json.as_bytes(), false);
    }
}

fn folder_state_key(source_path: &str) -> String {
    crate::config::pair_key(source_path)
}

fn folder_leaf(source_path: &str) -> String {
    std::path::Path::new(source_path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| source_path.to_string())
}

fn norm_item_key(rel: &str, is_dir: bool) -> String {
    let prefix = if is_dir { "d:" } else { "f:" };
    format!(
        "{}{}",
        prefix,
        rel.replace('\\', "/").trim_matches('/').to_lowercase()
    )
}

fn clear_cooldown_if_all_solved(state: &mut PcHealthState) {
    if state.folders.is_empty() {
        state.last_notified_ts = None;
    }
}

/// Record the outcome of backing up one folder in this PC's local problem state.
pub fn record_folder_sync_outcome(source_path: &str, outcome: &crate::sync::SyncPairOutcome) {
    if !outcome.ok {
        record_folder_fail(source_path, &outcome.message);
        return;
    }

    let now = crate::config::now_unix_secs();
    let today = crate::config::local_date_string(now);
    let key = folder_state_key(source_path);
    let name = folder_leaf(source_path);
    let mut state = load_pc_state();

    let non_empty_skipped = outcome.non_empty_skipped();
    if non_empty_skipped.is_empty() && outcome.unreadable_entries.is_empty() {
        // Completely clean backup for this folder!
        state.folders.remove(&key);
        state.last_good_sync_ts = Some(now);
        clear_cooldown_if_all_solved(&mut state);
        save_pc_state(&state);
        return;
    }

    // Partial backup: archive succeeded, but one or more non-empty files or subfolders were left out.
    let mut current_items: BTreeMap<String, (String, bool)> = BTreeMap::new();
    for rel in non_empty_skipped {
        current_items.insert(norm_item_key(&rel, false), (rel, false));
    }
    for rel in &outcome.unreadable_entries {
        current_items.insert(norm_item_key(rel, true), (rel.clone(), true));
    }

    let entry = state.folders.entry(key).or_insert_with(|| FolderProblemState {
        name: name.clone(),
        path: source_path.to_string(),
        ..Default::default()
    });
    entry.name = name;
    entry.path = source_path.to_string();
    entry.sync_fail = None;
    entry.waiting_move = None;

    // Per-file / per-subfolder clock: any previously skipped item that is NOT
    // skipped today is immediately cleared; items still skipped keep their clock.
    entry.skipped_items.retain(|k, _| current_items.contains_key(k));
    for (item_key, (display_path, is_dir)) in current_items {
        let reason = if is_dir {
            format!("unreadable subfolder {}", display_path)
        } else {
            format!("could not read {}", display_path)
        };
        match entry.skipped_items.get_mut(&item_key) {
            Some(existing) => {
                existing.display_path = display_path;
                existing.is_unreadable_dir = is_dir;
                let _ = existing.clock.record(now, &today, reason);
            }
            None => {
                entry.skipped_items.insert(
                    item_key,
                    SkippedItemClock {
                        display_path,
                        is_unreadable_dir: is_dir,
                        clock: ProblemClock::start(now, &today, reason),
                    },
                );
            }
        }
    }

    save_pc_state(&state);
}

/// Record a clean folder outcome (e.g., auto-restore succeeded).
pub fn record_folder_clean(source_path: &str) {
    let now = crate::config::now_unix_secs();
    let key = folder_state_key(source_path);
    let mut state = load_pc_state();
    state.folders.remove(&key);
    state.last_good_sync_ts = Some(now);
    clear_cooldown_if_all_solved(&mut state);
    save_pc_state(&state);
}

/// Record a whole-folder failure (e.g., auto-restore failed).
pub fn record_folder_fail(source_path: &str, reason: &str) {
    let now = crate::config::now_unix_secs();
    let today = crate::config::local_date_string(now);
    let key = folder_state_key(source_path);
    let name = folder_leaf(source_path);
    let mut state = load_pc_state();
    let entry = state.folders.entry(key).or_insert_with(|| FolderProblemState {
        name: name.clone(),
        path: source_path.to_string(),
        ..Default::default()
    });
    entry.name = name;
    entry.path = source_path.to_string();
    match &mut entry.sync_fail {
        Some(clk) => {
            let _ = clk.record(now, &today, reason.to_string());
        }
        None => entry.sync_fail = Some(ProblemClock::start(now, &today, reason.to_string())),
    }
    save_pc_state(&state);
}

/// Record a failed retry of a locked backup move under the ONE unified problem clock.
/// Skips writing to disk when nothing changed (e.g. repeated `load_config` calls on the same day).
pub fn record_folder_waiting(source_path: &str, seed_since: Option<u64>) {
    let now = crate::config::now_unix_secs();
    let today = crate::config::local_date_string(now);
    let key = folder_state_key(source_path);
    let name = folder_leaf(source_path);
    let reason = "cloud drive is locking the backup".to_string();
    let mut state = load_pc_state();
    let mut changed = false;
    let entry = state.folders.entry(key).or_insert_with(|| {
        changed = true;
        FolderProblemState {
            name: name.clone(),
            path: source_path.to_string(),
            ..Default::default()
        }
    });
    if entry.name != name {
        entry.name = name;
        changed = true;
    }
    if entry.path != source_path {
        entry.path = source_path.to_string();
        changed = true;
    }
    match &mut entry.waiting_move {
        Some(clk) => {
            if clk.record(now, &today, reason) {
                changed = true;
            }
        }
        None => {
            let mut clk = ProblemClock::start(now, &today, reason);
            if let Some(ts) = seed_since {
                if ts < now {
                    clk.first_seen_ts = ts;
                    let seed_day = crate::config::local_date_string(ts);
                    if seed_day != today {
                        clk.days = vec![seed_day, today];
                    }
                }
            }
            entry.waiting_move = Some(clk);
            changed = true;
        }
    }
    if changed {
        save_pc_state(&state);
    }
}

/// Clear only the locked-move waiting problem when the move succeeds.
pub fn clear_folder_waiting(source_path: &str) {
    let key = folder_state_key(source_path);
    let mut state = load_pc_state();
    let mut changed = false;
    if let Some(entry) = state.folders.get_mut(&key) {
        if entry.waiting_move.take().is_some() {
            changed = true;
        }
        if entry.is_empty() {
            state.folders.remove(&key);
        }
    }
    if changed {
        clear_cooldown_if_all_solved(&mut state);
        save_pc_state(&state);
    }
}

/// Clear all problem state for a folder (e.g., when removed or repaired).
pub fn clear_folder_problem(source_path: &str) {
    let key = folder_state_key(source_path);
    let mut state = load_pc_state();
    if state.folders.remove(&key).is_some() {
        clear_cooldown_if_all_solved(&mut state);
        save_pc_state(&state);
    }
}

// ==================== SHARED SYNC-STATUS.JSON ====================

pub fn status_path() -> PathBuf {
    crate::config::data_dir().join("sync-status.json")
}

pub fn write_status(ok: i32, fail: i32, restored: i32, names: &[String]) {
    let s = SyncStatus {
        last_sync: crate::synclog::timestamp(),
        ok,
        fail,
        restored,
        restored_names: names.join(", "),
    };
    if let Ok(data) = serde_json::to_string(&s) {
        // L6: atomic write (temp + rename) — a torn sync-status.json made the
        // health lamp read stale/default forever.
        let tmp = status_path().with_extension("json.tmp");
        if std::fs::write(&tmp, data).is_ok() {
            let _ = std::fs::rename(&tmp, status_path());
        }
    }
}

pub fn task_exists() -> bool {
    #[cfg(debug_assertions)]
    if let Some(st) = crate::config::test_os_seam::load() {
        return st.task_registered;
    }
    let output = std::process::Command::new("schtasks.exe")
        .args(["/Query", "/TN", "LRGEX-Restore-Rust", "/FO", "LIST"])
        .creation_flags(0x08000000u32)
        .output();
    match output {
        Ok(out) => out.status.success(),
        Err(_) => false,
    }
}

/// Is the task currently running? (M8: locale-INDEPENDENT — check the task's
/// running PID via XML-free query instead of parsing localized /V text.)
fn task_running() -> bool {
    let output = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            "(Get-ScheduledTask -TaskName 'LRGEX-Restore-Rust' -ErrorAction SilentlyContinue).State -eq 'Running'",
        ])
        .creation_flags(0x08000000u32)
        .output();
    if let Ok(out) = output {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_lowercase();
            return text == "true";
        }
    }
    let output = std::process::Command::new("schtasks.exe")
        .args(["/Query", "/TN", "LRGEX-Restore-Rust", "/FO", "LIST", "/V"])
        .creation_flags(0x08000000u32)
        .output();
    if let Ok(out) = output {
        if !out.status.success() {
            return false;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let t = line.trim();
            if t.to_lowercase().starts_with("status:") {
                return t.contains("Running");
            }
        }
    }
    false
}

/// Parse `"2026-08-04 06:41:23 AM"` (local time) into Unix epoch seconds.
pub fn parse_sync_timestamp(ts: &str) -> Option<u64> {
    use chrono::{Local, NaiveDateTime, TimeZone};
    let naive = NaiveDateTime::parse_from_str(ts.trim(), "%Y-%m-%d %I:%M:%S %p").ok()?;
    let dt = Local.from_local_datetime(&naive).earliest()?;
    u64::try_from(dt.timestamp()).ok()
}

/// Format a Unix timestamp for the health bar:
/// - Same local calendar day as `now`: `"6:41 AM"` (identical to 1.7.5).
/// - Any other day in the same year: `"Jun 1, 6:41 AM"`.
/// - Any other year: `"Jun 1, 2025, 6:41 AM"`.
pub fn friendly_time_for_unix(ts: u64, now: u64) -> String {
    use chrono::Datelike;
    let dt = crate::config::local_datetime_for_unix(ts);
    let now_dt = crate::config::local_datetime_for_unix(now);
    let time_raw = dt.format("%I:%M %p").to_string();
    let time_str = time_raw.strip_prefix('0').unwrap_or(&time_raw);
    if dt.date_naive() == now_dt.date_naive() {
        time_str.to_string()
    } else if dt.year() == now_dt.year() {
        format!("{}, {}", dt.format("%b %-d"), time_str)
    } else {
        format!("{}, {}", dt.format("%b %-d, %Y"), time_str)
    }
}

/// Format a Unix timestamp as a concise calendar date (e.g. `"Jun 1, 2026"`).
pub fn friendly_date_for_unix(ts: u64) -> String {
    let dt = crate::config::local_datetime_for_unix(ts);
    dt.format("%b %-d, %Y").to_string()
}

fn format_name_list(items: &[String]) -> String {
    if items.len() <= 3 {
        items.join(", ")
    } else {
        format!("{}, and {} more", items[..3].join(", "), items.len() - 3)
    }
}

fn summarize_folder_problem(
    name: &str,
    path: &str,
    fp: &FolderProblemState,
    now: u64,
    limit_days: i64,
) -> Option<FolderProblemSummary> {
    let mut best_overdue: Option<FolderProblemSummary> = None;
    let mut best_pending: Option<FolderProblemSummary> = None;

    // 1. Waiting on a locked backup move
    if let Some(ref clk) = fp.waiting_move {
        let overdue = clk.is_overdue(now, limit_days);
        let summary = FolderProblemSummary {
            name: name.to_string(),
            path: path.to_string(),
            overdue,
            kind: ProblemKind::WaitingMove,
            reason: "cloud drive is locking the backup".into(),
            skipped_names: vec![],
            unreadable_dirs: vec![],
            first_seen_ts: clk.first_seen_ts,
            distinct_days: clk.days.len(),
        };
        if overdue {
            best_overdue = Some(summary);
        } else {
            best_pending = Some(summary);
        }
    }

    // 2. Whole-folder sync failure
    if let Some(ref clk) = fp.sync_fail {
        let overdue = clk.is_overdue(now, limit_days);
        let reason = if clk.last_reason.is_empty() {
            "backup failed".to_string()
        } else {
            clk.last_reason.clone()
        };
        let summary = FolderProblemSummary {
            name: name.to_string(),
            path: path.to_string(),
            overdue,
            kind: ProblemKind::SyncFailed,
            reason,
            skipped_names: vec![],
            unreadable_dirs: vec![],
            first_seen_ts: clk.first_seen_ts,
            distinct_days: clk.days.len(),
        };
        if overdue && best_overdue.is_none() {
            best_overdue = Some(summary);
        } else if !overdue && best_pending.is_none() {
            best_pending = Some(summary);
        }
    }

    // 3. Per-file skipped items & unreadable subfolders
    let mut overdue_files = Vec::new();
    let mut overdue_dirs = Vec::new();
    let mut pending_files = Vec::new();
    let mut pending_dirs = Vec::new();
    let mut overdue_first = u64::MAX;
    let mut overdue_days = 0usize;
    let mut pending_first = u64::MAX;
    let mut pending_days = 0usize;

    for item in fp.skipped_items.values() {
        if item.clock.is_overdue(now, limit_days) {
            overdue_first = overdue_first.min(item.clock.first_seen_ts);
            overdue_days = overdue_days.max(item.clock.days.len());
            if item.is_unreadable_dir {
                overdue_dirs.push(item.display_path.clone());
            } else {
                overdue_files.push(item.display_path.clone());
            }
        } else {
            pending_first = pending_first.min(item.clock.first_seen_ts);
            pending_days = pending_days.max(item.clock.days.len());
            if item.is_unreadable_dir {
                pending_dirs.push(item.display_path.clone());
            } else {
                pending_files.push(item.display_path.clone());
            }
        }
    }

    if (!overdue_files.is_empty() || !overdue_dirs.is_empty()) && best_overdue.is_none() {
        let (kind, reason) = if !overdue_dirs.is_empty() && overdue_files.is_empty() {
            (
                ProblemKind::UnreadableSubfolder,
                format!(
                    "backed up, but not completely — could not open subfolder {}",
                    format_name_list(&overdue_dirs)
                ),
            )
        } else if overdue_dirs.is_empty() {
            (
                ProblemKind::SkippedFiles,
                format!(
                    "backed up, but not completely — could not read {}",
                    format_name_list(&overdue_files)
                ),
            )
        } else {
            (
                ProblemKind::SkippedFiles,
                format!(
                    "backed up, but not completely — could not read {} and subfolder {}",
                    format_name_list(&overdue_files),
                    format_name_list(&overdue_dirs)
                ),
            )
        };
        best_overdue = Some(FolderProblemSummary {
            name: name.to_string(),
            path: path.to_string(),
            overdue: true,
            kind,
            reason,
            skipped_names: overdue_files,
            unreadable_dirs: overdue_dirs,
            first_seen_ts: overdue_first,
            distinct_days: overdue_days,
        });
    } else if (!pending_files.is_empty() || !pending_dirs.is_empty()) && best_pending.is_none() {
        let (kind, reason) = if !pending_dirs.is_empty() && pending_files.is_empty() {
            (
                ProblemKind::UnreadableSubfolder,
                format!(
                    "could not open subfolder {} — will try again",
                    format_name_list(&pending_dirs)
                ),
            )
        } else {
            let mut all = pending_files.clone();
            for d in &pending_dirs {
                all.push(format!("subfolder {}", d));
            }
            (
                ProblemKind::SkippedFiles,
                format!("could not read {} — will try again", format_name_list(&all)),
            )
        };
        best_pending = Some(FolderProblemSummary {
            name: name.to_string(),
            path: path.to_string(),
            overdue: false,
            kind,
            reason,
            skipped_names: pending_files,
            unreadable_dirs: pending_dirs,
            first_seen_ts: pending_first,
            distinct_days: pending_days,
        });
    }

    best_overdue.or(best_pending)
}

fn short_reason_for_summary(p: &FolderProblemSummary) -> String {
    match p.kind {
        ProblemKind::WaitingMove => "cloud drive is locking the backup".into(),
        ProblemKind::SyncFailed => p.reason.clone(),
        ProblemKind::SkippedFiles => {
            if !p.skipped_names.is_empty() {
                format!("could not read {}", format_name_list(&p.skipped_names))
            } else {
                p.reason.clone()
            }
        }
        ProblemKind::UnreadableSubfolder => {
            if !p.unreadable_dirs.is_empty() {
                format!("unreadable subfolder {}", format_name_list(&p.unreadable_dirs))
            } else {
                p.reason.clone()
            }
        }
    }
}

pub fn get_health() -> HealthResult {
    let ev = get_health_detailed();
    HealthResult {
        status: ev.status,
        label: ev.label,
        reason: ev.reason,
    }
}

pub(crate) fn get_health_detailed() -> HealthEvaluation {
    evaluate_health_detailed(task_exists(), task_running())
}

#[cfg(test)]
pub(crate) fn evaluate_health(task_registered: bool, task_is_running: bool) -> HealthResult {
    let ev = evaluate_health_detailed(task_registered, task_is_running);
    HealthResult {
        status: ev.status,
        label: ev.label,
        reason: ev.reason,
    }
}

/// ONE unified health evaluator used by the GUI window, Backup Health Check,
/// CLI `lr status`, and background `-sync` Windows notifications.
pub(crate) fn evaluate_health_detailed(
    task_registered: bool,
    task_is_running: bool,
) -> HealthEvaluation {
    let cfg = crate::config::load_config();
    let limit_secs = problem_limit_secs(cfg.max_versions, cfg.sync_interval_minutes);
    let limit_days = problem_limit_days(cfg.max_versions, cfg.sync_interval_minutes);
    let stale_limit_secs = stale_backup_limit_secs(cfg.max_versions, cfg.sync_interval_minutes);

    let mk = |status: &str, label: String| HealthEvaluation {
        status: status.into(),
        label,
        reason: String::new(),
        limit_secs,
        stale_backup: false,
        overdue_problems: vec![],
        pending_problems: vec![],
    };

    if cfg.unread {
        return mk("RED", crate::config::unread_label().into());
    }
    let total = cfg.junctions.len();
    if total == 0 {
        if !task_registered {
            return mk("RED", "Protection off • will resume on next launch".into());
        }
        if task_is_running {
            return mk("AMBER", "Protecting your folders…".into());
        }
        return mk("GREEN", "Ready — add a folder to start backing up".into());
    }

    let now = crate::config::now_unix_secs();
    let pc_state = load_pc_state();
    let active_keys: BTreeSet<String> = cfg
        .junctions
        .iter()
        .map(|j| folder_state_key(&j.source_path))
        .collect();

    let mut overdue_problems: Vec<FolderProblemSummary> = Vec::new();
    let mut pending_problems: Vec<FolderProblemSummary> = Vec::new();
    let mut waiting_total = 0usize;

    for j in &cfg.junctions {
        let key = folder_state_key(&j.source_path);
        let name = folder_leaf(&j.source_path);
        let live_waiting =
            crate::config::pending_move_for_junction(&j.source_path, j.volume_id.as_deref())
                .is_some();
        if live_waiting {
            waiting_total += 1;
        }

        let mut fp = pc_state.folders.get(&key).cloned().unwrap_or_else(|| {
            FolderProblemState {
                name: name.clone(),
                path: j.source_path.clone(),
                ..Default::default()
            }
        });
        if !live_waiting {
            // Live move already resolved -> never hold a stale waiting_move clock.
            fp.waiting_move = None;
        } else if fp.waiting_move.is_none() {
            // Seeded config waiting_since without a recorded PC retry yet -> Day 1 (AMBER).
            let ts = j.waiting_since.unwrap_or(now).min(now);
            let day = crate::config::local_date_string(ts);
            fp.waiting_move = Some(ProblemClock::start(
                ts,
                &day,
                "cloud drive is locking the backup".into(),
            ));
        }

        if let Some(summary) = summarize_folder_problem(&name, &j.source_path, &fp, now, limit_days)
        {
            if summary.overdue {
                overdue_problems.push(summary);
            } else {
                pending_problems.push(summary);
            }
        }
    }

    // Even when the scheduled task is missing or currently running, keep
    // `overdue_problems` and `pending_problems` populated so `lr status` and
    // Backup Health Check always report every folder problem truthfully.
    if !task_registered {
        return HealthEvaluation {
            status: "RED".into(),
            label: "Protection off • will resume on next launch".into(),
            reason: String::new(),
            limit_secs,
            stale_backup: false,
            overdue_problems,
            pending_problems,
        };
    }
    if task_is_running {
        return HealthEvaluation {
            status: "AMBER".into(),
            label: "Protecting your folders…".into(),
            reason: String::new(),
            limit_secs,
            stale_backup: false,
            overdue_problems,
            pending_problems,
        };
    }

    // Determine this PC's last good backup timestamp.
    // Falls back to sync-status.json ONLY when this PC has no local record yet
    // (freshly upgraded 1.7.5 customer or tests that seed sync-status.json directly).
    let last_status = std::fs::read_to_string(status_path())
        .ok()
        .and_then(|data| serde_json::from_str::<SyncStatus>(&data).ok());
    let has_pc_history = pc_state.last_good_sync_ts.is_some()
        || pc_state.folders.keys().any(|k| active_keys.contains(k));
    let last_good_ts = pc_state.last_good_sync_ts.or_else(|| {
        if !has_pc_history {
            last_status
                .as_ref()
                .and_then(|s| parse_sync_timestamp(&s.last_sync))
        } else {
            None
        }
    });

    // Legacy sync-status.json fail fallback ONLY when this PC has no per-PC record at all.
    if !has_pc_history
        && overdue_problems.is_empty()
        && pending_problems.is_empty()
        && last_status.as_ref().is_some_and(|s| s.fail > 0)
    {
        let fail_n = last_status.as_ref().map(|s| s.fail).unwrap_or(1);
        return HealthEvaluation {
            status: "AMBER".into(),
            label: format!(
                "⏳ {} {} failed — will try again on next backup",
                fail_n,
                if fail_n == 1 { "folder" } else { "folders" }
            ),
            reason: String::new(),
            limit_secs,
            stale_backup: false,
            overdue_problems,
            pending_problems,
        };
    }

    // 1. Overdue active problem (>= limit AND >= 2 distinct days) -> RED!
    if !overdue_problems.is_empty() {
        let label = if overdue_problems.len() == 1 {
            let p = &overdue_problems[0];
            match p.kind {
                ProblemKind::WaitingMove => format!(
                    "⚠ {} not backed up — cloud drive is locking the backup",
                    p.name
                ),
                ProblemKind::SyncFailed => format!("⚠ {} failed — {}", p.name, p.reason),
                ProblemKind::SkippedFiles => format!(
                    "⚠ {} incomplete — could not read {}",
                    p.name,
                    format_name_list(&p.skipped_names)
                ),
                ProblemKind::UnreadableSubfolder => format!(
                    "⚠ {} incomplete — unreadable subfolder {}",
                    p.name,
                    format_name_list(&p.unreadable_dirs)
                ),
            }
        } else {
            let names: Vec<String> = overdue_problems.iter().map(|p| p.name.clone()).collect();
            format!(
                "⚠ {} folders need attention: {} — open Tools → Junction Health Check",
                overdue_problems.len(),
                format_name_list(&names)
            )
        };
        return HealthEvaluation {
            status: "RED".into(),
            label,
            reason: String::new(),
            limit_secs,
            stale_backup: false,
            overdue_problems,
            pending_problems,
        };
    }

    // 2. Active problem still within Day 1 / under limit / 1 day -> AMBER (will try again, quiet!)
    if !pending_problems.is_empty() {
        let label = if waiting_total > 0 && waiting_total == pending_problems.len() {
            "Waiting — cloud drive is locking the backup, will try again".into()
        } else if pending_problems.len() == 1 {
            let p = &pending_problems[0];
            format!(
                "⏳ {}: {} — will try again",
                p.name,
                short_reason_for_summary(p)
            )
        } else {
            format!(
                "⏳ {} folders had a problem — will try again",
                pending_problems.len()
            )
        };
        return HealthEvaluation {
            status: "AMBER".into(),
            label,
            reason: String::new(),
            limit_secs,
            stale_backup: false,
            overdue_problems,
            pending_problems,
        };
    }

    // 3. No active problems: check last good backup age!
    let Some(good_ts) = last_good_ts else {
        return HealthEvaluation {
            status: "AMBER".into(),
            label: "Starting up — preparing your first backup".into(),
            reason: String::new(),
            limit_secs,
            stale_backup: false,
            overdue_problems,
            pending_problems,
        };
    };

    // Older than max(problem_limit, 2 * interval) with zero failed tries -> NEVER GREEN!
    if now.saturating_sub(good_ts) > stale_limit_secs {
        return HealthEvaluation {
            status: "AMBER".into(),
            label: format!(
                "⏳ Last backup: {} — waiting for next backup",
                friendly_date_for_unix(good_ts)
            ),
            reason: String::new(),
            limit_secs,
            stale_backup: true,
            overdue_problems,
            pending_problems,
        };
    }

    // 4. Clean & fresh! Preserve exact 1.7.5 restored / protected texts.
    if let Some(ref s) = last_status {
        if s.restored > 0 && s.fail == 0 {
            return HealthEvaluation {
                status: "GREEN".into(),
                label: format!(
                    "✔ Restored {} {} • auto-restored: {}",
                    s.restored,
                    if s.restored == 1 { "folder" } else { "folders" },
                    s.restored_names
                ),
                reason: String::new(),
                limit_secs,
                stale_backup: false,
                overdue_problems,
                pending_problems,
            };
        }
    }

    let protected_count = total.saturating_sub(waiting_total);
    HealthEvaluation {
        status: "GREEN".into(),
        label: format!(
            "✔ {} {} protected • {}",
            protected_count,
            if protected_count == 1 {
                "folder"
            } else {
                "folders"
            },
            friendly_time_for_unix(good_ts, now)
        ),
        reason: String::new(),
        limit_secs,
        stale_backup: false,
        overdue_problems,
        pending_problems,
    }
}

// ==================== BACKGROUND -SYNC NOTIFICATION ENGINE ====================

/// Build the combined customer-facing title and body for ONE Windows notification.
pub fn build_notification_text(overdue: &[FolderProblemSummary]) -> (String, String) {
    if overdue.len() == 1 {
        let p = &overdue[0];
        let title = format!("Backup problem: {}", p.name);
        let body = match p.kind {
            ProblemKind::WaitingMove => format!(
                "{} is not being backed up because your cloud drive is locking the backup. Click to open LRGEX Restore.",
                p.name
            ),
            ProblemKind::SyncFailed => format!(
                "{} could not be backed up ({}). Click to open LRGEX Restore.",
                p.name, p.reason
            ),
            ProblemKind::SkippedFiles => format!(
                "{} was backed up, but not completely — could not read {}. Close the app using it or add an exclusion. Click to open LRGEX Restore.",
                p.name,
                format_name_list(&p.skipped_names)
            ),
            ProblemKind::UnreadableSubfolder => format!(
                "{} was backed up, but not completely — could not open subfolder {}. Check permissions or add an exclusion. Click to open LRGEX Restore.",
                p.name,
                format_name_list(&p.unreadable_dirs)
            ),
        };
        return (title, body);
    }

    let title = format!(
        "Backup problem: {} folders need attention",
        overdue.len()
    );
    let mut parts: Vec<String> = overdue
        .iter()
        .take(4)
        .map(|p| format!("{} ({})", p.name, short_reason_for_summary(p)))
        .collect();
    if overdue.len() > 4 {
        parts.push(format!("and {} more", overdue.len() - 4));
    }
    let body = format!("{}. Click to open LRGEX Restore.", parts.join("; "));
    (title, body)
}

/// Called ONLY after a background `-sync` run finishes.
/// - Never notifies while the GUI window is open.
/// - Never notifies on Day 1 / AMBER / PC-off / all-good / solved.
/// - Combines all overdue problem folders into ONE Windows notification.
/// - Repeats at most once every 7 days until solved.
pub fn maybe_notify_after_background_sync() {
    if crate::notify::is_gui_window_open() {
        return;
    }

    let eval = evaluate_health_detailed(true, false);
    if eval.overdue_problems.is_empty() {
        return;
    }

    let now = crate::config::now_unix_secs();
    let mut state = load_pc_state();
    if let Some(last) = state.last_notified_ts {
        if now >= last && now.saturating_sub(last) < WEEKLY_REMINDER_SECS {
            return;
        }
        if now < last {
            // Clock moved backwards: clamp to now so we don't spam every tick.
            state.last_notified_ts = Some(now);
            save_pc_state(&state);
            return;
        }
    }

    let (title, body) = build_notification_text(&eval.overdue_problems);
    match crate::notify::send_backup_problem_toast(&title, &body) {
        Ok(()) => {
            state.last_notified_ts = Some(now);
            save_pc_state(&state);
            crate::synclog::write(&format!("[NOTIFY] Sent notification: {} — {}", title, body));
        }
        Err(err) => {
            crate::synclog::write(&format!("[NOTIFY-FAIL] Could not send notification: {}", err));
        }
    }
}

#[cfg(test)]
pub(crate) fn run_background_sync_for_test() -> crate::ops::SyncReport {
    let report = crate::ops::sync_all(false);
    if !report.aborted {
        maybe_notify_after_background_sync();
    }
    report
}
