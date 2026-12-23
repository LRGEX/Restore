//! Puts `lr` on the customer's PC (plan step 7.2): `lr.cmd` next to the app and one entry
//! in the user's PATH.
//!
//! The installer does this itself. The update inside the app and the portable file bring
//! only `LRGEXRestore.exe`, so the app completes the package from the home folder.
//! There is never a second `lr`, and other PATH entries are never changed.

use std::path::{Path, PathBuf};

use crate::config;

const LR_CMD: &str = include_str!("../assets/lr.cmd");
const FILE_NAME: &str = "lr.cmd";
const EXE_NAME: &str = "LRGEXRestore.exe";

/// Make `lr` work from every new terminal. Does nothing when it already does.
/// A failure is only logged: the window works as normal, and the next start tries again.
pub fn ensure(home: &Path) {
    if let Err(e) = try_ensure(home) {
        crate::synclog::write(&format!("[LR] could not add the lr command: {}", e));
    }
}

/// Remove what `ensure` added. Never touches the one from the installer.
pub fn remove() {
    let Some(added) = store::added() else {
        return;
    };
    let result = store::user_path().and_then(|before| {
        let after = without_entry(&before, &added);
        store::set_user_path_if_changed(&before, &after)
    });
    match result {
        Ok(()) => {
            let _ = std::fs::remove_file(Path::new(&added).join(FILE_NAME));
            let _ = store::set_added(None);
        }
        Err(e) => crate::synclog::write(&format!("[LR] could not remove the lr command: {}", e)),
    }
}

fn try_ensure(home: &Path) -> Result<(), String> {
    let home_text = home.to_string_lossy().to_string();
    if home_text.contains(';') {
        return Err(format!("PATH cannot hold a folder with ';' in its name: {}", home_text));
    }
    let before = store::user_path()?;
    let added = store::added();
    let mut after = before.clone();

    // Another home was used before: its entry is ours, so it goes.
    if let Some(old) = added.as_deref().filter(|old| !same_entry(old, &home_text)) {
        after = without_entry(&after, old);
    }

    let from_installer = entries(&store::machine_path())
        .chain(entries(&after))
        .filter(|dir| !same_entry(dir, &home_text))
        .any(|dir| {
            let dir = Path::new(dir);
            dir.join(FILE_NAME).is_file() && dir.join(EXE_NAME).is_file()
        });

    if from_installer {
        if added.is_some() {
            store::set_user_path_if_changed(&before, &without_entry(&after, &home_text))?;
            let _ = std::fs::remove_file(home.join(FILE_NAME));
            store::set_added(None)?;
            crate::synclog::write("[LR] the installer brings lr, so the second one was removed");
        }
        return Ok(());
    }

    let file = home.join(FILE_NAME);
    if std::fs::read(&file).ok().as_deref() != Some(LR_CMD.as_bytes()) {
        config::write_atomic(&file, LR_CMD, false)
            .map_err(|e| format!("could not write '{}': {}", file.display(), e))?;
    }
    if !entries(&after).any(|e| same_entry(e, &home_text)) {
        // Remember it first, so it can always be removed again.
        store::set_added(Some(&home_text))?;
        after = with_entry(&after, &home_text);
    }
    if after != before {
        store::set_user_path(&after)?;
        crate::synclog::write(&format!("[LR] lr works now in every new terminal ({})", home_text));
    }
    Ok(())
}

// ---- PATH text: only our own entry changes, everything else stays byte for byte ----

fn entries(path: &str) -> impl Iterator<Item = &str> {
    path.split(';').filter(|e| !e.trim().is_empty())
}

fn same_entry(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.trim().trim_matches('"').trim_end_matches(['\\', '/']).to_lowercase();
    norm(a) == norm(b)
}

fn with_entry(path: &str, entry: &str) -> String {
    let sep = if path.is_empty() || path.ends_with(';') { "" } else { ";" };
    format!("{path}{sep}{entry}")
}

fn without_entry(path: &str, entry: &str) -> String {
    path.split(';')
        .filter(|e| e.trim().is_empty() || !same_entry(e, entry))
        .collect::<Vec<_>>()
        .join(";")
}

// ---- Registry ----

mod store {
    use winreg::enums::*;
    use winreg::{RegKey, RegValue};

    #[cfg(debug_assertions)]
    use crate::config::test_os_seam as seam;

    const USER_ENV: &str = "Environment";
    const MACHINE_ENV: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
    const APP_KEY: &str = r"SOFTWARE\LRGEX\Restore";
    /// The PATH entry that this app added (never the one from the installer).
    const ADDED_VALUE: &str = "LrPath";

    /// Text and type of a PATH value. `Ok(None)`: there is none.
    fn read(root: winreg::HKEY, key: &str) -> Result<Option<(String, RegType)>, String> {
        let unreadable = |e: &dyn std::fmt::Display| format!("PATH could not be read: {e}");
        let key = match RegKey::predef(root).open_subkey(key) {
            Ok(k) => k,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(unreadable(&e)),
        };
        let value = match key.get_raw_value("Path") {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(unreadable(&e)),
        };
        if !matches!(value.vtype, REG_SZ | REG_EXPAND_SZ) {
            return Err(unreadable(&"it is not text"));
        }
        let text = super::decode(&value.bytes).ok_or_else(|| unreadable(&"it is not clean text"))?;
        Ok(Some((text, value.vtype)))
    }

    pub fn user_path() -> Result<String, String> {
        #[cfg(debug_assertions)]
        if let Some(st) = seam::load() {
            return st.user_path.ok_or_else(|| "PATH could not be read: test".to_string());
        }
        Ok(read(HKEY_CURRENT_USER, USER_ENV)?.map(|(t, _)| t).unwrap_or_default())
    }

    /// Only used to look for the installer's `lr`, so an unreadable one counts as empty.
    pub fn machine_path() -> String {
        #[cfg(debug_assertions)]
        if let Some(st) = seam::load() {
            return st.machine_path;
        }
        read(HKEY_LOCAL_MACHINE, MACHINE_ENV)
            .ok()
            .flatten()
            .map(|(t, _)| t)
            .unwrap_or_default()
    }

    pub fn set_user_path_if_changed(before: &str, after: &str) -> Result<(), String> {
        if after == before { Ok(()) } else { set_user_path(after) }
    }

    pub fn set_user_path(text: &str) -> Result<(), String> {
        #[cfg(debug_assertions)]
        if let Some(mut st) = seam::load() {
            st.user_path = Some(text.to_string());
            return seam::save(&st);
        }
        // Keep the type of the value: %VARIABLES% work only in REG_EXPAND_SZ.
        let vtype = read(HKEY_CURRENT_USER, USER_ENV)?.map_or(REG_EXPAND_SZ, |(_, t)| t);
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(USER_ENV)
            .map_err(|e| format!("PATH could not be opened: {e}"))?;
        key.set_raw_value("Path", &RegValue { bytes: super::encode(text).into(), vtype })
            .map_err(|e| format!("PATH could not be saved: {e}"))?;
        tell_windows();
        Ok(())
    }

    pub fn added() -> Option<String> {
        #[cfg(debug_assertions)]
        if let Some(st) = seam::load() {
            return st.lr_path;
        }
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(APP_KEY)
            .ok()?
            .get_value::<String, _>(ADDED_VALUE)
            .ok()
            .filter(|v| !v.trim().is_empty())
    }

    pub fn set_added(dir: Option<&str>) -> Result<(), String> {
        #[cfg(debug_assertions)]
        if let Some(mut st) = seam::load() {
            st.lr_path = dir.map(str::to_string);
            return seam::save(&st);
        }
        let failed = |e: std::io::Error| format!("the registry could not be saved: {e}");
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(APP_KEY).map_err(failed)?;
        match dir {
            Some(d) => key.set_value(ADDED_VALUE, &d.to_string()).map_err(failed),
            None => match key.delete_value(ADDED_VALUE) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(failed(e)),
                _ => Ok(()),
            },
        }
    }

    /// New terminals started from Explorer see the new PATH without signing out.
    fn tell_windows() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
        };
        let what: Vec<u16> = "Environment\0".encode_utf16().collect();
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                what.as_ptr() as isize,
                SMTO_ABORTIFHUNG,
                2000,
                std::ptr::null_mut(),
            );
        }
    }
}

fn decode(bytes: &[u8]) -> Option<String> {
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut wide: Vec<u16> = bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
    while wide.last() == Some(&0) {
        wide.pop();
    }
    if wide.contains(&0) {
        return None;
    }
    String::from_utf16(&wide).ok()
}

fn encode(text: &str) -> Vec<u8> {
    text.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect()
}

/// The app in the home folder, when it is newer than this one (section 7, version rule).
/// An older one, or one whose version cannot be read, is never started for an `lr` command.
pub fn newer_app_in_home() -> Option<PathBuf> {
    let home = config::resolve_cli_home()?;
    if config::same_path(&home.to_string_lossy(), &config::exe_dir().to_string_lossy()) {
        return None;
    }
    let exe = home.join(EXE_NAME);
    let newer = crate::ops::read_exe_version(&exe)? > crate::ops::current_app_version();
    newer.then_some(exe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_os_seam as seam;

    struct Pc {
        root: PathBuf,
    }

    impl Pc {
        fn new(tag: &str, user_path: Option<&str>) -> Self {
            let root = std::env::temp_dir().join(format!("lrgex_lrpath_{}_{}", tag, std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            for d in ["home1", "home2", "installed"] {
                std::fs::create_dir_all(root.join(d)).unwrap();
            }
            config::set_test_home_override(Some(root.join("home1")));
            seam::set_thread_state_path(Some(root.join("os.json")));
            seam::save(&seam::TestOsState {
                user_path: user_path.map(str::to_string),
                ..Default::default()
            })
            .unwrap();
            Self { root }
        }
        fn dir(&self, name: &str) -> String {
            self.root.join(name).to_string_lossy().to_string()
        }
        fn path(&self) -> String {
            seam::load().unwrap().user_path.unwrap()
        }
        fn install(&self) {
            std::fs::write(self.root.join("installed").join(FILE_NAME), LR_CMD).unwrap();
            std::fs::write(self.root.join("installed").join(EXE_NAME), "x").unwrap();
        }
    }

    impl Drop for Pc {
        fn drop(&mut self) {
            seam::set_thread_state_path(None);
            config::set_test_home_override(None);
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    const OTHERS: &str = r#"C:\Tools;;%USERPROFILE%\bin;"C:\With Quotes\";D:\a;D:\a;"#;

    #[test]
    fn test_update_adds_lr_once_and_unlink_removes_only_it() {
        let pc = Pc::new("once", Some(OTHERS));
        let home = pc.dir("home1");
        ensure(Path::new(&home));
        assert_eq!(pc.path(), format!("{OTHERS}{home}"));
        assert_eq!(std::fs::read_to_string(Path::new(&home).join(FILE_NAME)).unwrap(), LR_CMD);
        // Every later start changes nothing.
        ensure(Path::new(&home));
        ensure(Path::new(&format!("{}\\", home.to_uppercase())));
        assert_eq!(pc.path(), format!("{OTHERS}{home}"));
        // A deleted or damaged file comes back.
        std::fs::write(Path::new(&home).join(FILE_NAME), "damaged").unwrap();
        ensure(Path::new(&home));
        assert_eq!(std::fs::read_to_string(Path::new(&home).join(FILE_NAME)).unwrap(), LR_CMD);

        config::clear_canonical_home(); // Unlink
        // Every other entry is still there, exactly as it was.
        assert_eq!(pc.path(), OTHERS.trim_end_matches(';'));
        assert!(!Path::new(&home).join(FILE_NAME).exists());
        assert_eq!(seam::load().unwrap().lr_path, None);
    }

    #[test]
    fn test_another_home_replaces_the_entry() {
        let pc = Pc::new("switch", Some(r"C:\Tools"));
        ensure(Path::new(&pc.dir("home1")));
        ensure(Path::new(&pc.dir("home2")));
        assert_eq!(pc.path(), format!(r"C:\Tools;{}", pc.dir("home2")));
    }

    #[test]
    fn test_installer_has_lr_so_there_is_never_a_second_one() {
        for machine in [false, true] {
            let pc = Pc::new(if machine { "inst_m" } else { "inst_u" }, Some(r"C:\Tools"));
            let home = pc.dir("home1");
            ensure(Path::new(&home)); // portable first, then the installer
            pc.install();
            let mut st = seam::load().unwrap();
            if machine {
                st.machine_path = format!(r"C:\Windows;{}", pc.dir("installed"));
            } else {
                st.user_path = Some(format!("{};{}", pc.path(), pc.dir("installed")));
            }
            seam::save(&st).unwrap();
            for _ in 0..2 {
                ensure(Path::new(&home));
                let want = if machine {
                    r"C:\Tools".to_string()
                } else {
                    format!(r"C:\Tools;{}", pc.dir("installed"))
                };
                assert_eq!(pc.path(), want);
                assert!(!Path::new(&home).join(FILE_NAME).exists());
            }
            // Unlink leaves the one from the installer alone.
            config::clear_canonical_home();
            assert!(pc.root.join("installed").join(FILE_NAME).exists());
        }
        // 1.7.5 from the installer has no lr.cmd, so the app in the home folder brings it.
        let pc = Pc::new("inst_175", Some(""));
        std::fs::write(pc.root.join("installed").join(EXE_NAME), "x").unwrap();
        let mut st = seam::load().unwrap();
        st.machine_path = pc.dir("installed");
        seam::save(&st).unwrap();
        ensure(Path::new(&pc.dir("home1")));
        assert_eq!(pc.path(), pc.dir("home1"));
    }

    #[test]
    fn test_unreadable_path_or_failed_file_changes_nothing() {
        let pc = Pc::new("unread", None);
        ensure(Path::new(&pc.dir("home1")));
        let st = seam::load().unwrap();
        assert_eq!((st.user_path, st.lr_path), (None, None));

        let pc = Pc::new("nofile", Some(r"C:\Tools"));
        // A folder with that name: the file cannot be written.
        std::fs::create_dir_all(pc.root.join("home1").join(FILE_NAME)).unwrap();
        ensure(Path::new(&pc.dir("home1")));
        assert_eq!(pc.path(), r"C:\Tools");
        ensure(Path::new(r"C:\a;b"));
        assert_eq!(pc.path(), r"C:\Tools");
    }

    #[test]
    fn test_path_bytes_survive() {
        for text in [OTHERS, "", r"C:\ملفات;D:\x"] {
            assert_eq!(decode(&encode(text)).as_deref(), Some(text));
        }
        assert_eq!(decode(&[1]), None);
        assert_eq!(decode(&[0, 0xD8, 0, 0]), None, "broken text must not be rewritten");
        assert_eq!(decode(&[65, 0, 0, 0, 66, 0]), None);
    }
}
