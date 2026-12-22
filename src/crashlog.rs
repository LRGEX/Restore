//! Crash forensics — "never suffer a mystery crash again".
//!
//! The app uses the Windows GUI subsystem (no console), so Rust's runtime
//! messages ("thread has overflowed its stack", abort details) were printed
//! into an invisible void — during the v1.6.1 stack-overflow hunt, the killer
//! clue existed on stderr the entire time but nobody could see it.
//!
//! This module redirects the process stderr into `.lrgex/stderr.log` so every
//! runtime-level failure leaves a written trace, preserves the last real crash
//! in `.lrgex/stderr-last-crash.log` before clearing `stderr.log`, and stamps
//! the app version into every sync cycle so logs are build-attributable forever.

use std::path::{Path, PathBuf};

fn is_launch_header_line(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("=== LRGEX Restore v") && t.ends_with("===")
}

/// True when `content` contains any non-empty line besides launch header banners.
fn has_crash_content(content: &str) -> bool {
    content
        .lines()
        .any(|line| !line.trim().is_empty() && !is_launch_header_line(line))
}

/// Prepare `<dir>/stderr.log` for a new launch:
/// - If the existing `stderr.log` holds more than the launch start line(s),
///   **copy** it to `<dir>/stderr-last-crash.log` (single file, replaced by the
///   next real crash). Uses copy — never rename — because an open GUI window
///   holds `stderr.log` open while a scheduled `-sync` starts.
/// - If the copy fails, do NOT clear the old text; append `header_line` instead.
/// - An empty or start-line-only `stderr.log` never replaces `stderr-last-crash.log`.
pub(crate) fn prepare_stderr_log(dir: &Path, header_line: &str) -> PathBuf {
    let stderr_path = dir.join("stderr.log");
    let crash_path = dir.join("stderr-last-crash.log");

    let mut append_instead_of_clear = false;
    match std::fs::read(&stderr_path) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            if has_crash_content(&text) && std::fs::copy(&stderr_path, &crash_path).is_err() {
                append_instead_of_clear = true;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            // File exists but couldn't be read — append rather than risk losing a crash trace.
            append_instead_of_clear = true;
        }
    }

    if append_instead_of_clear {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&stderr_path)
        {
            use std::io::Write;
            let _ = f.write_all(header_line.as_bytes());
        }
    } else {
        let _ = std::fs::write(&stderr_path, header_line);
    }

    stderr_path
}

/// Redirect process stderr (C runtime + Rust std) to `<data_dir>/stderr.log`.
/// Startup-only, before threads spawn — the safe window for handle redirection.
pub fn capture_stderr() {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_APPEND_DATA, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_ALWAYS,
        };
        use std::os::windows::ffi::OsStrExt;

        let header = format!(
            "=== LRGEX Restore v{} launched at {} ===\r\n",
            env!("CARGO_PKG_VERSION"),
            crate::synclog::timestamp()
        );
        let path = prepare_stderr_log(&crate::config::data_dir(), &header);
        let wide: Vec<u16> = std::ffi::OsStr::new(&path)
            .encode_wide().chain(std::iter::once(0)).collect();
        unsafe {
            let handle = CreateFileW(
                wide.as_ptr(),
                FILE_APPEND_DATA,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_ALWAYS,
                0,
                0 as HANDLE,
            );
            if handle != -1isize as HANDLE {
                SetStdHandle(STD_ERROR_HANDLE, handle);
            }
        }
    }
}

/// One-line header for every sync cycle — build-attributable logs forever.
pub fn version_stamp() -> String {
    format!("LRGEX Restore v{}", env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "lrgex_crashlog_{}_{}_{}",
                tag,
                std::process::id(),
                n
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn test_prepare_stderr_log_preserves_real_crash_and_ignores_empty_or_header_only() {
        let td = TempDir::new("preserve");
        let stderr_path = td.0.join("stderr.log");
        let crash_path = td.0.join("stderr-last-crash.log");

        // 1. Seed stderr.log with a real crash trace
        let crash_one = "=== LRGEX Restore v1.7.5 launched at 2026-12-22 09:00:00 AM ===\r\nthread 'main' has overflowed its stack\r\n";
        std::fs::write(&stderr_path, crash_one).unwrap();

        let h2 = "=== LRGEX Restore v1.7.5 launched at 2026-12-22 09:05:00 AM ===\r\n";
        prepare_stderr_log(&td.0, h2);
        assert_eq!(std::fs::read_to_string(&crash_path).unwrap(), crash_one);
        assert_eq!(std::fs::read_to_string(&stderr_path).unwrap(), h2);

        // 2. Start-line-only stderr.log must NOT replace stderr-last-crash.log
        let h3 = "=== LRGEX Restore v1.7.5 launched at 2026-12-22 09:10:00 AM ===\r\n";
        prepare_stderr_log(&td.0, h3);
        assert_eq!(std::fs::read_to_string(&crash_path).unwrap(), crash_one);
        assert_eq!(std::fs::read_to_string(&stderr_path).unwrap(), h3);

        // 3. Empty stderr.log must NOT replace stderr-last-crash.log
        std::fs::write(&stderr_path, "").unwrap();
        let h4 = "=== LRGEX Restore v1.7.5 launched at 2026-12-22 09:15:00 AM ===\r\n";
        prepare_stderr_log(&td.0, h4);
        assert_eq!(std::fs::read_to_string(&crash_path).unwrap(), crash_one);

        // 4. Next real crash replaces the single kept stderr-last-crash.log
        let crash_two = format!("{}fatal runtime error: abort\r\n", h4);
        std::fs::write(&stderr_path, &crash_two).unwrap();
        let h5 = "=== LRGEX Restore v1.7.5 launched at 2026-12-22 09:20:00 AM ===\r\n";
        prepare_stderr_log(&td.0, h5);
        assert_eq!(std::fs::read_to_string(&crash_path).unwrap(), crash_two);
        assert_eq!(std::fs::read_to_string(&stderr_path).unwrap(), h5);
    }

    #[test]
    #[cfg(windows)]
    fn test_prepare_stderr_log_copies_while_open_and_appends_if_copy_fails() {
        use std::os::windows::fs::OpenOptionsExt;

        // Part A: open GUI window holds stderr.log with FILE_SHARE_READ | FILE_SHARE_WRITE (no DELETE).
        // Copy (not rename) must still succeed and keep the crash trace.
        {
            let td = TempDir::new("held_open");
            let stderr_path = td.0.join("stderr.log");
            let crash_path = td.0.join("stderr-last-crash.log");
            let crash = "=== LRGEX Restore v1.7.5 launched at 2026-12-22 09:00:00 AM ===\r\npanic: boom\r\n";
            std::fs::write(&stderr_path, crash).unwrap();

            // 0x1 | 0x2 = FILE_SHARE_READ | FILE_SHARE_WRITE (no FILE_SHARE_DELETE)
            let _held = std::fs::OpenOptions::new()
                .append(true)
                .share_mode(0x1 | 0x2)
                .open(&stderr_path)
                .unwrap();

            let h_next = "=== LRGEX Restore v1.7.5 launched at 2026-12-22 09:01:00 AM ===\r\n";
            prepare_stderr_log(&td.0, h_next);
            assert_eq!(std::fs::read_to_string(&crash_path).unwrap(), crash);
        }

        // Part B: if copying to stderr-last-crash.log fails, do NOT clear old text — append instead.
        {
            let td = TempDir::new("copy_fails");
            let stderr_path = td.0.join("stderr.log");
            let crash_path = td.0.join("stderr-last-crash.log");
            let crash = "=== LRGEX Restore v1.7.5 launched at 2026-12-22 09:00:00 AM ===\r\nstack overflow details\r\n";
            std::fs::write(&stderr_path, crash).unwrap();
            // Pre-create a directory at stderr-last-crash.log so std::fs::copy fails deterministically
            std::fs::create_dir_all(&crash_path).unwrap();

            let h_next = "=== LRGEX Restore v1.7.5 launched at 2026-12-22 09:02:00 AM ===\r\n";
            prepare_stderr_log(&td.0, h_next);
            let after = std::fs::read_to_string(&stderr_path).unwrap();
            assert!(
                after.contains("stack overflow details") && after.contains(h_next),
                "copy failure must append instead of clearing old crash: {}",
                after
            );
        }
    }
}
