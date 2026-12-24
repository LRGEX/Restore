use serde::{Serialize, Deserialize};
use std::path::PathBuf;
use std::os::windows::process::CommandExt;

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

pub fn status_path() -> PathBuf {
    crate::config::data_dir().join("sync-status.json")
}

pub fn write_status(ok: i32, fail: i32, restored: i32, names: &[String]) {
    let s = SyncStatus {
        last_sync: crate::synclog::timestamp(),
        ok, fail, restored,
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
        .args(&["/Query", "/TN", "LRGEX-Restore-Rust", "/FO", "LIST"])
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
    // PowerShell resolves the locale-independent LastTaskResult/State via COM:
    // faster and reliable on non-English Windows. Fall back to the old parse.
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-Command",
            "(Get-ScheduledTask -TaskName 'LRGEX-Restore-Rust' -ErrorAction SilentlyContinue).State -eq 'Running'"])
        .creation_flags(0x08000000u32)
        .output();
    if let Ok(out) = output {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_lowercase();
            return text == "true";
        }
    }
    // Fallback: legacy localized parse (English Windows) — best effort.
    let output = std::process::Command::new("schtasks.exe")
        .args(&["/Query", "/TN", "LRGEX-Restore-Rust", "/FO", "LIST", "/V"])
        .creation_flags(0x08000000u32)
        .output();
    if let Ok(out) = output {
        if !out.status.success() { return false; }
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

fn friendly_time(ts: &str) -> String {
    // stored format: "2026-08-04 06:41:23 AM" -> "6:41 AM"
    let parts: Vec<&str> = ts.split_whitespace().collect();
    if parts.len() >= 3 {
        let mut segs = parts[1].split(':');
        if let (Some(h), Some(m)) = (segs.next(), segs.next()) {
            let h = h.trim_start_matches('0');
            let h = if h.is_empty() { "12" } else { h };
            return format!("{}:{} {}", h, m, parts[2]);
        }
    }
    ts.to_string()
}

/// After this many seconds of waiting on a locked backup move, the health light
/// turns RED so the user knows those folders are not being backed up.
pub const WAITING_WARN_SECS: u64 = 24 * 3600;

pub fn get_health() -> HealthResult {
    evaluate_health(task_exists(), task_running())
}

pub(crate) fn evaluate_health(task_registered: bool, task_is_running: bool) -> HealthResult {
    let cfg = crate::config::load_config();
    if cfg.unread {
        return HealthResult {
            status: "RED".into(),
            label: crate::config::unread_label().into(),
            reason: String::new(),
        };
    }

    // 1. Task not registered = RED (sync will not run automatically)
    if !task_registered {
        return HealthResult {
            status: "RED".into(),
            label: "Protection off • will resume on next launch".into(),
            reason: String::new(),
        };
    }

    // 2. Task running right now = AMBER
    if task_is_running {
        return HealthResult {
            status: "AMBER".into(),
            label: "Protecting your folders…".into(),
            reason: String::new(),
        };
    }

    let total = cfg.junctions.len();

    // 2.5. No folders added yet = truthful ready state (never fake "preparing first backup")
    if total == 0 {
        return HealthResult {
            status: "GREEN".into(),
            label: "Ready — add a folder to start backing up".into(),
            reason: String::new(),
        };
    }

    // Count folders currently waiting on a locked backup move using the ONE shared check.
    let now = crate::config::now_unix_secs();
    let mut waiting_count = 0usize;
    let mut overdue_count = 0usize;
    for j in &cfg.junctions {
        if crate::config::pending_move_for_junction(&j.source_path, j.volume_id.as_deref()).is_some() {
            waiting_count += 1;
            let elapsed = j.waiting_since.map(|ts| now.saturating_sub(ts)).unwrap_or(0);
            if elapsed >= WAITING_WARN_SECS {
                overdue_count += 1;
            }
        }
    }
    let protected_count = total.saturating_sub(waiting_count);

    // 3. Read last sync status
    let last_status = std::fs::read_to_string(status_path())
        .ok()
        .and_then(|data| serde_json::from_str::<SyncStatus>(&data).ok());

    let fail_count = last_status.as_ref().map(|s| s.fail).unwrap_or(0);

    // 3a. Any folder waiting >= 24h OR a real failed sync = RED (never hidden by good syncs on other folders)
    if fail_count > 0 && overdue_count > 0 {
        return HealthResult {
            status: "RED".into(),
            label: format!(
                "⚠ Needs attention • {} {} failed, {} not backed up — cloud drive is locking the backup",
                fail_count,
                if fail_count == 1 { "folder" } else { "folders" },
                overdue_count,
            ),
            reason: String::new(),
        };
    }
    if overdue_count > 0 {
        return HealthResult {
            status: "RED".into(),
            label: format!(
                "⚠ Needs attention • {} {} not backed up — cloud drive is locking the backup",
                overdue_count,
                if overdue_count == 1 { "folder" } else { "folders" },
            ),
            reason: String::new(),
        };
    }
    if fail_count > 0 {
        return HealthResult {
            status: "RED".into(),
            label: format!(
                "⚠ Needs attention • {} {} failed",
                fail_count,
                if fail_count == 1 { "folder" } else { "folders" }
            ),
            reason: String::new(),
        };
    }

    // 3b. Every folder is waiting (< 24h): never say folders are protected, keep non-alarming AMBER.
    if waiting_count > 0 && protected_count == 0 {
        return HealthResult {
            status: "AMBER".into(),
            label: "Waiting — cloud drive is locking the backup".into(),
            reason: String::new(),
        };
    }

    if let Some(s) = last_status {
        if s.restored > 0 {
            return HealthResult {
                status: "GREEN".into(),
                label: format!(
                    "✔ Restored {} {} • auto-restored: {}",
                    s.restored,
                    if s.restored == 1 { "folder" } else { "folders" },
                    s.restored_names
                ),
                reason: String::new(),
            };
        }
        // Counts the list as it is now, without folders that wait on a locked backup move.
        // Not `s.ok`: that is the last backup, which still had a folder removed since then.
        return HealthResult {
            status: "GREEN".into(),
            label: format!(
                "✔ {} {} protected • {}",
                protected_count,
                if protected_count == 1 { "folder" } else { "folders" },
                friendly_time(&s.last_sync)
            ),
            reason: String::new(),
        };
    }

    // 4. Task registered but hasn't run yet = AMBER (not green!)
    HealthResult {
        status: "AMBER".into(),
        label: "Starting up — preparing your first backup".into(),
        reason: String::new(),
    }
}

#[cfg(test)]
pub(crate) fn set_test_pc_state_dir(_dir: Option<PathBuf>) {}

#[cfg(test)]
pub(crate) fn set_test_window_open(_open: Option<bool>) {}

#[cfg(test)]
pub(crate) fn take_test_notifications() -> Vec<(String, String)> {
    Vec::new()
}

#[cfg(test)]
pub(crate) fn run_background_sync_for_test() -> crate::ops::SyncReport {
    // On 687dbb7, background -sync simply runs sync_all(false) with no notification logic.
    crate::ops::sync_all(false)
}
