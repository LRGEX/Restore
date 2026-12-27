//! Minimal Win32 unpackaged Windows toast notifications (zero extra crates).
//!
//! Uses official WinRT COM interfaces (`Windows.Data.Xml.Dom.XmlDocument`,
//! `Windows.UI.Notifications.ToastNotification`, and
//! `Windows.UI.Notifications.ToastNotificationManager`) directly via `combase.dll`:
//! - No admin rights required (per-user HKCU registration only)
//! - No second exe, no PowerShell launch
//! - Displays app name "LRGEX Restore" and icon via `HKCU\Software\Classes\AppUserModelId\LRGEX.Restore`
//! - Click opens LRGEX Restore even after `-sync` has already exited via
//!   `<toast activationType="protocol" launch="lrgex-restore:open">` and
//!   `HKCU\Software\Classes\lrgex-restore`
//! - Uninstall and "Unlink from Windows" remove every key and file registered here.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

pub const APP_AUMID: &str = "LRGEX.Restore";
pub const PROTOCOL_SCHEME: &str = "lrgex-restore";
pub const PROTOCOL_LAUNCH_URI: &str = "lrgex-restore:open";
pub const GUI_SINGLE_INSTANCE_MUTEX: &str = "LRGEXRestoreSingleInstance";

const EMBEDDED_APP_ICON_PNG: &[u8] = include_bytes!("../assets/app-icon.png");

#[cfg(test)]
thread_local! {
    static TEST_NOTIFY_CAPTURE: std::cell::RefCell<Option<Vec<(String, String)>>> =
        const { std::cell::RefCell::new(None) };
    static TEST_WINDOW_OPEN: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub fn enable_test_capture(enable: bool) {
    TEST_NOTIFY_CAPTURE.with(|c| {
        let mut slot = c.borrow_mut();
        if enable {
            if slot.is_none() {
                *slot = Some(Vec::new());
            }
        } else {
            *slot = None;
        }
    });
}

#[cfg(test)]
pub fn take_test_notifications() -> Vec<(String, String)> {
    TEST_NOTIFY_CAPTURE.with(|c| {
        c.borrow_mut()
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    })
}

#[cfg(test)]
pub fn set_test_window_open(open: Option<bool>) {
    TEST_WINDOW_OPEN.with(|c| c.set(open));
}

/// True when the LRGEX Restore GUI window is currently open on this PC.
/// Probes the existing named mutex via `OpenMutexW(SYNCHRONIZE, ...)` so it
/// NEVER creates the mutex or interferes with launching the window.
pub fn is_gui_window_open() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_WINDOW_OPEN.with(|c| c.get()) {
        return v;
    }
    is_named_mutex_open(GUI_SINGLE_INSTANCE_MUTEX)
}

pub(crate) fn is_named_mutex_open(name: &str) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Threading::OpenMutexW;

    let wide: Vec<u16> = std::ffi::OsStr::new(name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let h = OpenMutexW(SYNCHRONIZE, 0, wide.as_ptr());
        if h.is_null() {
            false
        } else {
            CloseHandle(h);
            true
        }
    }
}

/// Escape text for inclusion inside XML element bodies or double-quoted attributes.
pub fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && c != '\t' && c != '\n' && c != '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// Build the official Windows `ToastGeneric` XML payload with protocol activation
/// so clicking the notification opens LRGEX Restore even after `-sync` has exited.
pub fn build_toast_xml(title: &str, body: &str) -> String {
    format!(
        "<toast activationType=\"protocol\" launch=\"{}\"><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        PROTOCOL_LAUNCH_URI,
        escape_xml(title),
        escape_xml(body),
    )
}

/// Local per-PC path for the icon shown in Windows notifications (`%LOCALAPPDATA%\LRGEX\Restore\app-icon.png`).
pub fn notification_icon_path() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    Some(
        PathBuf::from(local)
            .join("LRGEX")
            .join("Restore")
            .join("app-icon.png"),
    )
}

fn ensure_icon_file() -> Option<PathBuf> {
    let icon_path = notification_icon_path()?;
    let needs_write = match std::fs::metadata(&icon_path) {
        Ok(m) => m.len() != EMBEDDED_APP_ICON_PNG.len() as u64,
        Err(_) => true,
    };
    if needs_write {
        if let Some(parent) = icon_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = crate::config::write_atomic(&icon_path, EMBEDDED_APP_ICON_PNG, false);
    }
    icon_path.exists().then_some(icon_path)
}

/// Register per-user HKCU AUMID metadata (name + icon) and `lrgex-restore:`
/// protocol handler so clicks open LRGEX Restore after `-sync` has exited.
/// Requires no admin rights; idempotent.
pub fn ensure_notification_registration(exe_path: &Path) {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let icon_path = ensure_icon_file();

    // 1. AUMID display name & icon for unpackaged Win32 notifications
    let aumid_subkey = format!(r"Software\Classes\AppUserModelId\{}", APP_AUMID);
    if let Ok((key, _)) = hkcu.create_subkey(&aumid_subkey) {
        let _ = key.set_value("DisplayName", &"LRGEX Restore");
        if let Some(ref icon) = icon_path {
            let _ = key.set_value("IconUri", &icon.to_string_lossy().to_string());
        }
    }

    // 2. Per-user URI protocol handler (`lrgex-restore:open`) so clicking the toast
    //    opens LRGEX Restore even hours after the `-sync` process has exited.
    let proto_subkey = format!(r"Software\Classes\{}", PROTOCOL_SCHEME);
    if let Ok((key, _)) = hkcu.create_subkey(&proto_subkey) {
        let _ = key.set_value("", &"URL:LRGEX Restore");
        let _ = key.set_value("URL Protocol", &"");
        if let Ok((cmd_key, _)) = key.create_subkey(r"shell\open\command") {
            let cmd = format!("\"{}\" \"%1\"", exe_path.to_string_lossy());
            let _ = cmd_key.set_value("", &cmd);
        }
    }
}

/// Remove every HKCU registry key and local icon file registered for notifications.
pub fn unregister_notification_registration() {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let _ = hkcu.delete_subkey_all(format!(r"Software\Classes\AppUserModelId\{}", APP_AUMID));
    let _ = hkcu.delete_subkey_all(format!(r"Software\Classes\{}", PROTOCOL_SCHEME));
    if let Some(icon_path) = notification_icon_path() {
        let _ = std::fs::remove_file(&icon_path);
    }
}

/// Send ONE Windows toast notification for backup problems.
/// Never sends anything in unit tests when test capture is active.
pub fn send_backup_problem_toast(title: &str, body: &str) -> Result<(), String> {
    #[cfg(test)]
    {
        let captured = TEST_NOTIFY_CAPTURE.with(|c| {
            if let Some(vec) = c.borrow_mut().as_mut() {
                vec.push((title.to_string(), body.to_string()));
                true
            } else {
                false
            }
        });
        if captured {
            return Ok(());
        }
    }

    let exe_path = std::env::current_exe().unwrap_or_else(|_| {
        crate::config::script_dir().join("LRGEXRestore.exe")
    });
    ensure_notification_registration(&exe_path);

    let xml = build_toast_xml(title, body);
    send_winrt_toast(APP_AUMID, &xml)
}

// ==================== PURE WINRT FFI VIA COMBASE.DLL ====================

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

// Verified directly against Windows 10/11 SDK 10.0.22621.0 headers:
// windows.data.xml.dom.h & windows.ui.notifications.h
const IID_IXML_DOCUMENT: Guid = Guid {
    data1: 0xf7f3a506,
    data2: 0x1e87,
    data3: 0x42d6,
    data4: [0xbc, 0xfb, 0xb8, 0xc8, 0x09, 0xfa, 0x54, 0x94],
};
const IID_IXML_DOCUMENT_IO: Guid = Guid {
    data1: 0x6cd0e74e,
    data2: 0xee65,
    data3: 0x4489,
    data4: [0x9e, 0xbf, 0xca, 0x43, 0xe8, 0x7b, 0xa6, 0x37],
};
const IID_ITOAST_NOTIFICATION_FACTORY: Guid = Guid {
    data1: 0x04124b20,
    data2: 0x82c6,
    data3: 0x4229,
    data4: [0xb1, 0x09, 0xfd, 0x9e, 0xd4, 0x66, 0x2b, 0x53],
};
const IID_ITOAST_NOTIFICATION_MANAGER_STATICS: Guid = Guid {
    data1: 0x50ac103f,
    data2: 0xd235,
    data3: 0x4598,
    data4: [0xbb, 0xef, 0x98, 0xfe, 0x4d, 0x1a, 0x3a, 0xd4],
};

type FnRoInitialize = unsafe extern "system" fn(i32) -> i32;
type FnRoUninitialize = unsafe extern "system" fn();
type FnWindowsCreateString = unsafe extern "system" fn(*const u16, u32, *mut *mut c_void) -> i32;
type FnWindowsDeleteString = unsafe extern "system" fn(*mut c_void) -> i32;
type FnRoActivateInstance = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
type FnRoGetActivationFactory =
    unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;

struct ComPtr(*mut c_void);

impl ComPtr {
    unsafe fn vtable_fn(&self, slot: usize) -> *const c_void {
        let vt = *(self.0 as *const *const *const c_void);
        *vt.add(slot)
    }

    unsafe fn query_interface(&self, iid: &Guid) -> Result<ComPtr, i32> {
        type FnQi = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
        let f: FnQi = std::mem::transmute(self.vtable_fn(0));
        let mut out: *mut c_void = std::ptr::null_mut();
        let hr = f(self.0, iid as *const Guid, &mut out);
        if hr < 0 || out.is_null() {
            Err(hr)
        } else {
            Ok(ComPtr(out))
        }
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                type FnRelease = unsafe extern "system" fn(*mut c_void) -> u32;
                let f: FnRelease = std::mem::transmute(self.vtable_fn(2));
                f(self.0);
            }
        }
    }
}

struct HString {
    raw: *mut c_void,
    delete_fn: FnWindowsDeleteString,
}

impl HString {
    unsafe fn new(
        s: &str,
        create_fn: FnWindowsCreateString,
        delete_fn: FnWindowsDeleteString,
    ) -> Result<Self, i32> {
        let wide: Vec<u16> = s.encode_utf16().collect();
        let mut raw: *mut c_void = std::ptr::null_mut();
        let hr = create_fn(wide.as_ptr(), wide.len() as u32, &mut raw);
        if hr < 0 {
            Err(hr)
        } else {
            Ok(Self { raw, delete_fn })
        }
    }
}

impl Drop for HString {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                (self.delete_fn)(self.raw);
            }
        }
    }
}

fn send_winrt_toast(aumid: &str, xml: &str) -> Result<(), String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, proc_name: *const u8) -> *const c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
    }

    unsafe {
        let dll_name: Vec<u16> = "combase.dll\0".encode_utf16().collect();
        let hmod = LoadLibraryW(dll_name.as_ptr());
        if hmod.is_null() {
            return Err("LoadLibraryW(combase.dll) failed".into());
        }
        struct LibGuard(*mut c_void);
        impl Drop for LibGuard {
            fn drop(&mut self) {
                unsafe {
                    FreeLibrary(self.0);
                }
            }
        }
        let _lib = LibGuard(hmod);

        macro_rules! load_proc {
            ($name:literal, $ty:ty) => {{
                let p = GetProcAddress(hmod, concat!($name, "\0").as_ptr());
                if p.is_null() {
                    return Err(format!("missing combase.dll export {}", $name));
                }
                std::mem::transmute::<*const c_void, $ty>(p)
            }};
        }

        let ro_init = load_proc!("RoInitialize", FnRoInitialize);
        let ro_uninit = load_proc!("RoUninitialize", FnRoUninitialize);
        let win_create_str = load_proc!("WindowsCreateString", FnWindowsCreateString);
        let win_delete_str = load_proc!("WindowsDeleteString", FnWindowsDeleteString);
        let ro_activate = load_proc!("RoActivateInstance", FnRoActivateInstance);
        let ro_get_factory = load_proc!("RoGetActivationFactory", FnRoGetActivationFactory);

        // RO_INIT_MULTITHREADED = 1; S_OK (0), S_FALSE (1), or RPC_E_CHANGED_MODE (0x80010106)
        const RPC_E_CHANGED_MODE: i32 = 0x80010106u32 as i32;
        let hr_init = ro_init(1);
        if hr_init < 0 && hr_init != RPC_E_CHANGED_MODE {
            return Err(format!("RoInitialize failed: 0x{:08x}", hr_init as u32));
        }
        struct RoGuard {
            should_uninit: bool,
            uninit: FnRoUninitialize,
        }
        impl Drop for RoGuard {
            fn drop(&mut self) {
                if self.should_uninit {
                    unsafe {
                        (self.uninit)();
                    }
                }
            }
        }
        let _ro = RoGuard {
            should_uninit: hr_init == 0 || hr_init == 1,
            uninit: ro_uninit,
        };

        // 1. Activate Windows.Data.Xml.Dom.XmlDocument and load toast XML via IXmlDocumentIO::LoadXml (slot 6)
        let xml_class = HString::new(
            "Windows.Data.Xml.Dom.XmlDocument",
            win_create_str,
            win_delete_str,
        )
        .map_err(|hr| format!("HString(XmlDocument) failed: 0x{:08x}", hr as u32))?;
        let mut raw_doc_insp: *mut c_void = std::ptr::null_mut();
        let hr = ro_activate(xml_class.raw, &mut raw_doc_insp);
        if hr < 0 || raw_doc_insp.is_null() {
            return Err(format!("RoActivateInstance(XmlDocument) failed: 0x{:08x}", hr as u32));
        }
        let doc_insp = ComPtr(raw_doc_insp);
        let xml_doc = doc_insp
            .query_interface(&IID_IXML_DOCUMENT)
            .map_err(|hr| format!("QI(IXmlDocument) failed: 0x{:08x}", hr as u32))?;
        let xml_io = doc_insp
            .query_interface(&IID_IXML_DOCUMENT_IO)
            .map_err(|hr| format!("QI(IXmlDocumentIO) failed: 0x{:08x}", hr as u32))?;

        let xml_hstr = HString::new(xml, win_create_str, win_delete_str)
            .map_err(|hr| format!("HString(xml) failed: 0x{:08x}", hr as u32))?;
        type FnLoadXml = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
        let load_xml: FnLoadXml = std::mem::transmute(xml_io.vtable_fn(6));
        let hr = load_xml(xml_io.0, xml_hstr.raw);
        if hr < 0 {
            return Err(format!("IXmlDocumentIO::LoadXml failed: 0x{:08x}", hr as u32));
        }

        // 2. Create ToastNotification via IToastNotificationFactory::CreateToastNotification (slot 6)
        let toast_class = HString::new(
            "Windows.UI.Notifications.ToastNotification",
            win_create_str,
            win_delete_str,
        )
        .map_err(|hr| format!("HString(ToastNotification) failed: 0x{:08x}", hr as u32))?;
        let mut raw_factory: *mut c_void = std::ptr::null_mut();
        let hr = ro_get_factory(
            toast_class.raw,
            &IID_ITOAST_NOTIFICATION_FACTORY,
            &mut raw_factory,
        );
        if hr < 0 || raw_factory.is_null() {
            return Err(format!(
                "RoGetActivationFactory(ToastNotification) failed: 0x{:08x}",
                hr as u32
            ));
        }
        let toast_factory = ComPtr(raw_factory);
        type FnCreateToast =
            unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> i32;
        let create_toast: FnCreateToast = std::mem::transmute(toast_factory.vtable_fn(6));
        let mut raw_toast: *mut c_void = std::ptr::null_mut();
        let hr = create_toast(toast_factory.0, xml_doc.0, &mut raw_toast);
        if hr < 0 || raw_toast.is_null() {
            return Err(format!(
                "CreateToastNotification failed: 0x{:08x}",
                hr as u32
            ));
        }
        let toast = ComPtr(raw_toast);

        // 3. Get ToastNotifier via IToastNotificationManagerStatics::CreateToastNotifierWithId (slot 7)
        let mgr_class = HString::new(
            "Windows.UI.Notifications.ToastNotificationManager",
            win_create_str,
            win_delete_str,
        )
        .map_err(|hr| format!("HString(ToastNotificationManager) failed: 0x{:08x}", hr as u32))?;
        let mut raw_mgr: *mut c_void = std::ptr::null_mut();
        let hr = ro_get_factory(
            mgr_class.raw,
            &IID_ITOAST_NOTIFICATION_MANAGER_STATICS,
            &mut raw_mgr,
        );
        if hr < 0 || raw_mgr.is_null() {
            return Err(format!(
                "RoGetActivationFactory(ToastNotificationManager) failed: 0x{:08x}",
                hr as u32
            ));
        }
        let mgr = ComPtr(raw_mgr);
        let aumid_hstr = HString::new(aumid, win_create_str, win_delete_str)
            .map_err(|hr| format!("HString(aumid) failed: 0x{:08x}", hr as u32))?;
        type FnCreateNotifierWithId =
            unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> i32;
        let create_notifier: FnCreateNotifierWithId = std::mem::transmute(mgr.vtable_fn(7));
        let mut raw_notifier: *mut c_void = std::ptr::null_mut();
        let hr = create_notifier(mgr.0, aumid_hstr.raw, &mut raw_notifier);
        if hr < 0 || raw_notifier.is_null() {
            return Err(format!(
                "CreateToastNotifierWithId failed: 0x{:08x}",
                hr as u32
            ));
        }
        let notifier = ComPtr(raw_notifier);

        // 4. IToastNotifier::Show (slot 6)
        type FnShow = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
        let show: FnShow = std::mem::transmute(notifier.vtable_fn(6));
        let hr = show(notifier.0, toast.0);
        if hr < 0 {
            return Err(format!("IToastNotifier::Show failed: 0x{:08x}", hr as u32));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_toast_xml_escapes_special_chars_and_uses_protocol_activation() {
        let xml = build_toast_xml("Backup problem: R&D", "Folder \"R&D\" <save>'s locked");
        assert!(xml.contains("activationType=\"protocol\""));
        assert!(xml.contains("launch=\"lrgex-restore:open\""));
        assert!(xml.contains("R&amp;D"));
        assert!(xml.contains("&lt;save&gt;&apos;s"));
        assert!(!xml.contains("R&D"));
    }

    #[test]
    fn test_named_mutex_probe_detects_live_mutex_without_creating_it() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::CreateMutexW;

        let name = format!("LRGEX_Test_Notify_Mutex_{}", std::process::id());
        assert!(!is_named_mutex_open(&name));
        // Second check still false -> probe must NOT create the mutex!
        assert!(!is_named_mutex_open(&name));

        let wide: Vec<u16> = std::ffi::OsStr::new(&name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let h = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
        assert!(!h.is_null());
        assert!(is_named_mutex_open(&name));
        unsafe {
            CloseHandle(h);
        }
        assert!(!is_named_mutex_open(&name));
    }
}
