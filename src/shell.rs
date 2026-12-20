//! Windows shell integration: one running instance, tray icon, notifications and autostart.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Bring the main window back (tray click, notification click, second launch).
    Open,
    Exit,
}

#[cfg(windows)]
pub use imp::*;
#[cfg(not(windows))]
pub use fallback::*;

#[cfg(not(windows))]
mod fallback {
    use super::Event;
    pub fn claim_instance(_: bool, _: impl Fn(Event) + Send + Sync + 'static) -> bool { true }
    pub fn start(_: impl Fn(Event) + Send + Sync + 'static) {}
    pub fn set_icon_visible(_: bool) {}
    pub fn notify(_: &str, _: &str) {}
    pub fn notify_and_wait(_: &str, _: &str, _: std::time::Duration) {}
    pub fn set_autostart(_: bool) -> std::io::Result<()> { Ok(()) }
    pub fn point_on_screen(_: i32, _: i32) -> bool { true }
}

#[cfg(windows)]
mod imp {
    use super::Event;
    use std::sync::{Mutex, OnceLock, mpsc};
    use windows::Win32::Foundation::{
        ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromPoint};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, CreateMutexW, INFINITE, OpenEventW, SetEvent, WaitForSingleObject,
    };
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
        DispatchMessageW, GetCursorPos, GetMessageW, HICON, HWND_MESSAGE, IMAGE_ICON,
        KillTimer, LR_DEFAULTCOLOR, LoadImageW, MF_SEPARATOR, MF_STRING, MSG, PostMessageW,
        RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, SetTimer, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP, WM_CONTEXTMENU,
        WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
        WS_EX_TOOLWINDOW, WS_OVERLAPPED, SYSTEM_METRICS_INDEX, GetSystemMetrics,
    };
    use windows::core::{PCWSTR, w};

    const CALLBACK: u32 = WM_APP + 10;
    const SHOW_ICON: u32 = WM_APP + 1;
    const HIDE_ICON: u32 = WM_APP + 2;
    const NOTIFY: u32 = WM_APP + 3;
    const BALLOON_USER_CLICK: u32 = 0x0405; // WM_USER + 5
    const TEMPORARY_TIMER: usize = 1;
    const MENU_OPEN: usize = 1;
    const MENU_EXIT: usize = 2;
    const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");

    type Handler = Box<dyn Fn(Event) + Send + Sync>;
    static HANDLER: OnceLock<Handler> = OnceLock::new();
    static TRAY_WINDOW: Mutex<isize> = Mutex::new(0);
    static BALLOON: Mutex<Option<(String, String)>> = Mutex::new(None);
    static STATE: Mutex<State> = Mutex::new(State { wanted: false, present: false });

    struct State {
        /// The user turned the tray icon on.
        wanted: bool,
        /// An icon is currently in the notification area.
        present: bool,
    }

    fn emit(event: Event) {
        if let Some(handler) = HANDLER.get() {
            handler(event);
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn fill(target: &mut [u16], text: &str) {
        let limit = target.len() - 1;
        for (slot, unit) in target.iter_mut().zip(text.encode_utf16().take(limit)) {
            *slot = unit;
        }
    }

    /// Claims the single running instance. `false` means another one already runs and was
    /// asked to show its window, so this process should exit.
    pub fn claim_instance(handler: impl Fn(Event) + Send + Sync + 'static) -> bool {
        let mutex_name = wide("Local\\FilEx.Instance");
        let event_name = wide("Local\\FilEx.Show");
        unsafe {
            let Ok(mutex) = CreateMutexW(None, true, PCWSTR(mutex_name.as_ptr())) else {
                return true;
            };
            if GetLastError() == ERROR_ALREADY_EXISTS {
                if let Ok(event) = OpenEventW(
                    windows::Win32::System::Threading::EVENT_MODIFY_STATE,
                    false,
                    PCWSTR(event_name.as_ptr()),
                ) {
                    let _ = SetEvent(event);
                }
                return false;
            }
            // The handle is deliberately never closed: the mutex lives until the process ends.
            let _ = mutex;
            let Ok(event) = CreateEventW(None, false, false, PCWSTR(event_name.as_ptr())) else {
                return true;
            };
            let raw = event.0 as isize;
            let _ = std::thread::Builder::new().name("instance-signal".into()).spawn(move || {
                let event = HANDLE(raw as *mut _);
                loop {
                    if WaitForSingleObject(event, INFINITE).0 != 0 {
                        break;
                    }
                    handler(Event::Open);
                }
            });
        }
        true
    }

    /// Starts the tray window. The icon itself only appears after `set_icon_visible(true)`.
    pub fn start(handler: impl Fn(Event) + Send + Sync + 'static) {
        if HANDLER.set(Box::new(handler)).is_err() {
            return;
        }
        let (ready, wait) = mpsc::channel();
        let _ = std::thread::Builder::new().name("tray".into()).spawn(move || unsafe {
            let Ok(module) = GetModuleHandleW(None) else {
                return;
            };
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: module.into(),
                lpszClassName: w!("FilExTrayWindow"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let Ok(window) = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("FilExTrayWindow"),
                w!("FilEx"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(module.into()),
                None,
            ) else {
                return;
            };
            *TRAY_WINDOW.lock().expect("tray window lock poisoned") = window.0 as isize;
            let _ = ready.send(());
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        });
        let _ = wait.recv_timeout(std::time::Duration::from_secs(2));
    }

    fn post(message: u32) {
        let window = *TRAY_WINDOW.lock().expect("tray window lock poisoned");
        if window != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(window as *mut _)), message, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn set_icon_visible(visible: bool) {
        post(if visible { SHOW_ICON } else { HIDE_ICON });
    }

    pub fn notify(title: &str, message: &str) {
        *BALLOON.lock().expect("balloon lock poisoned") = Some((title.to_owned(), message.to_owned()));
        post(NOTIFY);
    }

    /// For a process without a window (an Explorer conversion): shows a notification and keeps
    /// the process alive long enough to be seen. Clicking it opens FilEx.
    pub fn notify_and_wait(title: &str, message: &str, wait: std::time::Duration) {
        start(|event| {
            if event == Event::Open
                && let Ok(executable) = std::env::current_exe()
            {
                let _ = std::process::Command::new(executable).spawn();
            }
        });
        notify(title, message);
        std::thread::sleep(wait);
    }

    unsafe fn icon_data(window: HWND) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: 1,
            ..Default::default()
        };
        unsafe {
            let size = GetSystemMetrics(SYSTEM_METRICS_INDEX(49)); // SM_CXSMICON
            // Resource 1 is the application icon; a resource id travels in the pointer value.
            if let Ok(module) = GetModuleHandleW(None)
                && let Ok(icon) = LoadImageW(
                    Some(module.into()),
                    PCWSTR(std::ptr::without_provenance::<u16>(1)),
                    IMAGE_ICON,
                    size,
                    size,
                    LR_DEFAULTCOLOR,
                )
            {
                data.hIcon = HICON(icon.0);
            }
        }
        data
    }

    unsafe fn add_icon(window: HWND) {
        let mut state = STATE.lock().expect("tray state lock poisoned");
        if state.present {
            return;
        }
        unsafe {
            let mut data = icon_data(window);
            data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
            data.uCallbackMessage = CALLBACK;
            fill(&mut data.szTip, "FilEx");
            state.present = Shell_NotifyIconW(NIM_ADD, &data).as_bool();
        }
    }

    unsafe fn remove_icon(window: HWND) {
        let mut state = STATE.lock().expect("tray state lock poisoned");
        if !state.present {
            return;
        }
        unsafe {
            let data = icon_data(window);
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        }
        state.present = false;
    }

    unsafe fn show_balloon(window: HWND) {
        let Some((title, message)) = BALLOON.lock().expect("balloon lock poisoned").take() else {
            return;
        };
        unsafe {
            add_icon(window);
            let mut data = icon_data(window);
            data.uFlags = NIF_INFO;
            data.dwInfoFlags = NIIF_INFO;
            fill(&mut data.szInfoTitle, &title);
            fill(&mut data.szInfo, &message);
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
            if !STATE.lock().expect("tray state lock poisoned").wanted {
                // Remove the temporary icon again once the notification has had its time.
                SetTimer(Some(window), TEMPORARY_TIMER, 9000, None);
            }
        }
    }

    unsafe fn show_menu(window: HWND) {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN, w!("Open FilEx"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, MENU_EXIT, w!("Exit"));
            let mut point = POINT::default();
            let _ = GetCursorPos(&mut point);
            // Without this the menu would not close when the user clicks elsewhere.
            let _ = SetForegroundWindow(window);
            let choice = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                None,
                window,
                None,
            );
            let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            match choice.0 as usize {
                MENU_OPEN => emit(Event::Open),
                MENU_EXIT => emit(Event::Exit),
                _ => {}
            }
        }
    }

    static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

    unsafe extern "system" fn procedure(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            let taskbar = *TASKBAR_CREATED.get_or_init(|| RegisterWindowMessageW(w!("TaskbarCreated")));
            match message {
                SHOW_ICON => {
                    STATE.lock().expect("tray state lock poisoned").wanted = true;
                    add_icon(window);
                    LRESULT(0)
                }
                HIDE_ICON => {
                    STATE.lock().expect("tray state lock poisoned").wanted = false;
                    remove_icon(window);
                    LRESULT(0)
                }
                NOTIFY => {
                    show_balloon(window);
                    LRESULT(0)
                }
                WM_TIMER if wparam.0 == TEMPORARY_TIMER => {
                    let _ = KillTimer(Some(window), TEMPORARY_TIMER);
                    if !STATE.lock().expect("tray state lock poisoned").wanted {
                        remove_icon(window);
                    }
                    LRESULT(0)
                }
                CALLBACK => {
                    match (lparam.0 as u32) & 0xFFFF {
                        WM_LBUTTONUP | WM_LBUTTONDBLCLK | BALLOON_USER_CLICK => emit(Event::Open),
                        WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(window),
                        _ => {}
                    }
                    LRESULT(0)
                }
                _ if message == taskbar => {
                    // Explorer restarted: the icon is gone and has to be added again.
                    let wanted = {
                        let mut state = STATE.lock().expect("tray state lock poisoned");
                        state.present = false;
                        state.wanted
                    };
                    if wanted {
                        add_icon(window);
                    }
                    LRESULT(0)
                }
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }

    /// Adds or removes the per-user autostart entry for the running executable.
    pub fn set_autostart(enabled: bool) -> std::io::Result<()> {
        unsafe {
            if enabled {
                let executable = std::env::current_exe()?;
                let command = wide(&format!("\"{}\" --tray", executable.display()));
                let bytes = std::slice::from_raw_parts(command.as_ptr().cast::<u8>(), command.len() * 2);
                let status = RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    RUN_KEY,
                    w!("FilEx"),
                    REG_SZ.0,
                    Some(bytes.as_ptr().cast()),
                    bytes.len() as u32,
                );
                if status.is_err() {
                    return Err(std::io::Error::other("Could not write the Windows startup entry."));
                }
            } else {
                // A missing value already means "off".
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("FilEx"));
            }
        }
        Ok(())
    }

    /// Whether this point lies on any connected monitor.
    pub fn point_on_screen(x: i32, y: i32) -> bool {
        unsafe { !MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL).is_invalid() }
    }

}
