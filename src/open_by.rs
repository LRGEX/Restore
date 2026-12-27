//! Which programs have a folder open, so a restore that Windows refuses can name them.

use std::path::Path;

/// Names of the other programs that have `dir`, or anything inside it, open right now.
/// Read-only, never follows a link, and stops after 3 seconds. Empty when Windows does not say.
#[cfg(windows)]
fn programs_with_open(dir: &Path) -> Vec<String> {
    let start = std::time::Instant::now();
    let own = std::process::id();
    let mut pids = std::collections::BTreeSet::new();
    let root_is_real_dir = std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir());
    let mut todo = std::collections::VecDeque::from([(dir.to_path_buf(), root_is_real_dir)]);
    while let Some((path, is_real_dir)) = todo.pop_front() {
        if start.elapsed().as_secs() >= 3 {
            break;
        }
        pids.extend(pids_with_open(&path).into_iter().filter(|p| *p != own));
        if is_real_dir {
            if let Ok(entries) = std::fs::read_dir(&path) {
                for e in entries.flatten() {
                    let child_is_real_dir = e.file_type().is_ok_and(|t| t.is_dir());
                    todo.push_back((e.path(), child_is_real_dir));
                }
            }
        }
    }
    let mut names: Vec<String> = pids
        .into_iter()
        .filter_map(program_name)
        .filter(|n| !n.is_empty())
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    names
}

#[cfg(not(windows))]
fn programs_with_open(_dir: &Path) -> Vec<String> {
    Vec::new()
}

/// The programs that have exactly this file or folder open.
#[cfg(windows)]
fn pids_with_open(path: &Path) -> Vec<u32> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    };

    #[repr(C)]
    struct IoStatusBlock {
        status: *mut std::ffi::c_void,
        information: usize,
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn NtQueryInformationFile(
            file: *mut std::ffi::c_void,
            io_status: *mut IoStatusBlock,
            info: *mut std::ffi::c_void,
            length: u32,
            class: i32,
        ) -> i32;
    }
    const FILE_PROCESS_IDS_USING_FILE_INFORMATION: i32 = 47;

    // Reading only the attributes works also when another program has locked the file,
    // and never downloads a cloud file.
    let Ok(file) = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    else {
        return Vec::new();
    };
    // Layout: the number of ids, then the ids, each as wide as a pointer.
    let mut buf = [0usize; 512];
    let mut io_status = IoStatusBlock { status: std::ptr::null_mut(), information: 0 };
    let status = unsafe {
        NtQueryInformationFile(
            file.as_raw_handle() as *mut std::ffi::c_void,
            &mut io_status,
            buf.as_mut_ptr() as *mut std::ffi::c_void,
            std::mem::size_of_val(&buf) as u32,
            FILE_PROCESS_IDS_USING_FILE_INFORMATION,
        )
    };
    if status != 0 {
        return Vec::new();
    }
    let count = buf[0] as u32 as usize;
    buf[1..].iter().take(count).map(|pid| *pid as u32).collect()
}

/// "WINWORD" for `C:\...\WINWORD.EXE`.
#[cfg(windows)]
fn program_name(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(process);
        ok
    };
    if ok == 0 {
        return None;
    }
    let exe = String::from_utf16_lossy(&buf[..len as usize]);
    Path::new(&exe).file_stem().map(|n| n.to_string_lossy().to_string())
}

/// True when a Windows rename error can be caused by another program holding a handle
/// (`ERROR_ACCESS_DENIED` = 5, `ERROR_SHARING_VIOLATION` = 32, `ERROR_LOCK_VIOLATION` = 33).
fn is_lock_rename_error(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

/// The message when Windows does not let a restore replace `dir`.
pub fn cannot_replace_message(dir: &Path, err: &std::io::Error) -> String {
    if !is_lock_rename_error(err) {
        return message(&[], err);
    }
    message(&programs_with_open(dir), err)
}

fn message(programs: &[String], err: &dyn std::fmt::Display) -> String {
    let (names, close) = match programs {
        [] => {
            return format!(
                "Windows did not let the app replace this folder ({}). Close the programs that use it and restore again. Nothing was changed.",
                err
            )
        }
        [one] => (one.clone(), "it"),
        [first @ .., last] => (format!("{} and {}", first.join(", "), last), "them"),
    };
    format!(
        "This folder is open in {}. Close {} and restore again. Nothing was changed.",
        names, close
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_message_names_the_programs() {
        let text = |names: &[&str]| {
            message(&names.iter().map(|n| n.to_string()).collect::<Vec<_>>(), &"Access is denied.")
        };
        assert_eq!(
            text(&["WINWORD"]),
            "This folder is open in WINWORD. Close it and restore again. Nothing was changed."
        );
        assert_eq!(
            text(&["lpm", "WINWORD"]),
            "This folder is open in lpm and WINWORD. Close them and restore again. Nothing was changed."
        );
        assert_eq!(
            text(&["a", "b", "c"]),
            "This folder is open in a, b and c. Close them and restore again. Nothing was changed."
        );
        assert_eq!(
            text(&[]),
            "Windows did not let the app replace this folder (Access is denied.). Close the programs that use it and restore again. Nothing was changed."
        );
    }

    #[cfg(windows)]
    #[test]
    fn test_non_lock_error_uses_fallback_without_blaming_open_program() {
        let dir = std::env::temp_dir().join(format!("lrgex_openby_nonlock_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        use std::os::windows::process::CommandExt;
        let mut child = std::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .current_dir(&dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x08000000u32)
            .spawn()
            .unwrap();
        let disk_full = std::io::Error::from_raw_os_error(112); // ERROR_DISK_FULL
        let msg = cannot_replace_message(&dir, &disk_full);
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            msg.starts_with("Windows did not let the app replace this folder ("),
            "non-lock error should not blame an open program: {msg}"
        );
    }
}
