#![windows_subsystem = "windows"]
mod config;
mod pathutil;
mod sync;
mod restored_ids;
mod synclog;
mod health;
mod notify;
mod gui;
mod update;
mod gameplaces;
mod games_list;
mod gamescan;
mod crashlog;
mod ops;
mod cli;
mod cmdline;
mod lr_path;
#[cfg(test)]
mod testdir;

fn main() {
    let typed = match cmdline::Typed::read() {
        Ok(t) => t,
        Err(msg) => {
            cli::ensure_console_if_unattached();
            std::process::exit(cli::refuse_unclear(&msg));
        }
    };
    let mut args = typed.args.clone();
    // `lr` alone shows the help page. `LRGEXRestore.exe` alone opens the window.
    if typed.via_lr && args.len() <= 1 {
        args.push("help".into());
    }

    // Route CLI commands BEFORE crashlog::capture_stderr() so stderr stays attached
    // to the caller's pipe/console and no stray .lrgex folder is created next to the exe.
    if cli::is_cli_invocation(&args) {
        cli::ensure_console_if_unattached();
        std::panic::set_hook(Box::new(|info| {
            let msg = format!("CRASH: {}", info);
            cli::write_stderr_line(&msg);
            if config::is_home() {
                crate::synclog::write(&msg);
            }
        }));
        // The installed app may be older than the one in the home folder.
        if let Some(code) = lr_path::newer_app_in_home().and_then(|exe| typed.hand_to(&exe)) {
            std::process::exit(code);
        }
        let code = cli::run(&args[1..], &typed.unsure, typed.via_lr);
        std::process::exit(code);
    }

    // v1.6.2: crash forensics — stderr (runtime abort messages) into a file.
    // During the stack-overflow hunt the killer clue was on invisible stderr.
    crashlog::capture_stderr();
    // Crash logger: write to sync.log (no separate file)
    std::panic::set_hook(Box::new(|info| {
        crate::synclog::write(&format!("CRASH: {}", info));
    }));
    if std::env::var("SLINT_BACKEND").is_err() {
        std::env::set_var("SLINT_BACKEND", "software");
    }
    let mut sync_mode = false;
    let mut auto_restore = false;
    let mut link_path = String::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-sync" => sync_mode = true,
            "-autorestore" => auto_restore = true,
            "-link" => { if i + 1 < args.len() { link_path = args[i + 1].clone(); i += 1; } }
            _ => {}
        }
        i += 1;
    }
    if sync_mode {
        // Mutex prevents concurrent sync processes from stacking up
        // C3: per-pair locks now live inside sync_pair_to_cloud/
        // restore_pair_from_cloud (acquire_pair_lock) — every entry point is
        // covered, not just this one.
        config::migrate_to_data_dir();
        // Step 4a: never run cleanup, migration, or sync when the folder list cannot be read.
        let cfg_guard = config::load_config();
        if cfg_guard.unread {
            synclog::write("[SYNC-ABORT] folder list cannot be read — sync skipped, nothing changed");
            std::process::exit(1);
        }
        config::ensure_versions_setup();
        // INTERVAL-GUARD: a scheduled fire while the previous cycle completed
        // less than one interval ago is a no-op (1-min interval + 4-min backup
        // no longer stacks waiting task instances). The pair lock still guards
        // truly concurrent runs; this guards rapid-fire re-fires.
        if config::sync_completed_recently(cfg_guard.sync_interval_minutes as i64) {
            return;
        }
        sync::sweep_orphaned_temps(); // L7: headless machines never launch the GUI
        sync::sweep_orphaned_restore_dirs(&cfg_guard); // M-5
        let report = ops::sync_all(false);
        if report.aborted {
            std::process::exit(1);
        }
        health::maybe_notify_after_background_sync();
        return;
    }
    if auto_restore {
        if ops::try_run_auto_restore().is_err() {
            std::process::exit(1);
        }
        return;
    }
    if !link_path.is_empty() {
        // Confirm before syncing (prevents accidental right-click)
        let leaf = ops::leaf_name(&link_path);
        let confirm = rfd::MessageDialog::new()
            .set_title("Sync Folder")
            .set_description(&format!("Sync '{}' to your backup?", leaf))
            .set_buttons(rfd::MessageButtons::YesNo)
            .show() == rfd::MessageDialogResult::Yes;
        if !confirm { return; }

        match ops::link_folder(&link_path) {
            Ok(res) if res.sync_ok => {
                rfd::MessageDialog::new()
                    .set_title("Sync Complete")
                    .set_description(&format!("'{}' backed up successfully.", res.name))
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
            }
            Ok(res) => {
                rfd::MessageDialog::new()
                    .set_title("Sync Failed")
                    .set_description(&format!("Failed to back up '{}'.\n\nError: {}", res.name, res.message))
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
            }
            Err(err) => {
                rfd::MessageDialog::new()
                    .set_title("Error")
                    .set_description(&err)
                    .set_buttons(rfd::MessageButtons::Ok)
                    .show();
            }
        }
        return;
    }
    // Inno launcher forwarding: when launched via Desktop/Start Menu shortcut from
    // an Inno install dir and the user's cloud home already exists, forward directly
    // BEFORE acquiring the single-instance mutex (zero race, no "Already Installed" error).
    if !config::is_home() && config::is_inno_install() {
        if let Some(home) = config::canonical_home() {
            let home_exe = home.join("LRGEXRestore.exe");
            if home_exe.exists() {
                let _ = std::process::Command::new(&home_exe).spawn();
                return;
            }
        }
    }

    // Single instance — only for GUI mode (not -sync, -link, -autorestore)
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
    use std::os::windows::ffi::OsStrExt;
    let mutex_name: Vec<u16> = std::ffi::OsStr::new("LRGEXRestoreSingleInstance")
        .encode_wide().chain(std::iter::once(0)).collect();
    let handle = unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr());
        if GetLastError() == 183 { // ERROR_ALREADY_EXISTS
            if !handle.is_null() {
                CloseHandle(handle);
            }
            // If launched via notification click while the window is already open,
            // bring the existing window forward instead of doing nothing.
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE,
            };
            let title_w: Vec<u16> = std::ffi::OsStr::new("LRGEX Restore")
                .encode_wide().chain(std::iter::once(0)).collect();
            let hwnd = FindWindowW(std::ptr::null(), title_w.as_ptr());
            if !hwnd.is_null() {
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
            return; // Another GUI instance is running — exit silently
        }
        handle
    };

    let launch_after = gui::run();
    // Release the single-instance mutex before spawning the home exe after first-run
    // setup so the newly launched app never hits ERROR_ALREADY_EXISTS and exits silently.
    unsafe {
        if !handle.is_null() {
            CloseHandle(handle);
        }
    }
    if let Some(dest) = launch_after {
        let _ = std::process::Command::new(&dest).spawn();
    }
}
