//! NextIDE kept running: closing the window hides it and NextIDE stays in the notification
//! area (Windows), so that showing it again — from its icon, the shortcut, or a file opened
//! with it — is instant, the solution, the servers and the tabs still loaded. A second launch
//! hands its request to the running NextIDE (`core::instance`).

use super::app::{App, Msg};
use crate::core::db::keys;
use crate::core::instance::{Listener, Request};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

/// What the background mode keeps.
#[derive(Default)]
pub struct Background {
    /// This NextIDE takes the requests of the next launches.
    pub listener: Option<Listener>,
    /// The main window's native handle (Windows), once known.
    pub window: Arc<AtomicIsize>,
    /// The window is hidden, NextIDE waiting in the background.
    pub hidden: Arc<AtomicBool>,
    /// A tab has unsaved changes (read by the listening thread: a hidden NextIDE without any
    /// quits at once when an update asks).
    pub unsaved: Arc<AtomicBool>,
    #[cfg(windows)]
    pub tray: Option<tray::Tray>,
    /// Quitting for real (File > Exit, the icon's Quit), not hiding.
    pub quitting: bool,
}

/// Whether NextIDE can wait hidden in the background on this system (it needs the
/// notification-area icon to be found again).
pub fn supported() -> bool {
    cfg!(windows)
}

impl App {
    /// The background setting (on by default where supported).
    pub(super) fn keep_in_background(&self) -> bool {
        supported() && self.db.setting_bool(keys::SYSTEM_BACKGROUND, true)
    }

    /// Takes the requests of the next launches, and (Windows) shows the icon.
    pub(super) fn start_background(&mut self) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let window = self.background.window.clone();
        let hidden = self.background.hidden.clone();
        let unsaved = self.background.unsaved.clone();
        let root = self.paths.root.clone();
        self.background.listener = Listener::start(&self.paths.root, move |request| {
            // An update asks to quit: hidden with nothing to save, at once (a hidden window gets
            // no frame; its session was saved when it was hidden).
            if request.quit && hidden.load(Ordering::Relaxed) && !unsaved.load(Ordering::Relaxed) {
                crate::core::instance::forget(&root);
                std::process::exit(0);
            }
            // A hidden window does not draw (Windows): shown first, then the request handled.
            show_native(&window, &hidden);
            let _ = tx.send(Msg::Instance(request));
            ctx.request_repaint();
        });
        #[cfg(windows)]
        if self.keep_in_background() {
            self.start_tray();
        }
    }

    #[cfg(windows)]
    pub(super) fn start_tray(&mut self) {
        if self.background.tray.is_some() {
            return;
        }
        let (open_tx, quit_tx) = (self.tx.clone(), self.tx.clone());
        let (open_ctx, quit_ctx) = (self.ctx.clone(), self.ctx.clone());
        let (open_window, quit_window) = (self.background.window.clone(), self.background.window.clone());
        let (open_hidden, quit_hidden) = (self.background.hidden.clone(), self.background.hidden.clone());
        self.background.tray = tray::Tray::start(
            crate::core::i18n::tr("Open NextIDE").to_string(),
            crate::core::i18n::tr("Quit NextIDE").to_string(),
            Arc::new(move || {
                show_native(&open_window, &open_hidden);
                let _ = open_tx.send(Msg::Instance(Request::default()));
                open_ctx.request_repaint();
            }),
            Arc::new(move || {
                show_native(&quit_window, &quit_hidden);
                let _ = quit_tx.send(Msg::Quit);
                quit_ctx.request_repaint();
            }),
        );
    }

    /// Remembers the main window's native handle (at creation: a window started hidden draws
    /// no frame; else the first frames).
    pub fn track_window(&mut self, window: &impl raw_window_handle::HasWindowHandle) {
        if self.background.window.load(Ordering::Relaxed) != 0 {
            return;
        }
        #[cfg(windows)]
        {
            use raw_window_handle::RawWindowHandle;
            if let Ok(handle) = window.window_handle() {
                if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                    self.background.window.store(win32.hwnd.get(), Ordering::Relaxed);
                }
            }
        }
        #[cfg(not(windows))]
        let _ = window;
    }

    /// The close button: the window hides and NextIDE waits in the background, unless it is
    /// quitting or the setting is off. Returns true when the close was turned into hiding.
    pub(super) fn close_to_background(&mut self, ctx: &egui::Context) -> bool {
        self.background.unsaved.store(self.docs.iter().any(|d| d.buffer.is_modified() && !d.read_only), Ordering::Relaxed);
        if self.background.quitting || !self.keep_in_background() || !ctx.input(|i| i.viewport().close_requested()) {
            return false;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        self.save_session();
        self.background.hidden.store(true, Ordering::Relaxed);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        #[cfg(windows)]
        self.start_tray();
        true
    }

    /// Quits for real (File > Exit, the icon's Quit, an update, the end of a scenario).
    pub(super) fn quit(&mut self) {
        self.background.quitting = true;
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Starts NextIDE again (`start` launches the new process) and quits this one, the files
    /// saved. This instance stops taking the requests of the next launches first: the new
    /// process must not hand itself over to this one, about to quit.
    pub(super) fn relaunch(&mut self, start: impl FnOnce(&std::path::Path) -> Result<(), String>) {
        self.save_all();
        self.save_session();
        let Ok(executable) = std::env::current_exe() else { return };
        self.background.listener = None;
        match start(&executable) {
            Ok(()) => self.quit(),
            Err(error) => {
                self.start_background();
                self.error(error);
            }
        }
    }

    /// Shows the window again, in front.
    pub(super) fn show_window(&mut self) {
        self.background.hidden.store(false, Ordering::Relaxed);
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    /// A launch handed its request over: the window comes back with what it asked to open.
    pub(super) fn on_instance_request(&mut self, request: Request) {
        // An update is about to start the new version: the files saved, this one quits.
        if request.quit {
            self.save_all();
            self.save_session();
            self.quit();
            return;
        }
        let was_hidden = self.background.hidden.load(Ordering::Relaxed);
        self.show_window();
        if let Some(path) = request.open {
            let same = self.solution.as_ref().is_some_and(|s| crate::core::paths::same_path(&s.path, &path) || crate::core::paths::same_path(&s.root, &path));
            if !same {
                // Hidden, the window is free to take it; shown, the user chooses where.
                if was_hidden || self.solution.is_none() {
                    self.open_solution(&path);
                } else {
                    self.request_open_solution(&path);
                }
            }
        }
        for file in &request.files {
            self.open_file(file);
        }
        if let (Some((line, column)), Some(doc)) = (request.goto, self.docs.get_mut(self.active)) {
            doc.goto(line.saturating_sub(1), column, 0);
        }
    }
}

/// Shows the main window with the system's own calls, which works while it is hidden (a
/// hidden window gets no frame to run egui's commands in).
fn show_native(window: &AtomicIsize, hidden: &AtomicBool) {
    if !hidden.load(Ordering::Relaxed) {
        return;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SW_SHOW, SetForegroundWindow, ShowWindow};
        let handle = window.load(Ordering::Relaxed);
        if handle != 0 {
            // SAFETY: the handle is the main window's, alive while the application runs.
            unsafe {
                ShowWindow(handle as _, SW_SHOW);
                SetForegroundWindow(handle as _);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = window;
}

/// The icon of the notification area (Windows): a click shows NextIDE, its menu opens or
/// quits it.
#[cfg(windows)]
pub mod tray {
    use std::sync::Mutex;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, HWND_MESSAGE, IDI_APPLICATION, LoadIconW, MF_SEPARATOR,
        MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage,
        WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW,
    };

    const CALLBACK: u32 = WM_APP + 1;
    const OPEN: usize = 1;
    const QUIT: usize = 2;

    type Action = std::sync::Arc<dyn Fn() + Send + Sync>;

    #[derive(Clone)]
    struct Handlers {
        open_label: Vec<u16>,
        quit_label: Vec<u16>,
        open: Action,
        quit: Action,
        taskbar_created: u32,
    }

    static HANDLERS: Mutex<Option<Handlers>> = Mutex::new(None);

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub struct Tray {
        window: isize,
    }

    impl Tray {
        /// Adds the icon; its window and messages live on a thread of their own.
        pub fn start(open_label: String, quit_label: String, open: Action, quit: Action) -> Option<Tray> {
            let (tx, rx) = std::sync::mpsc::channel::<isize>();
            std::thread::Builder::new()
                .name("nextide-tray".into())
                .spawn(move || {
                    // SAFETY: Win32 calls with valid, owned buffers; the window lives on this thread.
                    unsafe {
                        let instance = GetModuleHandleW(std::ptr::null());
                        let class = wide("NextIDETrayWindow");
                        let mut wc: WNDCLASSW = std::mem::zeroed();
                        wc.lpfnWndProc = Some(window_proc);
                        wc.hInstance = instance;
                        wc.lpszClassName = class.as_ptr();
                        RegisterClassW(&wc);
                        let window = CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), instance, std::ptr::null());
                        if window.is_null() {
                            let _ = tx.send(0);
                            return;
                        }
                        *HANDLERS.lock().unwrap_or_else(|p| p.into_inner()) = Some(Handlers { open_label: wide(&open_label), quit_label: wide(&quit_label), open, quit, taskbar_created: RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) });
                        add_icon(window);
                        let _ = tx.send(window as isize);
                        let mut message: MSG = std::mem::zeroed();
                        while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                            TranslateMessage(&message);
                            DispatchMessageW(&message);
                        }
                    }
                })
                .ok()?;
            let window = rx.recv().ok().filter(|w| *w != 0)?;
            Some(Tray { window })
        }
    }

    impl Drop for Tray {
        fn drop(&mut self) {
            // SAFETY: asks the tray thread to remove the icon and end.
            unsafe {
                PostMessageW(self.window as HWND, WM_CLOSE, 0, 0);
            }
        }
    }

    /// The icon embedded in the executable (resource 1), else the system's.
    unsafe fn icon_data(window: HWND) -> NOTIFYICONDATAW {
        // SAFETY: plain Win32 structure and calls.
        unsafe {
            let mut data: NOTIFYICONDATAW = std::mem::zeroed();
            data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            data.hWnd = window;
            data.uID = 1;
            data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
            data.uCallbackMessage = CALLBACK;
            let mut icon = LoadIconW(GetModuleHandleW(std::ptr::null()), 1 as _);
            if icon.is_null() {
                icon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION);
            }
            data.hIcon = icon;
            for (slot, unit) in data.szTip.iter_mut().zip("NextIDE".encode_utf16()) {
                *slot = unit;
            }
            data
        }
    }

    unsafe fn add_icon(window: HWND) {
        // SAFETY: the structure is filled for this window.
        unsafe {
            let data = icon_data(window);
            Shell_NotifyIconW(NIM_ADD, &data);
        }
    }

    unsafe extern "system" fn window_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // SAFETY: called by the system on the tray thread with its own window.
        unsafe {
            // A copy: the menu below runs a message loop that comes back here.
            let handlers = HANDLERS.lock().unwrap_or_else(|p| p.into_inner()).clone();
            if handlers.as_ref().is_some_and(|h| h.taskbar_created != 0 && message == h.taskbar_created) {
                add_icon(window); // Explorer restarted: the icon again.
                return 0;
            }
            match message {
                CALLBACK => {
                    let event = (lparam & 0xffff) as u32;
                    match event {
                        WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                            if let Some(h) = handlers.as_ref() {
                                (h.open)();
                            }
                        }
                        WM_RBUTTONUP | WM_CONTEXTMENU => {
                            let Some(h) = handlers.as_ref() else { return 0 };
                            let menu = CreatePopupMenu();
                            AppendMenuW(menu, MF_STRING, OPEN, h.open_label.as_ptr());
                            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                            AppendMenuW(menu, MF_STRING, QUIT, h.quit_label.as_ptr());
                            let mut point: POINT = std::mem::zeroed();
                            GetCursorPos(&mut point);
                            // The menu closes when it loses the focus only if its window is in front.
                            SetForegroundWindow(window);
                            let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, point.x, point.y, 0, window, std::ptr::null()) as usize;
                            DestroyMenu(menu);
                            match chosen {
                                OPEN => (h.open)(),
                                QUIT => (h.quit)(),
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                    0
                }
                WM_CLOSE => {
                    let data = icon_data(window);
                    Shell_NotifyIconW(NIM_DELETE, &data);
                    DestroyWindow(window);
                    0
                }
                WM_DESTROY => {
                    PostQuitMessage(0);
                    0
                }
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }
}

// ------------------------------------------------------------------------ settings

impl App {
    /// "Open with" follows the setting (on by default on Windows): registered for this
    /// executable at start-up (again when NextIDE was moved), in the background.
    pub(super) fn sync_open_with(&mut self) {
        if !crate::core::system::supports_open_with() || self.startup.automated() {
            return;
        }
        let wanted = self.db.setting_bool(keys::SYSTEM_OPEN_WITH, cfg!(windows));
        let Ok(exe) = std::env::current_exe() else { return };
        self.spawn(move |_, _| {
            if wanted && !crate::core::system::open_with_registered(&exe) {
                let _ = crate::core::system::register_open_with(&exe);
            }
        });
    }

    /// Settings > Workspace: the background, the start at login, "Open with".
    pub(super) fn system_settings(&mut self, ui: &mut egui::Ui, th: &super::theme::Theme) {
        use super::widgets;
        let c = th.c;
        // The same rows as the other settings.
        let setting_row = |ui: &mut egui::Ui, title: &str, detail: &str, add: &mut dyn FnMut(&mut egui::Ui)| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(270.0);
                    widgets::text(ui, title, widgets::label(), c.on_surface);
                    if !detail.is_empty() {
                        ui.add(egui::Label::new(egui::RichText::new(crate::core::i18n::tr(detail)).font(widgets::small()).color(c.on_surface_variant)).wrap());
                    }
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| add(ui));
            });
            ui.add_space(4.0);
        };
        ui.add_space(6.0);
        widgets::text(ui, "SYSTEM", widgets::label_small(), th.c.primary);
        let mut background = self.keep_in_background();
        let detail = if supported() {
            "Closing the window keeps NextIDE in the notification area, solution and servers loaded: opening it again, or a file with it, is instant. Quit from the icon's menu or File > Exit."
        } else {
            "Windows only for now: elsewhere, closing the window quits NextIDE."
        };
        setting_row(ui, "Keep running in the background", detail, &mut |ui| {
            ui.add_enabled_ui(supported(), |ui| {
                widgets::switch(ui, th, &mut background);
            });
        });
        if supported() && background != self.keep_in_background() {
            self.db.set_setting_bool(keys::SYSTEM_BACKGROUND, background);
            #[cfg(windows)]
            if background {
                self.start_tray();
            } else {
                self.background.tray = None;
            }
        }

        let enabled = *self.autostart.get_or_insert_with(crate::core::system::autostart_enabled);
        let mut autostart = enabled;
        setting_row(ui, "Start with the system", "NextIDE starts when you log in, hidden in the background (where supported), so that it opens at once.", &mut |ui| {
            widgets::switch(ui, th, &mut autostart);
        });
        if autostart != enabled {
            match std::env::current_exe().map_err(|e| e.to_string()).and_then(|exe| crate::core::system::set_autostart(autostart, &exe)) {
                Ok(()) => self.autostart = Some(autostart),
                Err(error) => self.error(error),
            }
        }

        if crate::core::system::supports_open_with() {
            let registered = self.db.setting_bool(keys::SYSTEM_OPEN_WITH, cfg!(windows));
            let mut open_with = registered;
            let detail = if cfg!(windows) {
                "NextIDE in Windows' \"Open with\" for every file type it supports (.cs, .sln, .csproj, .md, .json…); the default application of each type is left as it is."
            } else {
                "A desktop entry offers NextIDE in \"Open with\" for the file types it supports."
            };
            setting_row(ui, "Show in \"Open with\"", detail, &mut |ui| {
                widgets::switch(ui, th, &mut open_with);
            });
            if open_with != registered {
                self.db.set_setting_bool(keys::SYSTEM_OPEN_WITH, open_with);
                let result = std::env::current_exe().map_err(|e| e.to_string()).and_then(|exe| if open_with { crate::core::system::register_open_with(&exe) } else { crate::core::system::unregister_open_with() });
                match result {
                    Ok(()) => self.toast(if open_with { crate::core::i18n::tr("NextIDE is offered in \"Open with\".") } else { crate::core::i18n::tr("NextIDE is no longer offered in \"Open with\".") }, None),
                    Err(error) => self.error(error),
                }
            }
        }
    }
}
