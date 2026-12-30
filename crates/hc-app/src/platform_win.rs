//! Windows platform integration for HyperConnect-RS:
//! - Single-instance named mutex (`CreateMutexW`)
//! - Optional lightweight system tray icon (`Shell_NotifyIconW`) with menu
//!   ("显示主窗口" / "退出") running on its own idle message-pump thread.
//!
//! Zero busy-wait polling; all OS handles cleaned up deterministically via `Drop`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ShowMainWindow,
    ResumeNetwork,
    ClipboardHistory,
    QuitApp,
}

#[cfg(windows)]
mod win_impl {
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::ptr;
    use std::sync::mpsc::Sender;
    use std::sync::{Mutex, OnceLock};
    use std::thread::{self, JoinHandle};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, MAX_PATH,
        POINT, WPARAM,
    };
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::Shell::{
        BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, NIF_ICON, NIF_MESSAGE, NIF_TIP,
        NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, SHBrowseForFolderW, SHGetPathFromIDListW,
        Shell_NotifyIconW, ShellExecuteW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
        DispatchMessageW, GetCursorPos, GetMessageW, IDI_APPLICATION, LoadIconW, MF_STRING, MSG,
        PostMessageW, PostQuitMessage, RegisterClassW, SW_SHOWNORMAL, SetForegroundWindow,
        TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
        TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY, WM_LBUTTONDBLCLK, WM_RBUTTONUP, WNDCLASSW,
    };

    use super::TrayCommand;

    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_V,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, PBT_APMRESUMEAUTOMATIC, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_HOTKEY,
        WM_POWERBROADCAST,
    };
    const TRAY_CLASS: &str = "HyperConnectRSTrayClass";
    const WM_SHOW_MAIN: u32 = WM_APP + 103;

    pub fn show_running() {
        let name = wide_nul(TRAY_CLASS);
        // SAFETY: both strings live through FindWindowW. No pointers are sent.
        unsafe {
            let hwnd = FindWindowW(name.as_ptr(), name.as_ptr());
            if !hwnd.is_null() {
                PostMessageW(hwnd, WM_SHOW_MAIN, 0, 0);
            }
        }
    }
    const WM_CLIPBOARD_SHORTCUT: u32 = WM_APP + 102;
    const CLIPBOARD_HOTKEY: i32 = 103;
    const WM_TRAY_CALLBACK: u32 = WM_APP + 101;
    const MENU_SHOW_ID: usize = 1001;
    const MENU_QUIT_ID: usize = 1002;
    const TRAY_ICON_ID: u32 = 1;

    fn wide_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Returns `(YYYY/MM/DD HH:MM:SS, HH:MM)` using Windows local system clock.
    pub fn local_timestamp_pair() -> (String, String) {
        // SAFETY: `SYSTEMTIME` is a plain-old-data out-parameter written by Win32 `GetLocalTime`.
        let st = unsafe {
            let mut st = core::mem::zeroed();
            GetLocalTime(&mut st);
            st
        };
        let full = format!(
            "{:04}/{:02}/{:02} {:02}:{:02}:{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        );
        let short = format!("{:02}:{:02}", st.wHour, st.wMinute);
        (full, short)
    }

    /// Open an allow-listed external URI (`ms-settings:...` or `https://i.mi.com`) via ShellExecuteW.
    pub fn open_external_uri(uri: &str) -> bool {
        let allowed = uri.starts_with("ms-settings:") || uri == "https://i.mi.com";
        if !allowed {
            return false;
        }
        let op = wide_nul("open");
        let target = wide_nul(uri);
        // SAFETY: `op` and `target` are NUL-terminated UTF-16 buffers valid for this call.
        let res = unsafe {
            ShellExecuteW(
                ptr::null_mut(),
                op.as_ptr(),
                target.as_ptr(),
                ptr::null(),
                ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        (res as usize) > 32
    }

    /// Open native Windows folder picker on a worker thread (must NOT be called on the UI thread).
    pub fn pick_folder_dialog(title: &str) -> Option<PathBuf> {
        let title_w = wide_nul(title);
        // SAFETY: STA COM initialization scoped to this worker call, paired with CoUninitialize
        // when S_OK/S_FALSE; PIDL freed via CoTaskMemFree.
        unsafe {
            let hr = CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32);
            let need_uninit = hr >= 0;
            let mut bi: BROWSEINFOW = core::mem::zeroed();
            bi.lpszTitle = title_w.as_ptr();
            bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
            let pidl = SHBrowseForFolderW(&bi);
            let mut picked = None;
            if !pidl.is_null() {
                let mut buf = [0u16; MAX_PATH as usize];
                if SHGetPathFromIDListW(pidl, buf.as_mut_ptr()) != 0 {
                    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                    if len > 0 {
                        picked = Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
                    }
                }
                CoTaskMemFree(pidl.cast());
            }
            if need_uninit {
                CoUninitialize();
            }
            picked
        }
    }

    pub struct SingleInstanceGuard {
        handle: HANDLE,
        already_running: bool,
    }

    impl SingleInstanceGuard {
        pub fn acquire(name: &str) -> Self {
            let wide = wide_nul(name);
            // SAFETY: `wide` is NUL-terminated UTF-16 for the duration of the call.
            let handle = unsafe { CreateMutexW(ptr::null(), 0, wide.as_ptr()) };
            // SAFETY: checking thread-local last error immediately after CreateMutexW.
            let already_running =
                !handle.is_null() && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            Self {
                handle,
                already_running,
            }
        }

        pub fn already_running(&self) -> bool {
            self.already_running
        }
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: `handle` was returned by `CreateMutexW` and is closed exactly once.
                unsafe {
                    CloseHandle(self.handle);
                }
                self.handle = ptr::null_mut();
            }
        }
    }

    static TRAY_SENDER: OnceLock<Mutex<Option<Sender<TrayCommand>>>> = OnceLock::new();

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_SHOW_MAIN => {
                send_tray_cmd(TrayCommand::ShowMainWindow);
                0
            }
            WM_POWERBROADCAST if wparam == PBT_APMRESUMEAUTOMATIC as usize => {
                send_tray_cmd(TrayCommand::ResumeNetwork);
                1
            }
            WM_CLIPBOARD_SHORTCUT => {
                // Registration and removal must run on the thread owning hwnd.
                // SAFETY: hwnd is this thread's tray window for the duration of this message.
                unsafe {
                    if wparam == 0 {
                        UnregisterHotKey(hwnd, CLIPBOARD_HOTKEY);
                        1
                    } else {
                        RegisterHotKey(
                            hwnd,
                            CLIPBOARD_HOTKEY,
                            MOD_ALT | MOD_NOREPEAT,
                            u32::from(VK_V),
                        ) as LRESULT
                    }
                }
            }
            WM_HOTKEY if wparam == CLIPBOARD_HOTKEY as usize => {
                send_tray_cmd(TrayCommand::ClipboardHistory);
                0
            }
            WM_TRAY_CALLBACK => {
                let ev = (lparam as u32) & 0xffff;
                if ev == WM_LBUTTONDBLCLK {
                    send_tray_cmd(TrayCommand::ShowMainWindow);
                } else if ev == WM_RBUTTONUP {
                    // SAFETY: creating and destroying popup menu on the owning message thread.
                    unsafe {
                        let menu = CreatePopupMenu();
                        if !menu.is_null() {
                            let show_lbl = wide_nul("显示主窗口");
                            let quit_lbl = wide_nul("退出 HyperConnect-RS");
                            AppendMenuW(menu, MF_STRING, MENU_SHOW_ID, show_lbl.as_ptr());
                            AppendMenuW(menu, MF_STRING, MENU_QUIT_ID, quit_lbl.as_ptr());
                            let mut pt = POINT { x: 0, y: 0 };
                            GetCursorPos(&mut pt);
                            SetForegroundWindow(hwnd);
                            let cmd = TrackPopupMenu(
                                menu,
                                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN,
                                pt.x,
                                pt.y,
                                0,
                                hwnd,
                                ptr::null(),
                            );
                            DestroyMenu(menu);
                            if cmd as usize == MENU_SHOW_ID {
                                send_tray_cmd(TrayCommand::ShowMainWindow);
                            } else if cmd as usize == MENU_QUIT_ID {
                                send_tray_cmd(TrayCommand::QuitApp);
                            }
                        }
                    }
                }
                0
            }
            WM_CLOSE => {
                // SAFETY: valid HWND owned by this window proc.
                unsafe { DestroyWindow(hwnd) };
                0
            }
            WM_DESTROY => {
                // SAFETY: posts WM_QUIT to this tray thread's message loop only.
                unsafe {
                    UnregisterHotKey(hwnd, CLIPBOARD_HOTKEY);
                    PostQuitMessage(0);
                }
                0
            }
            _ => {
                // SAFETY: forwarding unhandled messages to default window procedure.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }

    fn send_tray_cmd(cmd: TrayCommand) {
        if let Some(m) = TRAY_SENDER.get()
            && let Ok(guard) = m.lock()
            && let Some(tx) = guard.as_ref()
        {
            let _ = tx.send(cmd);
        }
    }

    pub struct SystemTray {
        hwnd: usize,
        thread: Option<JoinHandle<()>>,
    }

    impl SystemTray {
        pub fn clipboard_shortcut(&self, enabled: bool) -> bool {
            let mut registered = 0;
            // SAFETY: the result pointer is local to this synchronous call.
            unsafe {
                SendMessageTimeoutW(
                    self.hwnd as HWND,
                    WM_CLIPBOARD_SHORTCUT,
                    usize::from(enabled),
                    0,
                    SMTO_ABORTIFHUNG,
                    200,
                    &mut registered,
                ) != 0
                    && registered != 0
            }
        }
        pub fn spawn(tooltip: &str, tx: Sender<TrayCommand>) -> Option<Self> {
            let slot = TRAY_SENDER.get_or_init(|| Mutex::new(None));
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(tx);
            }

            let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Option<usize>>();
            let tip = tooltip.to_string();
            let thread = thread::Builder::new()
                .name("hc-tray".into())
                .spawn(move || {
                    let class_name = wide_nul(TRAY_CLASS);
                    // SAFETY: hidden top-level window also receives power broadcasts.
                    unsafe {
                        let hinst = GetModuleHandleW(ptr::null());
                        let wc = WNDCLASSW {
                            lpfnWndProc: Some(tray_wnd_proc),
                            hInstance: hinst,
                            lpszClassName: class_name.as_ptr(),
                            ..core::mem::zeroed()
                        };
                        let _ = RegisterClassW(&wc);
                        let hwnd = CreateWindowExW(
                            0,
                            class_name.as_ptr(),
                            class_name.as_ptr(),
                            0,
                            0,
                            0,
                            0,
                            0,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            hinst,
                            ptr::null(),
                        );
                        if hwnd.is_null() {
                            let _ = ready_tx.send(None);
                            return;
                        }

                        let mut nid: NOTIFYICONDATAW = core::mem::zeroed();
                        nid.cbSize = core::mem::size_of::<NOTIFYICONDATAW>() as u32;
                        nid.hWnd = hwnd;
                        nid.uID = TRAY_ICON_ID;
                        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
                        nid.uCallbackMessage = WM_TRAY_CALLBACK;
                        // Share resource 1 with GPUI's Windows window class.
                        nid.hIcon = LoadIconW(hinst, ptr::without_provenance(1));
                        if nid.hIcon.is_null() {
                            nid.hIcon = LoadIconW(ptr::null_mut(), IDI_APPLICATION);
                        }
                        let tip_w: Vec<u16> = tip.encode_utf16().collect();
                        let copy_len = tip_w.len().min(nid.szTip.len() - 1);
                        nid.szTip[..copy_len].copy_from_slice(&tip_w[..copy_len]);
                        if Shell_NotifyIconW(NIM_ADD, &nid) == 0 {
                            DestroyWindow(hwnd);
                            let _ = ready_tx.send(None);
                            return;
                        }

                        let _ = ready_tx.send(Some(hwnd as usize));

                        let mut msg: MSG = core::mem::zeroed();
                        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }

                        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                    }
                })
                .ok()?;

            match ready_rx.recv().ok().flatten() {
                Some(hwnd) => Some(Self {
                    hwnd,
                    thread: Some(thread),
                }),
                None => {
                    let _ = thread.join();
                    None
                }
            }
        }
    }

    impl Drop for SystemTray {
        fn drop(&mut self) {
            if self.hwnd != 0 {
                // SAFETY: sending WM_CLOSE to our hidden tray window triggers cleanup & PostQuitMessage.
                unsafe {
                    PostMessageW(self.hwnd as *mut c_void, WM_CLOSE, 0, 0);
                }
                self.hwnd = 0;
            }
            if let Some(h) = self.thread.take() {
                let _ = h.join();
            }
            if let Some(m) = TRAY_SENDER.get()
                && let Ok(mut guard) = m.lock()
            {
                *guard = None;
            }
        }
    }
}

#[cfg(windows)]
pub use win_impl::{
    SingleInstanceGuard, SystemTray, local_timestamp_pair, open_external_uri, pick_folder_dialog,
    show_running,
};

#[cfg(not(windows))]
pub fn local_timestamp_pair() -> (String, String) {
    ("本地新建".into(), "刚刚".into())
}

#[cfg(not(windows))]
pub fn open_external_uri(_uri: &str) -> bool {
    false
}

#[cfg(not(windows))]
pub fn pick_folder_dialog(_title: &str) -> Option<std::path::PathBuf> {
    None
}

#[cfg(not(windows))]
pub struct SingleInstanceGuard;

#[cfg(not(windows))]
impl SingleInstanceGuard {
    pub fn acquire(_name: &str) -> Self {
        Self
    }
    pub fn already_running(&self) -> bool {
        false
    }
}

#[cfg(not(windows))]
pub struct SystemTray;

#[cfg(not(windows))]
impl SystemTray {
    pub fn clipboard_shortcut(&self, _enabled: bool) -> bool {
        false
    }
    pub fn spawn(_tooltip: &str, _tx: std::sync::mpsc::Sender<TrayCommand>) -> Option<Self> {
        None
    }
}

#[cfg(windows)]
mod startup {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Registry::*;
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }
    fn key() -> Vec<u16> {
        wide(r"Software\Microsoft\Windows\CurrentVersion\Run")
    }
    fn name() -> Vec<u16> {
        wide("HyperConnect-RS")
    }
    fn command(background: bool) -> Option<Vec<u16>> {
        let exe = std::env::current_exe().ok()?;
        let suffix = if background { "\" --background" } else { "\"" };
        Some(
            [34].into_iter()
                .chain(exe.as_os_str().encode_wide())
                .chain(wide(suffix))
                .collect(),
        )
    }
    pub fn startup_enabled() -> bool {
        let Some(cmd) = command(true) else { return false };
        let mut buf = vec![0u16; cmd.len() + 1];
        let mut len = (buf.len() * 2) as u32;
        // SAFETY: byte count corresponds to the writable buffer.
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key().as_ptr(),
                name().as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut len,
            )
        };
        if rc != 0 {
            return false;
        }
        buf.truncate(len as usize / 2);
        buf == cmd || command(false).is_some_and(|legacy| buf == legacy)
    }
    pub fn set_startup(enabled: bool) -> bool {
        let Some(cmd) = command(true) else { return false };
        let mut h = std::ptr::null_mut();
        // SAFETY: only the per-user Run key is opened and the handle is closed below.
        unsafe {
            if RegOpenKeyExW(HKEY_CURRENT_USER, key().as_ptr(), 0, KEY_SET_VALUE, &mut h) != 0 {
                return false;
            }
            let rc = if enabled {
                RegSetValueExW(
                    h,
                    name().as_ptr(),
                    0,
                    REG_SZ,
                    cmd.as_ptr().cast(),
                    (cmd.len() * 2) as u32,
                )
            } else {
                RegDeleteValueW(h, name().as_ptr())
            };
            RegCloseKey(h);
            (rc == 0 || (!enabled && rc == 2)) && startup_enabled() == enabled
        }
    }
}
#[cfg(windows)]
pub use startup::{set_startup, startup_enabled};
