//! VideoManager — 基于原生 Win32 + Direct2D / DirectWrite 的本地媒体库管理器。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    eprintln!("VideoManager 桌面端仅支持 Windows 10 / 11。");
}

#[cfg(windows)]
mod dialogs;
#[cfg(windows)]
mod hit_test;
#[cfg(windows)]
mod renderer;
#[cfg(windows)]
mod state;
#[cfg(windows)]
mod text_input;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod util;
#[cfg(windows)]
mod window;
#[cfg(windows)]
mod worker;

#[cfg(windows)]
fn main() {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

    let main_tid = std::thread::current().id();
    std::panic::set_hook(Box::new(move |info| {
        eprintln!("VideoManager panic: {info}");
        append_crash_log(&format!("{info}"));
        let will_abort = cfg!(panic = "abort") || std::thread::current().id() == main_tid;
        if will_abort {
            let msg = util::to_wide(&format!("程序发生未处理的错误，即将退出：\n\n{info}"));
            let title = util::to_wide("VideoManager - 错误");
            unsafe {
                MessageBoxW(
                    HWND::default(),
                    PCWSTR(msg.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    MB_OK | MB_ICONERROR,
                );
            }
        }
    }));

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        util::enable_dark_menus();
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
        let run_res = window::run();
        if let Err(err) = run_res {
            let msg = util::to_wide(&format!("窗口初始化失败：\n\n{err}"));
            let title = util::to_wide("VideoManager - 启动失败");
            MessageBoxW(
                HWND::default(),
                PCWSTR(msg.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_OK | MB_ICONERROR,
            );
        }
        if com_ok {
            CoUninitialize();
        }
    }
}

#[cfg(windows)]
fn append_crash_log(detail: &str) {
    use std::io::Write;
    let storage = videomanager_core::storage::AppStorage::open(None);
    let path = storage.data_dir().join("crash.log");
    let ts = videomanager_core::models::now_unix_secs();
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "[{ts}] {detail}");
    }
}
