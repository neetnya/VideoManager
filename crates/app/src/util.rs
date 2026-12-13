//! Win32 系统集成辅助：UTF-16 编码、播放器调用、资源管理器定位、
//! 回收站删除、现代文件/目录选择框与窗口指针存取。

use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use videomanager_core::models::{clean_absolute_path, path_map_key};
use windows::core::{w, PCSTR, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, SHFileOperationW, ShellExecuteW, FOF_ALLOWUNDO,
    FOF_NOCONFIRMATION, FOF_NOCONFIRMMKDIR, FOF_NOERRORUI, FOF_SILENT, FOS_FILEMUSTEXIST,
    FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FO_DELETE, SHFILEOPSTRUCTW,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNORMAL, WINDOW_LONG_PTR_INDEX};

const DRIVE_FIXED: u32 = 3;

/// 转为以 `\0` 结尾的 UTF-16 缓冲。
pub fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 转为不含末尾 `\0` 的 UTF-16 切片（供 DirectWrite `DrawText` 使用）。
pub fn to_wide_no_nul(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().collect()
}

/// 从以 `\0` 结尾的 UTF-16 缓冲区解码为 Rust `String`。
pub fn from_wide_slice(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// 尝试开启 Windows 10 1903+ / Windows 11 原生弹出菜单深色模式。
pub unsafe fn enable_dark_menus() {
    let Ok(module) = LoadLibraryW(w!("uxtheme.dll")) else {
        return;
    };
    if let Some(proc) = GetProcAddress(module, PCSTR(135usize as *const u8)) {
        let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(proc);
        let _ = set_mode(1); // AllowDark
    }
    if let Some(proc) = GetProcAddress(module, PCSTR(136usize as *const u8)) {
        let flush: unsafe extern "system" fn() = std::mem::transmute(proc);
        flush();
    }
}

/// 为窗口启用深色沉浸式属性与 Windows 11 原生圆角。
pub unsafe fn apply_dark_window_attributes(hwnd: HWND) {
    let dark = BOOL::from(true);
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        (&dark as *const BOOL).cast(),
        std::mem::size_of::<BOOL>() as u32,
    );
    let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        (&corner as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
        std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
    );
}

#[inline]
pub fn dip_to_px(dip: f32, dpi: u32) -> i32 {
    (dip * (dpi as f32) / 96.0).round() as i32
}

#[inline]
pub fn px_to_dip(px: i32, dpi: u32) -> f32 {
    (px as f32) * 96.0 / (dpi.max(96) as f32)
}

#[inline]
pub fn loword_i16(v: usize) -> i32 {
    (v as u16) as i16 as i32
}

#[inline]
pub fn hiword_i16(v: usize) -> i32 {
    ((v >> 16) as u16) as i16 as i32
}

#[cfg(target_pointer_width = "64")]
pub unsafe fn get_window_ptr(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX) -> isize {
    windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, index)
}

#[cfg(target_pointer_width = "64")]
pub unsafe fn set_window_ptr(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX, value: isize) -> isize {
    windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(hwnd, index, value)
}

#[cfg(target_pointer_width = "32")]
pub unsafe fn get_window_ptr(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX) -> isize {
    windows::Win32::UI::WindowsAndMessaging::GetWindowLongW(hwnd, index) as isize
}

#[cfg(target_pointer_width = "32")]
pub unsafe fn set_window_ptr(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX, value: isize) -> isize {
    windows::Win32::UI::WindowsAndMessaging::SetWindowLongW(hwnd, index, value as i32) as isize
}

/// 调用系统默认播放器打开视频文件；若直接关联失败则回退到 explorer.exe。
pub fn open_with_default_player(path: &str) -> bool {
    if !Path::new(path).is_file() {
        return false;
    }
    let target_w = to_wide(path);
    let ret = unsafe {
        ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(target_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (ret.0 as isize) > 32 {
        return true;
    }
    let arg_w = to_wide(&format!("\"{path}\""));
    let fallback = unsafe {
        ShellExecuteW(
            HWND::default(),
            w!("open"),
            w!("explorer.exe"),
            PCWSTR(arg_w.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    (fallback.0 as isize) > 32
}

/// 在资源管理器中选中文件或打开目录。
pub fn reveal_in_explorer(path: &str) {
    let p = Path::new(path);
    let arg = if p.is_file() {
        format!("/select,\"{path}\"")
    } else if p.is_dir() {
        format!("\"{path}\"")
    } else if let Some(parent) = p.parent().filter(|d| d.is_dir()) {
        format!("\"{}\"", parent.to_string_lossy())
    } else {
        return;
    };
    let arg_w = to_wide(&arg);
    unsafe {
        ShellExecuteW(
            HWND::default(),
            w!("open"),
            w!("explorer.exe"),
            PCWSTR(arg_w.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// 打开原生目录选择对话框。
pub fn pick_folder(owner: HWND, title: &str) -> Option<String> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
            .ok()?;
        let title_w = to_wide(title);
        let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));
        dialog.Show(owner).ok()?;
        let item = dialog.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0.cast()));
        text
    }
}

/// 打开原生 `ffmpeg.exe` 文件选择对话框。
pub fn pick_ffmpeg_exe(owner: HWND) -> Option<String> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST)
            .ok()?;
        let title_w = to_wide("选择 ffmpeg.exe");
        let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));
        let filters = [
            COMDLG_FILTERSPEC {
                pszName: w!("ffmpeg"),
                pszSpec: w!("ffmpeg.exe"),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("可执行文件"),
                pszSpec: w!("*.exe"),
            },
        ];
        let _ = dialog.SetFileTypes(&filters);
        dialog.Show(owner).ok()?;
        let item = dialog.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0.cast()));
        text
    }
}

/// 回收站删除执行结果。
#[derive(Debug, Clone, Copy)]
pub struct RecycleResult {
    pub error_code: i32,
}

/// 将指定文件列表移入 Windows 回收站（使用 `SHFileOperationW` + `FOF_ALLOWUNDO`）。
pub fn move_to_recycle_bin(paths: &[String]) -> RecycleResult {
    let mut seen = HashSet::new();
    let mut double_null: Vec<u16> = Vec::new();
    let mut count = 0usize;

    for raw in paths {
        if raw.trim().is_empty() {
            continue;
        }
        let clean = clean_absolute_path(Path::new(raw));
        let key = path_map_key(&clean);
        if !seen.insert(key) {
            continue;
        }
        if !Path::new(&clean).exists() {
            continue;
        }
        double_null.extend(OsStr::new(&clean).encode_wide());
        double_null.push(0);
        count += 1;
    }

    if count == 0 {
        return RecycleResult { error_code: 0 };
    }
    double_null.push(0);

    let flags =
        (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOCONFIRMMKDIR | FOF_SILENT | FOF_NOERRORUI).0
            as u16;
    let mut op = SHFILEOPSTRUCTW {
        hwnd: HWND::default(),
        wFunc: FO_DELETE,
        pFrom: PCWSTR(double_null.as_ptr()),
        pTo: PCWSTR::null(),
        fFlags: flags,
        fAnyOperationsAborted: BOOL(0),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };

    let code = unsafe { SHFileOperationW(&mut op) };
    RecycleResult { error_code: code }
}

/// 将 `SHFileOperationW` 错误码转为可读中文说明。
pub fn describe_recycle_error(code: i32) -> String {
    match code {
        0 => String::new(),
        0x71 => "回收站拒绝了该操作".to_string(),
        0x78 => "访问被拒绝（文件可能正被播放器占用）".to_string(),
        0x7C => "路径无效或目标不存在".to_string(),
        0x7D => "文件路径过长".to_string(),
        0x7E => "目标不支持此删除操作".to_string(),
        0x80 => "文件正被其他程序使用".to_string(),
        0x81 => "目标卷不支持回收站".to_string(),
        0x82 => "磁盘空间不足".to_string(),
        0xB7 => "当前已有其他删除操作正在进行".to_string(),
        other => format!("系统错误码 0x{other:X}"),
    }
}

/// 判断路径是否位于通常支持回收站的本地固定磁盘。
pub fn probably_recyclable(path: &str) -> bool {
    let clean = clean_absolute_path(Path::new(path));
    if clean.starts_with(r"\\") {
        return false;
    }
    let bytes = clean.as_bytes();
    if bytes.len() < 2 || bytes[1] != b':' {
        return false;
    }
    let root = format!("{}:\\", bytes[0] as char);
    let root_w = to_wide(&root);
    let drive_type = unsafe { GetDriveTypeW(PCWSTR(root_w.as_ptr())) };
    drive_type == DRIVE_FIXED
}

pub fn all_probably_recyclable(paths: &[String]) -> bool {
    paths.iter().all(|p| probably_recyclable(p))
}
