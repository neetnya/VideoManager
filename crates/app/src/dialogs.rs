//! 深色主题原生 Win32 模态对话框：重命名作品与删除确认。
//!
//! 采用双缓冲 GDI 自绘圆角面板与按钮，重命名输入框复用 `DarkTextInput` 以保留完整
//! 的中文输入法（IME）与快捷键体验。

use std::sync::Once;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateSolidBrush,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetMonitorInfoW, InvalidateRect,
    MonitorFromWindow, RoundRect, SelectObject, SetBkMode, SetTextColor, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, HFONT,
    HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, SetActiveWindow, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, GetWindowRect,
    LoadCursorW, RegisterClassExW, SetCursor, ShowWindow, TranslateMessage, GWLP_USERDATA, HMENU,
    HTCLIENT, IDC_ARROW, IDC_HAND, MSG, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE,
    WM_CTLCOLOREDIT, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_PAINT, WM_SETCURSOR, WNDCLASSEXW, WS_CLIPCHILDREN, WS_POPUP,
};

use crate::hit_test::rect;
use crate::text_input::{self, DarkTextInput, WM_APP_INPUT_ENTER, WM_APP_INPUT_ESCAPE};
use crate::theme;
use crate::util;

const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const DIALOG_CLASS: PCWSTR = w!("VideoManagerModalDialog");
const ID_RENAME_EDIT: u16 = 3001;

static REGISTER_ONCE: Once = Once::new();

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameOutcome {
    Cancel,
    Rename(String),
    Reset,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BtnStyle {
    Secondary,
    Accent,
    Danger,
}

struct DialogButton {
    id: u32,
    label: String,
    bounds: RECT,
    style: BtnStyle,
}

struct DialogState {
    dpi: u32,
    width_px: i32,
    height_px: i32,
    headline: String,
    detail: String,
    warning: String,
    input_frame: Option<RECT>,
    input: Option<DarkTextInput>,
    buttons: Vec<DialogButton>,
    default_btn: u32,
    hover_btn: Option<u32>,
    pressed_btn: Option<u32>,
    tracking_mouse: bool,
    font_title: HFONT,
    font_body: HFONT,
    font_small: HFONT,
    result_btn: Option<u32>,
    result_text: String,
    done: bool,
}

impl Drop for DialogState {
    fn drop(&mut self) {
        unsafe {
            for f in [self.font_title, self.font_body, self.font_small] {
                if !f.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
        }
    }
}

/// 显示作品重命名模态框。
pub unsafe fn show_rename_dialog(
    owner: HWND,
    current_title: &str,
    can_reset: bool,
    dpi: u32,
) -> RenameOutcome {
    let w_dip = 440.0f32;
    let h_dip = 162.0f32;
    let s = |v: f32| util::dip_to_px(v, dpi);
    let w_px = s(w_dip);
    let h_px = s(h_dip);

    let btn_y = s(h_dip - 54.0);
    let btn_b = s(h_dip - 20.0);
    let ok_r = RECT {
        left: s(w_dip - 100.0),
        top: btn_y,
        right: s(w_dip - 24.0),
        bottom: btn_b,
    };
    let cancel_r = RECT {
        left: ok_r.left - s(84.0),
        top: btn_y,
        right: ok_r.left - s(10.0),
        bottom: btn_b,
    };

    let mut buttons = Vec::new();
    if can_reset {
        buttons.push(DialogButton {
            id: 3,
            label: "恢复默认名称".to_string(),
            bounds: RECT {
                left: s(24.0),
                top: btn_y,
                right: s(134.0),
                bottom: btn_b,
            },
            style: BtnStyle::Secondary,
        });
    }
    buttons.push(DialogButton {
        id: 2,
        label: "取消".to_string(),
        bounds: cancel_r,
        style: BtnStyle::Secondary,
    });
    buttons.push(DialogButton {
        id: 1,
        label: "保存".to_string(),
        bounds: ok_r,
        style: BtnStyle::Accent,
    });

    let input_frame = RECT {
        left: s(24.0),
        top: s(56.0),
        right: s(w_dip - 24.0),
        bottom: s(92.0),
    };
    let edit_dip = rect(34.0, 65.0, w_dip - 34.0, 84.0);

    let (btn_id, text) = run_modal(
        owner,
        dpi,
        w_px,
        h_px,
        "重命名",
        "",
        "",
        Some((input_frame, edit_dip, current_title)),
        buttons,
        1,
    );

    match btn_id {
        Some(1) => RenameOutcome::Rename(text),
        Some(3) => RenameOutcome::Reset,
        _ => RenameOutcome::Cancel,
    }
}

/// 显示删除等操作的深色模态确认框。
pub unsafe fn show_confirm_dialog(
    owner: HWND,
    headline: &str,
    detail: &str,
    warning: &str,
    confirm_label: &str,
    danger: bool,
    dpi: u32,
) -> bool {
    let has_warn = !warning.trim().is_empty();
    let w_dip = 420.0f32;
    let h_dip = if has_warn { 178.0f32 } else { 148.0f32 };
    let s = |v: f32| util::dip_to_px(v, dpi);
    let w_px = s(w_dip);
    let h_px = s(h_dip);

    let confirm_w = ((confirm_label.chars().count() as f32) * 14.0 + 30.0).clamp(84.0, 128.0);
    let btn_y = s(h_dip - 54.0);
    let btn_b = s(h_dip - 20.0);
    let ok_r = RECT {
        left: s(w_dip - 24.0 - confirm_w),
        top: btn_y,
        right: s(w_dip - 24.0),
        bottom: btn_b,
    };
    let cancel_r = RECT {
        left: ok_r.left - s(84.0),
        top: btn_y,
        right: ok_r.left - s(10.0),
        bottom: btn_b,
    };

    let buttons = vec![
        DialogButton {
            id: 2,
            label: "取消".to_string(),
            bounds: cancel_r,
            style: BtnStyle::Secondary,
        },
        DialogButton {
            id: 1,
            label: confirm_label.to_string(),
            bounds: ok_r,
            style: if danger {
                BtnStyle::Danger
            } else {
                BtnStyle::Accent
            },
        },
    ];

    let default_btn = if danger { 2 } else { 1 };
    let (btn_id, _) = run_modal(
        owner,
        dpi,
        w_px,
        h_px,
        headline,
        detail,
        warning,
        None,
        buttons,
        default_btn,
    );
    btn_id == Some(1)
}

#[allow(clippy::too_many_arguments)]
unsafe fn run_modal(
    owner: HWND,
    dpi: u32,
    width_px: i32,
    height_px: i32,
    headline: &str,
    detail: &str,
    warning: &str,
    edit_spec: Option<(RECT, D2D_RECT_F, &str)>,
    buttons: Vec<DialogButton>,
    default_btn: u32,
) -> (Option<u32>, String) {
    let Ok(hmodule) = GetModuleHandleW(None) else {
        return (None, String::new());
    };
    let hinstance = HINSTANCE(hmodule.0);

    REGISTER_ONCE.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(dialog_wnd_proc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: DIALOG_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });

    let (x, y) = centered_position(owner, width_px, height_px);
    let Ok(hwnd) = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        DIALOG_CLASS,
        w!(""),
        WINDOW_STYLE(WS_POPUP.0 | WS_CLIPCHILDREN.0),
        x,
        y,
        width_px,
        height_px,
        owner,
        HMENU::default(),
        hinstance,
        None,
    ) else {
        return (None, String::new());
    };

    util::apply_dark_window_attributes(hwnd);

    let (input_frame, input) = match edit_spec {
        Some((frame, dip_r, initial)) => {
            let mut ctrl = DarkTextInput::new(hwnd, ID_RENAME_EDIT, "名称", dpi, 13.5).ok();
            if let Some(ref mut edit) = ctrl {
                edit.set_text(initial);
                edit.set_bounds(Some(dip_r), dpi);
            }
            (Some(frame), ctrl)
        }
        None => (None, None),
    };

    let edit_hwnd = input.as_ref().map(|e| e.hwnd());
    let state = Box::new(DialogState {
        dpi,
        width_px,
        height_px,
        headline: headline.to_string(),
        detail: detail.to_string(),
        warning: warning.to_string(),
        input_frame,
        input,
        buttons,
        default_btn,
        hover_btn: None,
        pressed_btn: None,
        tracking_mouse: false,
        font_title: text_input::create_ui_font(dpi, 16.0, true),
        font_body: text_input::create_ui_font(dpi, 12.5, false),
        font_small: text_input::create_ui_font(dpi, 12.0, false),
        result_btn: None,
        result_text: String::new(),
        done: false,
    });

    // 移交所有权给裸指针，模态循环期间不持有 Box / &mut 引用，避免与 dialog_wnd_proc 重入产生别名 UB
    let state_ptr: *mut DialogState = Box::into_raw(state);
    util::set_window_ptr(hwnd, GWLP_USERDATA, state_ptr as isize);

    let _ = EnableWindow(owner, BOOL::from(false));
    let _ = ShowWindow(hwnd, SW_SHOW);
    if let Some(child_hwnd) = edit_hwnd {
        text_input::focus_hwnd_select_all(child_hwnd);
    } else {
        let _ = SetFocus(hwnd);
    }

    let mut msg = MSG::default();
    while !std::ptr::addr_of!((*state_ptr).done).read() {
        let ret = GetMessageW(&mut msg, HWND::default(), 0, 0).0;
        if ret <= 0 {
            if ret == 0 {
                windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(msg.wParam.0 as i32);
            }
            break;
        }
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    util::set_window_ptr(hwnd, GWLP_USERDATA, 0);
    let _ = EnableWindow(owner, BOOL::from(true));
    let _ = DestroyWindow(hwnd);
    let _ = SetActiveWindow(owner);

    let state = Box::from_raw(state_ptr);
    (state.result_btn, state.result_text.clone())
}

unsafe fn centered_position(owner: HWND, w: i32, h: i32) -> (i32, i32) {
    let mut owner_rc = RECT::default();
    let _ = GetWindowRect(owner, &mut owner_rc);
    let monitor = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let _ = GetMonitorInfoW(monitor, &mut mi);
    let work = mi.rcWork;

    let cx = (owner_rc.left + owner_rc.right) / 2;
    let cy = (owner_rc.top + owner_rc.bottom) / 2;
    let x = (cx - w / 2).clamp(work.left + 12, (work.right - w - 12).max(work.left + 12));
    let y = (cy - h / 2).clamp(work.top + 12, (work.bottom - h - 12).max(work.top + 12));
    (x, y)
}

fn finish_dialog(state: &mut DialogState, btn_id: Option<u32>) {
    if let Some(ref edit) = state.input {
        state.result_text = edit.text();
    }
    state.result_btn = btn_id;
    state.done = true;
}

fn hit_button(state: &DialogState, x: i32, y: i32) -> Option<u32> {
    state.buttons.iter().find_map(|b| {
        if x >= b.bounds.left && x < b.bounds.right && y >= b.bounds.top && y < b.bounds.bottom {
            Some(b.id)
        } else {
            None
        }
    })
}

unsafe extern "system" fn dialog_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut DialogState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_CTLCOLOREDIT => {
            if let Some(ref edit) = state.input {
                if HWND(lparam.0 as *mut core::ffi::c_void) == edit.hwnd() {
                    return edit.handle_ctlcolor(windows::Win32::Graphics::Gdi::HDC(
                        wparam.0 as *mut core::ffi::c_void,
                    ));
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            if !state.tracking_mouse {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
                state.tracking_mouse = true;
            }
            let x = util::loword_i16(lparam.0 as usize);
            let y = util::hiword_i16(lparam.0 as usize);
            let next = hit_button(state, x, y);
            if next != state.hover_btn {
                state.hover_btn = next;
                let _ = InvalidateRect(hwnd, None, BOOL::from(false));
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            state.tracking_mouse = false;
            if state.hover_btn.is_some() {
                state.hover_btn = None;
                let _ = InvalidateRect(hwnd, None, BOOL::from(false));
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 as u16) as u32 == HTCLIENT {
                let cursor_id = if state.hover_btn.is_some() {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                if let Ok(cur) = LoadCursorW(None, cursor_id) {
                    SetCursor(cur);
                }
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let x = util::loword_i16(lparam.0 as usize);
            let y = util::hiword_i16(lparam.0 as usize);
            state.pressed_btn = hit_button(state, x, y);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = util::loword_i16(lparam.0 as usize);
            let y = util::hiword_i16(lparam.0 as usize);
            let target = hit_button(state, x, y);
            if target.is_some() && target == state.pressed_btn {
                finish_dialog(state, target);
            }
            state.pressed_btn = None;
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_RETURN.0 {
                let target = state.default_btn;
                finish_dialog(state, Some(target));
                return LRESULT(0);
            }
            if vk == VK_ESCAPE.0 {
                finish_dialog(state, None);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_APP_INPUT_ENTER => {
            let target = state.default_btn;
            finish_dialog(state, Some(target));
            LRESULT(0)
        }
        WM_APP_INPUT_ESCAPE | WM_CLOSE => {
            finish_dialog(state, None);
            LRESULT(0)
        }
        WM_PAINT => {
            paint_dialog(hwnd, state);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn paint_dialog(hwnd: HWND, state: &DialogState) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let w = state.width_px.max(1);
    let h = state.height_px.max(1);

    let mem_dc = CreateCompatibleDC(hdc);
    let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
    let old_bmp = SelectObject(mem_dc, HGDIOBJ(mem_bmp.0));

    let s = |v: f32| util::dip_to_px(v, state.dpi);

    // 背景与外边框
    let bg_brush = CreateSolidBrush(theme::GDI_DIALOG_BG);
    let border_pen = CreatePen(PS_SOLID, 1, theme::GDI_DIALOG_BORDER);
    let full = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    let _ = FillRect(mem_dc, &full, bg_brush);
    let old_brush = SelectObject(mem_dc, HGDIOBJ(bg_brush.0));
    let old_pen = SelectObject(mem_dc, HGDIOBJ(border_pen.0));
    let _ = RoundRect(mem_dc, 0, 0, w, h, s(12.0), s(12.0));
    SelectObject(mem_dc, old_pen);
    SelectObject(mem_dc, old_brush);
    let _ = DeleteObject(HGDIOBJ(border_pen.0));
    let _ = DeleteObject(HGDIOBJ(bg_brush.0));

    SetBkMode(mem_dc, TRANSPARENT);
    let pad = s(24.0);

    // 标题
    draw_gdi_text(
        mem_dc,
        &state.headline,
        state.font_title,
        theme::GDI_TEXT,
        RECT {
            left: pad,
            top: s(20.0),
            right: w - pad,
            bottom: s(48.0),
        },
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
    );

    if !state.detail.is_empty() {
        let detail_b = if !state.warning.is_empty() {
            s(88.0)
        } else {
            s(92.0)
        };
        draw_gdi_text(
            mem_dc,
            &state.detail,
            state.font_body,
            theme::GDI_TEXT_DIM,
            RECT {
                left: pad,
                top: s(52.0),
                right: w - pad,
                bottom: detail_b,
            },
            DT_LEFT | DT_WORDBREAK | DT_NOPREFIX,
        );
    }

    if !state.warning.is_empty() {
        draw_gdi_text(
            mem_dc,
            &state.warning,
            state.font_small,
            theme::GDI_WARN_TEXT,
            RECT {
                left: pad,
                top: s(90.0),
                right: w - pad,
                bottom: s(118.0),
            },
            DT_LEFT | DT_WORDBREAK | DT_NOPREFIX,
        );
    }

    // 输入框圆角外框
    if let Some(frame) = state.input_frame {
        draw_round_box(mem_dc, frame, s(8.0), theme::GDI_INPUT_BG, theme::GDI_ACCENT);
    }

    // 按钮
    for btn in &state.buttons {
        let hovered = state.hover_btn == Some(btn.id);
        let is_default = state.default_btn == btn.id;
        let (fill, border, fg) = match btn.style {
            BtnStyle::Secondary => (
                if hovered { theme::GDI_BTN_HOVER } else { theme::GDI_BTN_BG },
                if is_default { theme::GDI_ACCENT } else { theme::GDI_DIALOG_BORDER },
                theme::GDI_TEXT,
            ),
            BtnStyle::Accent => {
                let c = if hovered { theme::GDI_ACCENT_HOVER } else { theme::GDI_ACCENT };
                (c, c, theme::GDI_ACCENT_TEXT)
            }
            BtnStyle::Danger => {
                let c = if hovered { theme::GDI_DANGER_HOVER } else { theme::GDI_DANGER };
                (c, c, theme::GDI_TEXT)
            }
        };
        draw_round_box(mem_dc, btn.bounds, s(8.0), fill, border);
        draw_gdi_text(
            mem_dc,
            &btn.label,
            state.font_small,
            fg,
            btn.bounds,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
    }

    let _ = BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
    SelectObject(mem_dc, old_bmp);
    let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
    let _ = DeleteDC(mem_dc);
    let _ = EndPaint(hwnd, &ps);
}

unsafe fn draw_round_box(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    rc: RECT,
    radius: i32,
    fill: COLORREF,
    border: COLORREF,
) {
    let brush = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, 1, border);
    let old_b = SelectObject(hdc, HGDIOBJ(brush.0));
    let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
    SelectObject(hdc, old_p);
    SelectObject(hdc, old_b);
    let _ = DeleteObject(HGDIOBJ(pen.0));
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

unsafe fn draw_gdi_text(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    text: &str,
    font: HFONT,
    color: COLORREF,
    mut rc: RECT,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let mut wide = util::to_wide_no_nul(text);
    if wide.is_empty() {
        return;
    }
    let old_font = SelectObject(hdc, HGDIOBJ(font.0));
    SetTextColor(hdc, color);
    let _ = DrawTextW(hdc, &mut wide, &mut rc, flags);
    SelectObject(hdc, old_font);
}
