//! 嵌入 Direct2D 圆角边框内的原生 Win32 `EDIT` 子控件封装。
//!
//! 保留 Windows 原生中文输入法（IME）候选窗定位、剪贴板快捷键、光标与选区体验，
//! 同时通过 `WM_CTLCOLOREDIT` 与主窗口深色主题无缝融合。

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Gdi::{
    CreateFontIndirectW, CreateSolidBrush, DeleteObject, SetBkColor, SetTextColor,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC,
    HFONT, HGDIOBJ, LOGFONTW, OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{EM_SETCUEBANNER, EM_SETSEL};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetFocus, VK_A, VK_CONTROL, VK_ESCAPE, VK_F, VK_F5, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, GetParent, GetWindowTextLengthW,
    GetWindowTextW, MoveWindow,
    PostMessageW, SendMessageW, SetWindowTextW, ShowWindow, ES_AUTOHSCROLL, ES_LEFT, GWLP_USERDATA,
    GWLP_WNDPROC, HMENU, SW_HIDE, SW_SHOWNA, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CHAR,
    WM_KEYDOWN, WM_NCDESTROY, WM_SETFONT, WNDPROC, WS_CHILD, WS_TABSTOP,
};

use crate::theme;
use crate::util;

pub const WM_APP_INPUT_ENTER: u32 = WM_APP + 20;
pub const WM_APP_INPUT_ESCAPE: u32 = WM_APP + 21;
pub const WM_APP_INPUT_SHORTCUT_F5: u32 = WM_APP + 22;
pub const WM_APP_INPUT_SHORTCUT_FIND: u32 = WM_APP + 23;

struct SubclassData {
    prev_proc: isize,
    control_id: u16,
}

pub struct DarkTextInput {
    hwnd: HWND,
    font: HFONT,
    bg_brush: HBRUSH,
    visible: bool,
    suppress_change: bool,
    last_px: (i32, i32, i32, i32),
}

impl DarkTextInput {
    pub unsafe fn new(
        parent: HWND,
        control_id: u16,
        placeholder: &str,
        dpi: u32,
        font_dip: f32,
    ) -> windows::core::Result<Self> {
        let hmodule = GetModuleHandleW(None)?;
        let style =
            WINDOW_STYLE(WS_CHILD.0 | WS_TABSTOP.0 | (ES_LEFT as u32) | (ES_AUTOHSCROLL as u32));
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            w!(""),
            style,
            0,
            0,
            10,
            10,
            parent,
            HMENU(control_id as usize as *mut core::ffi::c_void),
            HINSTANCE(hmodule.0),
            None,
        )?;

        let font = create_ui_font(dpi, font_dip, false);
        let bg_brush = CreateSolidBrush(theme::GDI_INPUT_BG);
        SendMessageW(hwnd, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(0));

        let cue = util::to_wide(placeholder);
        SendMessageW(hwnd, EM_SETCUEBANNER, WPARAM(1), LPARAM(cue.as_ptr() as isize));

        let prev_proc =
            util::set_window_ptr(hwnd, GWLP_WNDPROC, edit_subclass_proc as *const () as usize as isize);
        let data = Box::new(SubclassData {
            prev_proc,
            control_id,
        });
        util::set_window_ptr(hwnd, GWLP_USERDATA, Box::into_raw(data) as isize);

        Ok(Self {
            hwnd,
            font,
            bg_brush,
            visible: false,
            suppress_change: false,
            last_px: (0, 0, 0, 0),
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn is_focused(&self) -> bool {
        unsafe { GetFocus() == self.hwnd }
    }

    pub fn is_suppressing_change(&self) -> bool {
        self.suppress_change
    }

    pub fn text(&self) -> String {
        unsafe {
            let len = GetWindowTextLengthW(self.hwnd);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let read = GetWindowTextW(self.hwnd, &mut buf);
            if read <= 0 {
                String::new()
            } else {
                util::from_wide_slice(&buf[..read as usize])
            }
        }
    }

    pub fn set_text(&mut self, text: &str) {
        if self.text() == text {
            return;
        }
        self.suppress_change = true;
        let wide = util::to_wide(text);
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(wide.as_ptr()));
        }
        self.suppress_change = false;
    }

    pub fn update_dpi(&mut self, dpi: u32, font_dip: f32) {
        unsafe {
            let next_font = create_ui_font(dpi, font_dip, false);
            SendMessageW(self.hwnd, WM_SETFONT, WPARAM(next_font.0 as usize), LPARAM(1));
            if !self.font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
            self.font = next_font;
        }
    }

    pub fn set_bounds(&mut self, rect_dip: Option<D2D_RECT_F>, dpi: u32) {
        unsafe {
            match rect_dip {
                Some(r) => {
                    let x = util::dip_to_px(r.left, dpi);
                    let y = util::dip_to_px(r.top, dpi);
                    let w = util::dip_to_px(r.right - r.left, dpi).max(1);
                    let h = util::dip_to_px(r.bottom - r.top, dpi).max(1);
                    let next = (x, y, w, h);
                    if self.last_px != next {
                        let _ = MoveWindow(self.hwnd, x, y, w, h, BOOL::from(true));
                        self.last_px = next;
                    }
                    if !self.visible {
                        let _ = ShowWindow(self.hwnd, SW_SHOWNA);
                        self.visible = true;
                    }
                }
                None => {
                    if self.visible {
                        let _ = ShowWindow(self.hwnd, SW_HIDE);
                        self.visible = false;
                    }
                }
            }
        }
    }

    pub unsafe fn handle_ctlcolor(&self, hdc: HDC) -> LRESULT {
        SetTextColor(hdc, theme::GDI_TEXT);
        SetBkColor(hdc, theme::GDI_INPUT_BG);
        LRESULT(self.bg_brush.0 as isize)
    }
}

impl Drop for DarkTextInput {
    fn drop(&mut self) {
        unsafe {
            if !self.font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
            if !self.bg_brush.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.bg_brush.0));
            }
        }
    }
}

/// 创建按 DPI 缩放的 `Microsoft YaHei UI` GDI 字体（用于原生输入框与模态框）。
pub unsafe fn create_ui_font(dpi: u32, size_dip: f32, semibold: bool) -> HFONT {
    let mut lf = LOGFONTW::default();
    lf.lfHeight = -((size_dip * (dpi as f32) / 96.0).round() as i32);
    lf.lfWeight = if semibold {
        FW_SEMIBOLD.0 as i32
    } else {
        FW_NORMAL.0 as i32
    };
    lf.lfCharSet = DEFAULT_CHARSET;
    lf.lfOutPrecision = OUT_DEFAULT_PRECIS;
    lf.lfClipPrecision = CLIP_DEFAULT_PRECIS;
    lf.lfQuality = CLEARTYPE_QUALITY;
    lf.lfPitchAndFamily = 0;

    let face = util::to_wide(theme::FONT_FAMILY);
    let len = face.len().min(lf.lfFaceName.len() - 1);
    lf.lfFaceName[..len].copy_from_slice(&face[..len]);
    lf.lfFaceName[len] = 0;

    CreateFontIndirectW(&lf)
}

/// 将焦点移至指定 `EDIT` 控件并全选其内容（供调用方在释放窗口可变借用后安全调用）。
pub unsafe fn focus_hwnd_select_all(hwnd: HWND) {
    let _ = SetFocus(hwnd);
    SendMessageW(hwnd, EM_SETSEL, WPARAM(0), LPARAM(-1));
}

unsafe extern "system" fn edit_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut SubclassData;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let prev_proc = (*ptr).prev_proc;
    let control_id = (*ptr).control_id;

    match msg {
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            if ctrl && vk == VK_A.0 {
                SendMessageW(hwnd, EM_SETSEL, WPARAM(0), LPARAM(-1));
                return LRESULT(0);
            }
            if ctrl && vk == VK_F.0 {
                if let Ok(parent) = GetParent(hwnd) {
                    let _ = PostMessageW(parent, WM_APP_INPUT_SHORTCUT_FIND, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            }
            if vk == VK_F5.0 {
                if let Ok(parent) = GetParent(hwnd) {
                    let _ = PostMessageW(parent, WM_APP_INPUT_SHORTCUT_F5, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            }
            if vk == VK_RETURN.0 {
                if let Ok(parent) = GetParent(hwnd) {
                    let _ = PostMessageW(
                        parent,
                        WM_APP_INPUT_ENTER,
                        WPARAM(control_id as usize),
                        LPARAM(0),
                    );
                }
                return LRESULT(0);
            }
            if vk == VK_ESCAPE.0 {
                if let Ok(parent) = GetParent(hwnd) {
                    let _ = PostMessageW(
                        parent,
                        WM_APP_INPUT_ESCAPE,
                        WPARAM(control_id as usize),
                        LPARAM(0),
                    );
                }
                return LRESULT(0);
            }
        }
        // 屏蔽单行 EDIT 按 Ctrl+A / Ctrl+F / Enter / Escape 时的系统提示音
        WM_CHAR => {
            let ch = wparam.0 as u32;
            if matches!(ch, 1 | 6 | 13 | 27) {
                return LRESULT(0);
            }
        }
        WM_NCDESTROY => {
            util::set_window_ptr(hwnd, GWLP_USERDATA, 0);
            util::set_window_ptr(hwnd, GWLP_WNDPROC, prev_proc);
            drop(Box::from_raw(ptr));
        }
        _ => {}
    }

    let prev: WNDPROC = std::mem::transmute(prev_proc);
    CallWindowProcW(prev, hwnd, msg, wparam, lparam)
}
