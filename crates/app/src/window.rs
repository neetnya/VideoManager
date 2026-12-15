//! 无边框深色主窗口、Win32 消息循环、输入/拖拽/右键菜单分发与后台事件协同。

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use videomanager_core::models::{clean_absolute_path, now_unix_secs, path_map_key, AppConfig};
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{BOOL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmExtendFrameIntoClientArea, DwmFlush};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromRect,
    MonitorFromWindow, ScreenToClient, ValidateRect, HDC, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForSystem, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_CONTROL, VK_ESCAPE, VK_F, VK_F5,
};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, GetWindowPlacement, GetWindowRect,
    IsIconic, IsZoomed, KillTimer, LoadCursorW, LoadIconW, LoadImageW, PeekMessageW, PostMessageW,
    PostQuitMessage, RegisterClassExW, SetCursor, SetTimer, SetWindowPos, ShowWindow,
    TrackPopupMenuEx,
    TranslateMessage, CS_DBLCLKS, EN_CHANGE, EN_KILLFOCUS, EN_SETFOCUS, GWLP_USERDATA, HICON,
    HMENU, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP,
    HTTOPLEFT, HTTOPRIGHT, IDC_ARROW, IDC_HAND, IDC_IBEAM, IDI_APPLICATION, IMAGE_ICON,
    LR_DEFAULTCOLOR, MF_SEPARATOR, MF_STRING, MINMAXINFO, MSG, NCCALCSIZE_PARAMS, PM_REMOVE,
    SIZE_MINIMIZED, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOZORDER, SW_MAXIMIZE, SW_MINIMIZE,
    SW_RESTORE,
    SW_SHOWMAXIMIZED, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, WHEEL_DELTA, WINDOWPLACEMENT,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CAPTURECHANGED, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLOREDIT,
    WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCALCSIZE, WM_NCDESTROY,
    WM_NCHITTEST, WM_PAINT, WM_QUIT, WM_RBUTTONUP, WM_SETCURSOR, WM_SIZE, WM_TIMER, WNDCLASSEXW,
    WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
};

use crate::dialogs::{self, RenameOutcome};
use crate::hit_test::{contains, HitTarget, Layout};
use crate::renderer::Renderer;
use crate::state::{AppState, BusyState, NavSection, ScrollbarDrag};
use crate::text_input::{
    self, DarkTextInput, WM_APP_INPUT_ENTER, WM_APP_INPUT_ESCAPE, WM_APP_INPUT_SHORTCUT_F5,
    WM_APP_INPUT_SHORTCUT_FIND,
};
use crate::theme;
use crate::util;
use crate::worker::{CoverJob, DeleteTarget, WorkerEvent, WorkerHub, WM_APP_EVENT};

const WINDOW_CLASS: PCWSTR = w!("VideoManagerMainWindow");
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const WM_APP_DEFERRED: u32 = WM_APP + 2;

const ID_SEARCH_EDIT: u16 = 1001;
const ID_FFMPEG_EDIT: u16 = 1002;

const TIMER_SEARCH: usize = 2;

const CMD_CARD_OPEN: usize = 2001;
const CMD_CARD_RENAME: usize = 2002;
const CMD_CARD_RESET_TITLE: usize = 2003;
const CMD_CARD_RECAPTURE: usize = 2004;
const CMD_CARD_REVEAL: usize = 2005;
const CMD_CARD_DELETE: usize = 2006;

const CMD_EP_PLAY: usize = 2101;
const CMD_EP_TOGGLE_WATCH: usize = 2102;
const CMD_EP_REVEAL: usize = 2103;
const CMD_EP_DELETE: usize = 2104;

const MAX_PENDING_UPLOADS: usize = 160;

struct PendingUpload {
    path: String,
    revision: u32,
    bytes: Option<Vec<u8>>,
}

/// 推迟到主消息循环顶层执行的动作，避免在 `main_wnd_proc` 持有 `&mut AppWindow`
/// 时触发嵌套消息循环或同步重入回调。
enum DeferredAction {
    AddRoot,
    BrowseFfmpeg,
    RenameCard(String),
    DeleteCard(String),
    DeleteEpisode {
        series_key: String,
        full_path: String,
    },
    ContextMenu {
        x_px: i32,
        y_px: i32,
    },
    Minimize,
    ToggleMaximize,
    CloseWindow,
    FocusMain,
    FocusSearch,
    FocusSearchSelectAll,
    FocusFfmpegSelectAll,
}

enum MenuSnapshot {
    Card {
        series_key: String,
        can_reset: bool,
        paths: Vec<String>,
        screen_pt: POINT,
    },
    Episode {
        series_key: String,
        full_path: String,
        watched: bool,
        screen_pt: POINT,
    },
}

struct AppWindow {
    hwnd: HWND,
    dpi: u32,
    width_dip: f32,
    height_dip: f32,
    state: AppState,
    renderer: Renderer,
    workers: WorkerHub,
    search_input: DarkTextInput,
    ffmpeg_input: DarkTextInput,
    tracking_mouse: bool,
    dirty: bool,
    closing: bool,
    last_frame: Option<Instant>,
    pending_uploads: VecDeque<PendingUpload>,
    pending_actions: VecDeque<DeferredAction>,
}

/// 创建主窗口并进入 Win32 消息循环。
pub unsafe fn run() -> Result<()> {
    let hmodule = GetModuleHandleW(None)?;
    let hinstance = HINSTANCE(hmodule.0);

    let icon_lg = load_app_icon(hinstance, 32);
    let icon_sm = load_app_icon(hinstance, 16);

    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(main_wnd_proc),
        hInstance: hinstance,
        hIcon: icon_lg,
        hIconSm: icon_sm,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        lpszClassName: WINDOW_CLASS,
        ..Default::default()
    };
    let atom = RegisterClassExW(&wc);
    if atom == 0 {
        return Err(windows::core::Error::from_win32());
    }

    let state = AppState::new();
    let start_maximized = state.config.window_maximized;
    let init_dpi = GetDpiForSystem().max(96);
    let (x, y, w, h) = compute_initial_rect(&state.config, init_dpi);

    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        WINDOW_CLASS,
        w!("VideoManager"),
        WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 | WS_CLIPCHILDREN.0),
        x,
        y,
        w,
        h,
        HWND::default(),
        HMENU::default(),
        hinstance,
        None,
    )?;

    util::apply_dark_window_attributes(hwnd);
    let margins = MARGINS {
        cxLeftWidth: 0,
        cxRightWidth: 0,
        cyTopHeight: 1,
        cyBottomHeight: 0,
    };
    let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
    DragAcceptFiles(hwnd, BOOL::from(true));

    let dpi = GetDpiForWindow(hwnd).max(96);
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    let cw = (client.right - client.left).max(1) as u32;
    let ch = (client.bottom - client.top).max(1) as u32;

    let renderer = Renderer::new(hwnd, cw, ch, dpi)?;
    let workers = WorkerHub::new(hwnd);
    let search_input = DarkTextInput::new(hwnd, ID_SEARCH_EDIT, "搜索", dpi, 12.5)?;
    let mut ffmpeg_input =
        DarkTextInput::new(hwnd, ID_FFMPEG_EDIT, "留空自动检测", dpi, 12.5)?;
    ffmpeg_input.set_text(state.configured_ffmpeg_display());

    let app = Box::new(AppWindow {
        hwnd,
        dpi,
        width_dip: util::px_to_dip(cw as i32, dpi),
        height_dip: util::px_to_dip(ch as i32, dpi),
        state,
        renderer,
        workers,
        search_input,
        ffmpeg_input,
        tracking_mouse: false,
        dirty: true,
        closing: false,
        last_frame: None,
        pending_uploads: VecDeque::new(),
        pending_actions: VecDeque::new(),
    });
    let app_ptr = Box::into_raw(app);
    util::set_window_ptr(hwnd, GWLP_USERDATA, app_ptr as isize);

    // 触发一次 WM_NCCALCSIZE 以启用无边框客户区与窗口阴影
    let _ = SetWindowPos(
        hwnd,
        HWND::default(),
        0,
        0,
        0,
        0,
        SWP_FRAMECHANGED
            | SWP_NOACTIVATE
            | SWP_NOZORDER
            | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
            | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
    );

    let show_cmd = if start_maximized {
        SW_SHOWMAXIMIZED
    } else {
        SW_SHOWNORMAL
    };
    let _ = ShowWindow(hwnd, show_cmd);
    (*app_ptr).on_started();

    // 空闲时阻塞于 GetMessageW 保持零占用；动画或纹理上传期间通过 DwmFlush 对齐显示器刷新率
    let mut msg = MSG::default();
    'msg_loop: loop {
        while let Some(action) = take_pending_action(hwnd) {
            run_deferred_action(hwnd, action);
        }

        let animating = {
            let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
            if ptr.is_null() {
                break 'msg_loop;
            }
            (*ptr).should_animate()
        };

        if animating {
            while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'msg_loop;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            while let Some(action) = take_pending_action(hwnd) {
                run_deferred_action(hwnd, action);
            }
            let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
            if ptr.is_null() {
                break 'msg_loop;
            }
            if (*ptr).should_animate() {
                let frame_start = Instant::now();
                (*ptr).tick_and_present();
                let dwm_ok = DwmFlush().is_ok();
                if !dwm_ok || frame_start.elapsed() < Duration::from_micros(1500) {
                    std::thread::sleep(Duration::from_millis(8));
                }
            } else {
                let app = &mut *ptr;
                if app.dirty && !IsIconic(hwnd).as_bool() {
                    app.render_now();
                }
                app.last_frame = None;
            }
        } else {
            let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
            if ptr.is_null() {
                break 'msg_loop;
            }
            {
                let app = &mut *ptr;
                if app.dirty && !IsIconic(hwnd).as_bool() {
                    app.render_now();
                }
                app.last_frame = None;
            }
            let ret = GetMessageW(&mut msg, HWND::default(), 0, 0).0;
            if ret <= 0 {
                break 'msg_loop;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

unsafe fn load_app_icon(hinstance: HINSTANCE, size: i32) -> HICON {
    if let Ok(handle) = LoadImageW(
        hinstance,
        PCWSTR(1usize as *const u16),
        IMAGE_ICON,
        size,
        size,
        LR_DEFAULTCOLOR,
    ) {
        if !handle.is_invalid() {
            return HICON(handle.0);
        }
    }
    LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
}

unsafe fn monitor_dpi(monitor: HMONITOR, fallback: u32) -> u32 {
    let mut dx = 0u32;
    let mut dy = 0u32;
    if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx >= 96 {
        dx
    } else {
        fallback.max(96)
    }
}

unsafe fn compute_initial_rect(cfg: &AppConfig, dpi: u32) -> (i32, i32, i32, i32) {
    if let Some([left, top, right, bottom]) = cfg.window_rect_px {
        let desired = RECT {
            left,
            top,
            right: right.max(left + 1),
            bottom: bottom.max(top + 1),
        };
        let monitor = MonitorFromRect(&desired, MONITOR_DEFAULTTONEAREST);
        let mon_dpi = monitor_dpi(monitor, dpi);
        let min_w = util::dip_to_px(theme::MIN_WINDOW_WIDTH as f32, mon_dpi);
        let min_h = util::dip_to_px(theme::MIN_WINDOW_HEIGHT as f32, mon_dpi);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(monitor, &mut mi);
        let work = mi.rcWork;
        let work_w = (work.right - work.left).max(320);
        let work_h = (work.bottom - work.top).max(240);
        let clamped_w = (right - left).max(min_w).min(work_w);
        let clamped_h = (bottom - top).max(min_h).min(work_h);
        let x = left.clamp(work.left, (work.right - clamped_w).max(work.left));
        let y = top.clamp(work.top, (work.bottom - clamped_h).max(work.top));
        return (x, y, clamped_w, clamped_h);
    }

    let w = util::dip_to_px(cfg.window_width.max(theme::MIN_WINDOW_WIDTH) as f32, dpi);
    let h = util::dip_to_px(cfg.window_height.max(theme::MIN_WINDOW_HEIGHT) as f32, dpi);

    let desired = match (cfg.window_x, cfg.window_y) {
        (Some(dx), Some(dy)) => {
            let x = util::dip_to_px(dx as f32, dpi);
            let y = util::dip_to_px(dy as f32, dpi);
            RECT {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            }
        }
        _ => RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        },
    };

    let monitor = MonitorFromRect(&desired, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let _ = GetMonitorInfoW(monitor, &mut mi);
    let work = mi.rcWork;
    let work_w = (work.right - work.left).max(320);
    let work_h = (work.bottom - work.top).max(240);
    let clamped_w = w.min(work_w);
    let clamped_h = h.min(work_h);

    let (x, y) = match (cfg.window_x, cfg.window_y) {
        (Some(_), Some(_)) => (
            desired.left.clamp(work.left, (work.right - clamped_w).max(work.left)),
            desired.top.clamp(work.top, (work.bottom - clamped_h).max(work.top)),
        ),
        _ => (
            work.left + (work_w - clamped_w) / 2,
            work.top + (work_h - clamped_h) / 2,
        ),
    };
    (x, y, clamped_w, clamped_h)
}

impl AppWindow {
    unsafe fn queue_action(&mut self, action: DeferredAction) {
        self.pending_actions.push_back(action);
        let _ = PostMessageW(self.hwnd, WM_APP_DEFERRED, WPARAM(0), LPARAM(0));
    }

    fn layout(&self) -> Layout {
        Layout::compute(self.width_dip, self.height_dip, &self.state)
    }

    unsafe fn should_animate(&self) -> bool {
        !IsIconic(self.hwnd).as_bool()
            && (self.state.needs_animation() || !self.pending_uploads.is_empty())
    }

    unsafe fn invalidate(&mut self) {
        self.dirty = true;
        if !self.should_animate() {
            let _ = InvalidateRect(self.hwnd, None, BOOL::from(false));
        }
    }

    unsafe fn force_invalidate(&mut self) {
        self.dirty = true;
        let _ = InvalidateRect(self.hwnd, None, BOOL::from(false));
    }

    unsafe fn render_now(&mut self) {
        let layout = self.layout();
        self.state.main_scroll.clamp(layout.main_max_scroll);
        self.state.drawer_scroll.clamp(layout.drawer_max_scroll());
        self.dirty = false;
        self.renderer.render(&self.state, &layout, &self.workers);
        let _ = ValidateRect(self.hwnd, None);
    }

    unsafe fn tick_and_present(&mut self) {
        let now = Instant::now();
        let dt = match self.last_frame {
            Some(prev) => now.saturating_duration_since(prev).as_secs_f32().clamp(0.001, 0.05),
            None => 1.0 / 120.0,
        };
        self.last_frame = Some(now);

        let was_drawer_visible = self.state.drawer_progress > 0.001;
        let moved = self.state.step_animations(dt);
        let scrolling_fast = (self.state.main_scroll.target - self.state.main_scroll.offset).abs() > 8.0;
        let upload_budget = if scrolling_fast { 2 } else { 8 };
        let uploaded = self.flush_pending_uploads(upload_budget);
        let is_drawer_visible = self.state.drawer_progress > 0.001;

        if moved && (self.state.section == NavSection::Settings || was_drawer_visible != is_drawer_visible) {
            self.sync_layout_and_inputs();
        }
        if moved && self.tracking_mouse && self.state.scrollbar_drag.is_none() {
            self.refresh_hover_from_cursor();
        }
        if moved || uploaded || self.dirty {
            self.render_now();
        }
    }

    unsafe fn apply_hover_cursor(&self) {
        let cursor_id = if self.state.hover.uses_hand_cursor() {
            IDC_HAND
        } else if matches!(self.state.hover, HitTarget::SearchBox | HitTarget::SettingsFfmpegBox) {
            IDC_IBEAM
        } else {
            IDC_ARROW
        };
        if let Ok(cur) = LoadCursorW(None, cursor_id) {
            SetCursor(cur);
        }
    }

    unsafe fn refresh_hover_from_cursor(&mut self) {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return;
        }
        let _ = ScreenToClient(self.hwnd, &mut pt);
        let x = util::px_to_dip(pt.x, self.dpi);
        let y = util::px_to_dip(pt.y, self.dpi);
        let next = if x >= 0.0 && y >= 0.0 && x < self.width_dip && y < self.height_dip {
            self.layout().hit_test(x, y, &self.state)
        } else {
            HitTarget::None
        };
        if next != self.state.hover {
            self.state.hover = next;
            self.dirty = true;
            if self.tracking_mouse {
                self.apply_hover_cursor();
            }
        }
    }

    unsafe fn sync_layout_and_inputs(&mut self) {
        let layout = self.layout();
        self.state.main_scroll.clamp(layout.main_max_scroll);
        self.state.drawer_scroll.clamp(layout.drawer_max_scroll());
        self.search_input.set_bounds(Some(layout.search_edit), self.dpi);
        let ff_rect = layout.visible_ffmpeg_edit_rect(&self.state);
        self.ffmpeg_input.set_bounds(ff_rect, self.dpi);
    }

    unsafe fn on_started(&mut self) {
        self.state.maximized = IsZoomed(self.hwnd).as_bool();
        self.sync_layout_and_inputs();
        self.workers
            .refresh_cover_cache_stats(Arc::clone(&self.state.storage));
        if !self.state.config.roots.is_empty() {
            self.trigger_scan(true);
        } else if !self.state.cards.is_empty() && self.state.config.auto_cover {
            self.queue_missing_covers();
        }
        self.force_invalidate();
    }

    unsafe fn trigger_scan(&mut self, prune_after: bool) {
        if self.state.config.roots.is_empty() {
            self.state.status_text = "暂无媒体目录".to_string();
            self.invalidate();
            return;
        }
        self.workers.cancel_covers();
        self.state.batch_pending_keys.clear();
        self.state.sync_cover_pending();
        self.state.scanning = true;
        self.state.busy = BusyState::Indeterminate;
        self.state.status_text = "正在扫描媒体目录…".to_string();
        self.workers
            .start_scan(self.state.config.roots.clone(), prune_after);
        self.invalidate();
    }

    unsafe fn queue_missing_covers(&mut self) {
        self.state.batch_pending_keys.clear();
        self.state.sync_cover_pending();
        if !self.state.covers.is_available() {
            if !self.state.scanning {
                self.state.busy = BusyState::Idle;
            }
            self.workers
                .refresh_cover_cache_stats(Arc::clone(&self.state.storage));
            return;
        }
        let visible_set: HashSet<usize> = self.state.visible_indices.iter().copied().collect();
        let order: Vec<usize> = self
            .state
            .visible_indices
            .iter()
            .copied()
            .chain((0..self.state.cards.len()).filter(|i| !visible_set.contains(i)))
            .collect();

        let mut jobs = Vec::new();
        let mut new_batch_keys = HashSet::new();
        for idx in order {
            if self.state.is_cover_marked_failed(&self.state.cards[idx].series) {
                continue;
            }
            let norm = path_map_key(&self.state.cards[idx].series.key);
            if self.state.single_pending_keys.contains_key(&norm) {
                continue;
            }
            if let Some(job) =
                build_cover_job_if_missing(&mut self.state.cards[idx], &self.state.storage)
            {
                new_batch_keys.insert(norm);
                jobs.push(job);
            }
        }

        self.state.batch_pending_keys = new_batch_keys;
        self.state.sync_cover_pending();
        self.state.failed_covers_dirty = false;

        if jobs.is_empty() {
            if !self.state.scanning {
                self.state.busy = BusyState::Idle;
            }
            self.workers
                .refresh_cover_cache_stats(Arc::clone(&self.state.storage));
            return;
        }

        let total = jobs.len();
        self.state.busy = BusyState::Determinate(0.0);
        self.state.status_text = format!("正在提取封面 0 / {total}…");
        self.workers.start_cover_batch(
            Arc::clone(&self.state.covers),
            jobs,
            self.state.config.cover_width,
            self.state.config.cover_frame_ratio,
        );
        self.invalidate();
    }

    unsafe fn recapture_card_cover(&mut self, card_idx: usize) {
        if !self.state.covers.is_available() {
            self.state.status_text = "未检测到 ffmpeg".to_string();
            self.invalidate();
            return;
        }
        let Some(card) = self.state.cards.get(card_idx) else {
            return;
        };
        let Some(first) = card.series.first_file() else {
            return;
        };
        let series_key = card.series.key.clone();
        let video_path = PathBuf::from(&first.full_path);
        let output_path = self.state.storage.cover_path_for(&series_key);
        let title = card.series.title.clone();
        let variant = self.state.next_cover_variant();
        self.state
            .single_pending_keys
            .insert(path_map_key(&series_key), variant);
        self.state.sync_cover_pending();
        self.state.status_text = format!("正在重新抓取「{title}」的封面…");

        self.workers.recapture_single_cover(
            Arc::clone(&self.state.covers),
            series_key,
            video_path,
            output_path,
            self.state.config.cover_width,
            self.state.config.cover_frame_ratio,
            variant,
        );
        self.invalidate();
    }

    unsafe fn play_episode(&mut self, ep_idx: usize) {
        let Some(card) = self.state.selected_card() else {
            return;
        };
        let Some(file) = card.series.files.get(ep_idx) else {
            return;
        };
        let full_path = file.full_path.clone();
        let display_name = card
            .cached_display_names
            .get(ep_idx)
            .cloned()
            .unwrap_or_else(|| file.file_name.clone());
        self.play_episode_file(full_path, display_name);
    }

    unsafe fn play_episode_by_path(&mut self, series_key: &str, full_path: &str) {
        let Some(card_idx) = self.state.find_card_index(series_key) else {
            return;
        };
        let card = &self.state.cards[card_idx];
        let target = path_map_key(full_path);
        let Some(ep_idx) = card
            .series
            .files
            .iter()
            .position(|f| path_map_key(&f.full_path) == target)
        else {
            return;
        };
        let file = &card.series.files[ep_idx];
        let path = file.full_path.clone();
        let display_name = card
            .cached_display_names
            .get(ep_idx)
            .cloned()
            .unwrap_or_else(|| file.file_name.clone());
        self.play_episode_file(path, display_name);
    }

    unsafe fn play_episode_file(&mut self, full_path: String, display_name: String) {
        if !Path::new(&full_path).is_file() {
            self.state.status_text = format!("文件不存在：{full_path}");
            self.invalidate();
            return;
        }
        // 播放仅写入最近记录，不自动标记已看
        self.state.record_recent_play(&full_path);
        self.state.status_text = format!("正在打开「{display_name}」…");
        self.workers.launch_player(full_path, display_name);
        self.invalidate();
    }

    unsafe fn snapshot_context_menu(&self, x_px: i32, y_px: i32) -> Option<MenuSnapshot> {
        let x = util::px_to_dip(x_px, self.dpi);
        let y = util::px_to_dip(y_px, self.dpi);
        let target = self.layout().hit_test(x, y, &self.state);
        let mut screen_pt = POINT { x: x_px, y: y_px };
        let _ = ClientToScreen(self.hwnd, &mut screen_pt);

        match target {
            HitTarget::Card(card_idx) => {
                let card = self.state.cards.get(card_idx)?;
                Some(MenuSnapshot::Card {
                    series_key: card.series.key.clone(),
                    can_reset: card.series.title != card.series.original_title,
                    paths: card.series.files.iter().map(|f| f.full_path.clone()).collect(),
                    screen_pt,
                })
            }
            HitTarget::EpisodeRow(ep_idx) | HitTarget::EpisodeWatch(ep_idx) => {
                let card = self.state.selected_card()?;
                let file = card.series.files.get(ep_idx)?;
                Some(MenuSnapshot::Episode {
                    series_key: card.series.key.clone(),
                    full_path: file.full_path.clone(),
                    watched: self.state.is_watched(&file.full_path),
                    screen_pt,
                })
            }
            _ => None,
        }
    }

    unsafe fn commit_ffmpeg_input(&mut self) {
        let raw = self.ffmpeg_input.text();
        let was_available = self.state.covers.is_available();
        self.state.set_ffmpeg_path(&raw);
        if !was_available && self.state.covers.is_available() && self.state.config.auto_cover {
            self.queue_missing_covers();
        }
        self.invalidate();
    }

    unsafe fn apply_search_now(&mut self) {
        let _ = KillTimer(self.hwnd, TIMER_SEARCH);
        let text = self.search_input.text();
        self.state.set_search_text(text);
        self.sync_layout_and_inputs();
        self.invalidate();
    }

    unsafe fn handle_click(&mut self, target: HitTarget) {
        match target {
            HitTarget::WinMinimize => {
                self.queue_action(DeferredAction::Minimize);
            }
            HitTarget::WinMaximize => {
                self.queue_action(DeferredAction::ToggleMaximize);
            }
            HitTarget::WinClose => {
                self.queue_action(DeferredAction::CloseWindow);
            }
            HitTarget::SearchBox => {
                self.queue_action(DeferredAction::FocusSearchSelectAll);
            }
            HitTarget::SearchClear => {
                self.search_input.set_text("");
                self.apply_search_now();
                self.queue_action(DeferredAction::FocusSearch);
            }
            HitTarget::AddRoot => {
                self.queue_action(DeferredAction::AddRoot);
            }
            HitTarget::Nav(sec) => {
                if self.state.section == NavSection::Settings && sec != NavSection::Settings {
                    self.commit_ffmpeg_input();
                }
                self.state.set_section(sec);
                if sec == NavSection::Roots {
                    self.state.sync_roots_view();
                } else if sec == NavSection::Settings {
                    self.ffmpeg_input
                        .set_text(self.state.configured_ffmpeg_display());
                    self.workers
                        .refresh_cover_cache_stats(Arc::clone(&self.state.storage));
                }
                self.sync_layout_and_inputs();
                self.refresh_hover_from_cursor();
                self.invalidate();
            }
            HitTarget::Rescan => {
                self.trigger_scan(true);
            }
            HitTarget::Sort(field) => {
                self.state.set_sort(field);
                self.invalidate();
            }
            HitTarget::SortDirToggle => {
                self.state.toggle_sort_dir();
                self.invalidate();
            }
            HitTarget::CardSize(sz) => {
                self.state.set_card_size(sz);
                self.sync_layout_and_inputs();
                self.invalidate();
            }
            HitTarget::Card(card_idx) => {
                self.state.open_drawer_for(card_idx);
                self.sync_layout_and_inputs();
                self.refresh_hover_from_cursor();
                self.invalidate();
            }
            HitTarget::RootToggle(idx) => {
                self.state.toggle_root(idx);
                self.trigger_scan(false);
            }
            HitTarget::RootReveal(idx) => {
                if let Some(root) = self.state.roots_view.get(idx) {
                    util::reveal_in_explorer(&root.path);
                }
            }
            HitTarget::RootRemove(idx) => {
                self.state.remove_root(idx);
                self.sync_layout_and_inputs();
                self.invalidate();
            }
            HitTarget::SettingsFfmpegBox => {
                self.queue_action(DeferredAction::FocusFfmpegSelectAll);
            }
            HitTarget::SettingsBrowseFfmpeg => {
                self.queue_action(DeferredAction::BrowseFfmpeg);
            }
            HitTarget::SettingsClearCovers => {
                self.renderer.clear_covers();
                self.pending_uploads.clear();
                self.state.batch_pending_keys.clear();
                self.state.single_pending_keys.clear();
                self.state.failed_covers_dirty = false;
                if !self.state.config.failed_covers.is_empty() {
                    self.state.config.failed_covers.clear();
                    self.state.save_config();
                }
                for card in &mut self.state.cards {
                    card.has_cover = false;
                    card.cover_pending = false;
                    card.cover_revision = card.cover_revision.wrapping_add(1).max(1);
                }
                self.state.pending_cover_count = 0;
                if !self.state.scanning {
                    self.state.busy = BusyState::Idle;
                }
                self.state.status_text = "正在清空封面缓存…".to_string();
                self.workers.clear_covers(Arc::clone(&self.state.storage));
                self.invalidate();
            }
            HitTarget::SettingsOpenDataDir => {
                let dir = self.state.storage.data_dir().to_string_lossy().into_owned();
                util::reveal_in_explorer(&dir);
            }
            HitTarget::DrawerBackdrop | HitTarget::DrawerClose => {
                self.state.close_drawer();
                self.sync_layout_and_inputs();
                self.refresh_hover_from_cursor();
                self.invalidate();
            }
            HitTarget::DrawerPlay => {
                self.play_episode(0);
            }
            HitTarget::DrawerRecapture => {
                if let Some(idx) = self.state.selected_card_index() {
                    self.recapture_card_cover(idx);
                }
            }
            HitTarget::DrawerRename => {
                if let Some(key) = self.state.selected_key.clone() {
                    self.queue_action(DeferredAction::RenameCard(key));
                }
            }
            HitTarget::DrawerReveal => {
                if let Some(card) = self.state.selected_card() {
                    let target = card
                        .series
                        .first_file()
                        .map(|f| f.full_path.as_str())
                        .unwrap_or(&card.series.folder_path);
                    util::reveal_in_explorer(target);
                }
            }
            HitTarget::DrawerDelete => {
                if let Some(key) = self.state.selected_key.clone() {
                    self.queue_action(DeferredAction::DeleteCard(key));
                }
            }
            HitTarget::EpisodeRow(ep_idx) => {
                self.play_episode(ep_idx);
            }
            HitTarget::EpisodeWatch(ep_idx) => {
                if let Some(card) = self.state.selected_card() {
                    if let Some(file) = card.series.files.get(ep_idx) {
                        let path = file.full_path.clone();
                        self.state.toggle_watched(&path);
                        self.invalidate();
                    }
                }
            }
            _ => {}
        }
    }

    unsafe fn handle_drop_files(&mut self, hdrop: HDROP) {
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        let mut dirs = Vec::new();
        let mut seen = HashSet::new();

        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None);
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let read = DragQueryFileW(hdrop, i, Some(&mut buf));
            if read == 0 {
                continue;
            }
            let raw = util::from_wide_slice(&buf[..read as usize]);
            let p = Path::new(&raw);
            let dir = if p.is_dir() {
                p.to_path_buf()
            } else if p.is_file() {
                match p.parent() {
                    Some(parent) if parent.is_dir() => parent.to_path_buf(),
                    _ => continue,
                }
            } else {
                continue;
            };
            let clean = clean_absolute_path(&dir);
            if seen.insert(path_map_key(&clean)) {
                dirs.push(clean);
            }
        }
        DragFinish(hdrop);

        if dirs.is_empty() {
            return;
        }
        let added = self.state.add_root_paths(&dirs);
        if added > 0 {
            self.sync_layout_and_inputs();
            self.trigger_scan(false);
        } else {
            self.invalidate();
        }
    }

    unsafe fn handle_worker_events(&mut self) {
        let events = self.workers.drain_events();
        if events.is_empty() {
            return;
        }
        let mut dirty = false;
        let mut layout_changed = false;

        for ev in events {
            match ev {
                WorkerEvent::ScanProgress {
                    gen,
                    message,
                    done,
                    total,
                } => {
                    if gen != self.workers.current_scan_gen() {
                        continue;
                    }
                    self.state.status_text = message;
                    self.state.busy = if total > 0 {
                        BusyState::Determinate((done as f32) / (total as f32))
                    } else {
                        BusyState::Indeterminate
                    };
                    dirty = true;
                }
                WorkerEvent::ScanFinished {
                    gen,
                    result,
                    prune_after,
                    panicked,
                } => {
                    if gen != self.workers.current_scan_gen() || result.cancelled {
                        continue;
                    }
                    self.state.scanning = false;
                    self.state.busy = BusyState::Idle;
                    if panicked {
                        self.state.status_text = "扫描异常中断".to_string();
                        dirty = true;
                        continue;
                    }
                    let skipped = result.skipped;
                    let skipped_links = result.skipped_links;
                    let offline_count = result.offline_roots.len();
                    let secs = result.elapsed.as_secs_f32();
                    self.state
                        .apply_series_list(result.series, &result.offline_roots);
                    self.state.config.last_scan_unix = Some(now_unix_secs());
                    self.state.save_cache_and_config();

                    let series_count = self.state.cards.len();
                    let file_count = self.state.total_video_count;
                    let mut notes = Vec::new();
                    if offline_count > 0 {
                        notes.push(format!("{offline_count} 个目录离线已保留缓存"));
                    }
                    if skipped_links > 0 {
                        notes.push(format!("忽略 {skipped_links} 个符号链接"));
                    }
                    if skipped > 0 {
                        notes.push(format!("跳过 {skipped} 项"));
                    }
                    self.state.status_text = if notes.is_empty() {
                        format!("{series_count} 部作品 · {file_count} 个视频（{secs:.1}s）")
                    } else {
                        format!(
                            "{series_count} 部作品 · {file_count} 个视频（{secs:.1}s，{}）",
                            notes.join("，")
                        )
                    };

                    // 仅当全部已配置根目录均启用且在线时才清理孤儿封面，避免停用或断开外接盘后误删缓存
                    if prune_after && !self.state.cards.is_empty() && offline_count == 0 {
                        let all_enabled_and_online = self
                            .state
                            .config
                            .roots
                            .iter()
                            .all(|r| r.enabled && Path::new(&r.path).is_dir());
                        if all_enabled_and_online {
                            let keep: Vec<PathBuf> = self
                                .state
                                .cards
                                .iter()
                                .filter_map(|c| c.series.cover_path.as_ref().map(PathBuf::from))
                                .collect();
                            self.workers
                                .prune_unused_covers(Arc::clone(&self.state.storage), keep);
                        }
                    }

                    if self.state.config.auto_cover {
                        self.queue_missing_covers();
                    } else {
                        self.workers
                            .refresh_cover_cache_stats(Arc::clone(&self.state.storage));
                    }
                    layout_changed = true;
                    dirty = true;
                }
                WorkerEvent::CoverExtracted {
                    gen,
                    series_key,
                    output_path,
                    ok,
                    done,
                    total,
                } => {
                    if gen != self.workers.current_cover_gen() {
                        continue;
                    }
                    self.state
                        .batch_pending_keys
                        .remove(&path_map_key(&series_key));
                    if self.state.record_cover_outcome(&series_key, ok) {
                        self.state.failed_covers_dirty = true;
                    }
                    if let Some(idx) = self.state.find_card_index(&series_key) {
                        let card = &mut self.state.cards[idx];
                        if ok {
                            card.has_cover = true;
                            card.series.cover_path = Some(output_path.clone());
                            card.cover_revision = card.cover_revision.wrapping_add(1).max(1);
                            self.renderer.invalidate_cover(&output_path);
                        }
                    }
                    self.state.sync_cover_pending();
                    if total > 0 {
                        self.state.busy = BusyState::Determinate((done as f32) / (total as f32));
                        self.state.status_text = format!("正在提取封面 {done} / {total}…");
                    }
                    dirty = true;
                }
                WorkerEvent::CoverBatchFinished { gen, failed } => {
                    if gen != self.workers.current_cover_gen() {
                        continue;
                    }
                    self.state.batch_pending_keys.clear();
                    self.state.sync_cover_pending();
                    if self.state.failed_covers_dirty {
                        self.state.failed_covers_dirty = false;
                        self.state.save_config();
                    }
                    if !self.state.scanning {
                        self.state.busy = BusyState::Idle;
                    }
                    self.state.status_text = if failed > 0 {
                        format!("封面提取完成（{failed} 部失败）")
                    } else {
                        format!(
                            "就绪 · {} 部作品 · {} 个视频",
                            self.state.cards.len(),
                            self.state.total_video_count
                        )
                    };
                    self.workers
                        .refresh_cover_cache_stats(Arc::clone(&self.state.storage));
                    dirty = true;
                }
                WorkerEvent::SingleCoverFinished {
                    series_key,
                    output_path,
                    clear_gen,
                    variant,
                    ok,
                } => {
                    if clear_gen != self.workers.current_single_cover_gen() {
                        continue;
                    }
                    let norm = path_map_key(&series_key);
                    if self.state.single_pending_keys.get(&norm).copied() != Some(variant) {
                        continue;
                    }
                    self.state.single_pending_keys.remove(&norm);
                    if self.state.record_cover_outcome(&series_key, ok) {
                        self.state.save_config();
                    }
                    if let Some(idx) = self.state.find_card_index(&series_key) {
                        let card = &mut self.state.cards[idx];
                        let title = card.series.title.clone();
                        if ok {
                            card.has_cover = true;
                            card.series.cover_path = Some(output_path.clone());
                            card.cover_revision = card.cover_revision.wrapping_add(1).max(1);
                            self.renderer.invalidate_cover(&output_path);
                            self.state.status_text = format!("已更新「{title}」的封面");
                        } else {
                            self.state.status_text = format!("重新抓取「{title}」的封面失败");
                        }
                    }
                    self.state.sync_cover_pending();
                    self.workers
                        .refresh_cover_cache_stats(Arc::clone(&self.state.storage));
                    dirty = true;
                }
                WorkerEvent::CoversCleared => {
                    self.renderer.clear_covers();
                    self.workers
                        .refresh_cover_cache_stats(Arc::clone(&self.state.storage));
                    if self.state.covers.is_available() && !self.state.cards.is_empty() {
                        self.queue_missing_covers();
                    } else {
                        if !self.state.scanning {
                            self.state.busy = BusyState::Idle;
                        }
                        self.state.status_text = "已清空封面缓存".to_string();
                    }
                    dirty = true;
                }
                WorkerEvent::CoversPruned { removed } => {
                    if removed > 0 {
                        self.workers
                            .refresh_cover_cache_stats(Arc::clone(&self.state.storage));
                    }
                }
                WorkerEvent::CoverCacheStats { count, bytes } => {
                    let mb = (bytes as f64) / (1024.0 * 1024.0);
                    self.state.cover_cache_info = format!("{count} 张 · {mb:.1} MB");
                    dirty = true;
                }
                WorkerEvent::CoverBytesReady {
                    path,
                    revision,
                    bytes,
                } => {
                    if self.pending_uploads.len() >= MAX_PENDING_UPLOADS {
                        self.pending_uploads.pop_back();
                    }
                    self.pending_uploads.push_front(PendingUpload {
                        path,
                        revision,
                        bytes,
                    });
                }
                WorkerEvent::PlayFinished { display_name, ok } => {
                    self.state.status_text = if ok {
                        format!("已打开「{display_name}」")
                    } else {
                        format!("无法打开「{display_name}」")
                    };
                    dirty = true;
                }
                WorkerEvent::DeleteFinished {
                    target,
                    requested,
                    recyclable,
                    error_code,
                } => {
                    let gone: Vec<String> = requested
                        .iter()
                        .filter(|p| !Path::new(p).exists())
                        .cloned()
                        .collect();
                    let remaining = requested.len().saturating_sub(gone.len());
                    if !gone.is_empty() {
                        self.state.remove_deleted_files(&gone);
                        layout_changed = true;
                    }
                    let label = match target {
                        DeleteTarget::Episode { display_name } => display_name,
                        DeleteTarget::Series { title } => title,
                    };
                    self.state.status_text = if remaining == 0 {
                        if recyclable {
                            format!("已将「{label}」移至回收站")
                        } else {
                            format!("已删除「{label}」")
                        }
                    } else {
                        let reason = util::describe_recycle_error(error_code);
                        if reason.is_empty() {
                            format!("「{label}」仍有 {remaining} 个文件未能删除")
                        } else {
                            format!("「{label}」仍有 {remaining} 个文件未能删除：{reason}")
                        }
                    };
                    dirty = true;
                }
            }
        }

        let scrolling_fast = (self.state.main_scroll.target - self.state.main_scroll.offset).abs() > 8.0;
        if self.flush_pending_uploads(if scrolling_fast { 2 } else { 8 }) {
            dirty = true;
        }
        if layout_changed {
            self.sync_layout_and_inputs();
        }
        if dirty {
            self.invalidate();
        }
    }

    unsafe fn flush_pending_uploads(&mut self, budget: usize) -> bool {
        let mut uploaded = false;
        let max_w = self.state.config.cover_width.max(480);
        for _ in 0..budget {
            let Some(item) = self.pending_uploads.pop_front() else {
                break;
            };
            if self
                .renderer
                .upload_cover_bytes(&item.path, item.revision, item.bytes.as_deref(), max_w)
            {
                uploaded = true;
            }
        }
        uploaded
    }

    unsafe fn handle_lbutton_down(&mut self, x: f32, y: f32) {
        let layout = self.layout();
        let target = layout.hit_test(x, y, &self.state);

        if !matches!(target, HitTarget::SearchBox | HitTarget::SettingsFfmpegBox) {
            self.queue_action(DeferredAction::FocusMain);
        }

        match target {
            HitTarget::MainScrollThumb => {
                if let Some(sb) = layout.main_scrollbar {
                    self.state.scrollbar_drag = Some(ScrollbarDrag::Main {
                        grab_offset: (y - sb.thumb.top).round() as i32,
                    });
                    SetCapture(self.hwnd);
                    self.invalidate();
                    return;
                }
            }
            HitTarget::MainScrollTrack => {
                if let Some(sb) = layout.main_scrollbar {
                    let thumb_h = sb.thumb.bottom - sb.thumb.top;
                    let next = sb.offset_for_thumb_top(y - thumb_h * 0.5);
                    self.state.main_scroll.set_immediate(next);
                    if self.state.section == NavSection::Settings {
                        self.sync_layout_and_inputs();
                    }
                    self.invalidate();
                    return;
                }
            }
            HitTarget::DrawerScrollThumb => {
                if let Some(ref d) = layout.drawer {
                    if let Some(sb) = d.scrollbar {
                        self.state.scrollbar_drag = Some(ScrollbarDrag::Drawer {
                            grab_offset: (y - sb.thumb.top).round() as i32,
                        });
                        SetCapture(self.hwnd);
                        self.invalidate();
                        return;
                    }
                }
            }
            HitTarget::DrawerScrollTrack => {
                if let Some(ref d) = layout.drawer {
                    if let Some(sb) = d.scrollbar {
                        let thumb_h = sb.thumb.bottom - sb.thumb.top;
                        let next = sb.offset_for_thumb_top(y - thumb_h * 0.5);
                        self.state.drawer_scroll.set_immediate(next);
                        self.invalidate();
                        return;
                    }
                }
            }
            _ => {}
        }

        self.state.pressed = target;
        self.invalidate();
    }

    unsafe fn handle_escape(&mut self) {
        if self.state.drawer_open {
            if matches!(self.state.scrollbar_drag, Some(ScrollbarDrag::Drawer { .. })) {
                self.state.scrollbar_drag = None;
                let _ = ReleaseCapture();
            }
            self.state.close_drawer();
            self.sync_layout_and_inputs();
            self.refresh_hover_from_cursor();
            self.invalidate();
        } else if !self.state.search_text.is_empty() || !self.search_input.text().is_empty() {
            self.search_input.set_text("");
            self.apply_search_now();
            self.queue_action(DeferredAction::FocusMain);
        } else if self.ffmpeg_input.is_focused() {
            self.ffmpeg_input
                .set_text(self.state.configured_ffmpeg_display());
            self.queue_action(DeferredAction::FocusMain);
        }
    }

    unsafe fn prepare_close(&mut self) {
        if self.closing {
            return;
        }
        self.closing = true;
        if self.state.section == NavSection::Settings {
            self.state.set_ffmpeg_path(&self.ffmpeg_input.text());
        }
        let zoomed = IsZoomed(self.hwnd).as_bool();
        let iconic = IsIconic(self.hwnd).as_bool();
        let normal_screen_rect = if !zoomed && !iconic {
            let mut rc = RECT::default();
            if GetWindowRect(self.hwnd, &mut rc).is_ok() {
                Some(rc)
            } else {
                None
            }
        } else {
            let mut wp = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if GetWindowPlacement(self.hwnd, &mut wp).is_ok() {
                let nr = wp.rcNormalPosition;
                let monitor = MonitorFromRect(&nr, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let (ox, oy) = if GetMonitorInfoW(monitor, &mut mi).as_bool() {
                    (
                        mi.rcWork.left - mi.rcMonitor.left,
                        mi.rcWork.top - mi.rcMonitor.top,
                    )
                } else {
                    (0, 0)
                };
                Some(RECT {
                    left: nr.left + ox,
                    top: nr.top + oy,
                    right: nr.right + ox,
                    bottom: nr.bottom + oy,
                })
            } else {
                None
            }
        };
        if let Some(rc) = normal_screen_rect {
            self.state.config.window_rect_px = Some([rc.left, rc.top, rc.right, rc.bottom]);
            let monitor = MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST);
            let mon_dpi = monitor_dpi(monitor, self.dpi);
            let w_dip = util::px_to_dip(rc.right - rc.left, mon_dpi).round() as i32;
            let h_dip = util::px_to_dip(rc.bottom - rc.top, mon_dpi).round() as i32;
            self.state.config.window_x = Some(util::px_to_dip(rc.left, mon_dpi).round() as i32);
            self.state.config.window_y = Some(util::px_to_dip(rc.top, mon_dpi).round() as i32);
            self.state.config.window_width = w_dip.max(theme::MIN_WINDOW_WIDTH);
            self.state.config.window_height = h_dip.max(theme::MIN_WINDOW_HEIGHT);
        }
        self.state.config.window_maximized = zoomed;
        self.state.failed_covers_dirty = false;
        self.state.save_config();

        self.workers.cancel_all();
        let _ = KillTimer(self.hwnd, TIMER_SEARCH);
    }
}

unsafe fn take_pending_action(hwnd: HWND) -> Option<DeferredAction> {
    let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
    if ptr.is_null() {
        return None;
    }
    (*ptr).pending_actions.pop_front()
}

unsafe fn run_deferred_action(hwnd: HWND, action: DeferredAction) {
    match action {
        DeferredAction::AddRoot => {
            if let Some(folder) = util::pick_folder(hwnd, "选择视频所在目录") {
                let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
                if ptr.is_null() {
                    return;
                }
                let app = &mut *ptr;
                let added = app.state.add_root_paths(&[folder]);
                if added > 0 {
                    app.sync_layout_and_inputs();
                    app.trigger_scan(false);
                } else {
                    app.invalidate();
                }
            }
        }
        DeferredAction::BrowseFfmpeg => {
            if let Some(path) = util::pick_ffmpeg_exe(hwnd) {
                let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
                if ptr.is_null() {
                    return;
                }
                let app = &mut *ptr;
                app.ffmpeg_input.set_text(&path);
                app.commit_ffmpeg_input();
            }
        }
        DeferredAction::RenameCard(key) => {
            let snapshot = {
                let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
                if ptr.is_null() {
                    return;
                }
                let app = &*ptr;
                app.state.find_card_index(&key).map(|idx| {
                    let card = &app.state.cards[idx];
                    (
                        card.series.title.clone(),
                        card.series.title != card.series.original_title,
                        app.dpi,
                    )
                })
            };
            let Some((current, can_reset, dpi)) = snapshot else {
                return;
            };
            let outcome = dialogs::show_rename_dialog(hwnd, &current, can_reset, dpi);
            let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
            if ptr.is_null() {
                return;
            }
            let app = &mut *ptr;
            match outcome {
                RenameOutcome::Rename(next) => {
                    if app.state.rename_series(&key, &next) {
                        app.sync_layout_and_inputs();
                        app.invalidate();
                    }
                }
                RenameOutcome::Reset => {
                    if app.state.reset_series_title(&key) {
                        app.sync_layout_and_inputs();
                        app.invalidate();
                    }
                }
                RenameOutcome::Cancel => {}
            }
        }
        DeferredAction::DeleteCard(key) => {
            let snapshot = {
                let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
                if ptr.is_null() {
                    return;
                }
                let app = &*ptr;
                app.state.find_card_index(&key).map(|idx| {
                    let card = &app.state.cards[idx];
                    (
                        card.series.title.clone(),
                        card.series.files.iter().map(|f| f.full_path.clone()).collect::<Vec<_>>(),
                        app.dpi,
                    )
                })
            };
            let Some((title, paths, dpi)) = snapshot else {
                return;
            };
            if paths.is_empty() {
                return;
            }
            let recyclable = util::all_probably_recyclable(&paths);
            let (headline, detail, warning, label) = if recyclable {
                (
                    "移至回收站",
                    format!("「{title}」（{} 个文件）", paths.len()),
                    "",
                    "移至回收站",
                )
            } else {
                (
                    "永久删除",
                    format!("「{title}」（{} 个文件）", paths.len()),
                    "不支持回收站，删除后无法恢复。",
                    "删除",
                )
            };
            if dialogs::show_confirm_dialog(hwnd, headline, &detail, warning, label, true, dpi) {
                let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
                if ptr.is_null() {
                    return;
                }
                let app = &mut *ptr;
                app.state.status_text = format!("正在删除「{title}」…");
                app.workers
                    .delete_to_recycle_bin(DeleteTarget::Series { title }, paths, recyclable);
                app.invalidate();
            }
        }
        DeferredAction::DeleteEpisode {
            series_key,
            full_path,
        } => {
            let snapshot = {
                let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
                if ptr.is_null() {
                    return;
                }
                let app = &*ptr;
                let target = path_map_key(&full_path);
                app.state.find_card_index(&series_key).and_then(|idx| {
                    let card = &app.state.cards[idx];
                    let ep_idx = card
                        .series
                        .files
                        .iter()
                        .position(|f| path_map_key(&f.full_path) == target)?;
                    let file = &card.series.files[ep_idx];
                    let display_name = card
                        .cached_display_names
                        .get(ep_idx)
                        .cloned()
                        .unwrap_or_else(|| file.file_name.clone());
                    Some((display_name, file.file_name.clone(), file.full_path.clone(), app.dpi))
                })
            };
            let Some((display_name, file_name, path, dpi)) = snapshot else {
                return;
            };
            let paths = vec![path];
            let recyclable = util::all_probably_recyclable(&paths);
            let (headline, detail, warning, label) = if recyclable {
                ("移至回收站", format!("「{file_name}」"), "", "移至回收站")
            } else {
                (
                    "永久删除",
                    format!("「{file_name}」"),
                    "不支持回收站，删除后无法恢复。",
                    "删除",
                )
            };
            if dialogs::show_confirm_dialog(hwnd, headline, &detail, warning, label, true, dpi) {
                let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
                if ptr.is_null() {
                    return;
                }
                let app = &mut *ptr;
                app.state.status_text = format!("正在删除「{display_name}」…");
                app.workers.delete_to_recycle_bin(
                    DeleteTarget::Episode { display_name },
                    paths,
                    recyclable,
                );
                app.invalidate();
            }
        }
        DeferredAction::ContextMenu { x_px, y_px } => {
            let snapshot = {
                let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
                if ptr.is_null() {
                    return;
                }
                (*ptr).snapshot_context_menu(x_px, y_px)
            };
            let Some(snap) = snapshot else {
                return;
            };
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let screen_pt = match &snap {
                MenuSnapshot::Card {
                    can_reset,
                    paths,
                    screen_pt,
                    ..
                } => {
                    let delete_label = if util::all_probably_recyclable(paths) {
                        "移至回收站…"
                    } else {
                        "永久删除…"
                    };
                    append_menu_item(menu, CMD_CARD_OPEN, "打开详情");
                    append_menu_item(menu, CMD_CARD_RENAME, "重命名…");
                    if *can_reset {
                        append_menu_item(menu, CMD_CARD_RESET_TITLE, "恢复默认名称");
                    }
                    append_menu_item(menu, CMD_CARD_RECAPTURE, "重新抓取封面");
                    append_menu_item(menu, CMD_CARD_REVEAL, "在资源管理器中打开");
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    append_menu_item(menu, CMD_CARD_DELETE, delete_label);
                    *screen_pt
                }
                MenuSnapshot::Episode {
                    full_path,
                    watched,
                    screen_pt,
                    ..
                } => {
                    let delete_label = if util::all_probably_recyclable(std::slice::from_ref(full_path)) {
                        "移至回收站…"
                    } else {
                        "永久删除…"
                    };
                    append_menu_item(menu, CMD_EP_PLAY, "播放");
                    append_menu_item(
                        menu,
                        CMD_EP_TOGGLE_WATCH,
                        if *watched { "取消已看标记" } else { "标记为已看" },
                    );
                    append_menu_item(menu, CMD_EP_REVEAL, "在资源管理器中打开");
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    append_menu_item(menu, CMD_EP_DELETE, delete_label);
                    *screen_pt
                }
            };

            let cmd = TrackPopupMenuEx(
                menu,
                (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
                screen_pt.x,
                screen_pt.y,
                hwnd,
                None,
            )
            .0 as usize;
            let _ = DestroyMenu(menu);
            if cmd == 0 {
                return;
            }

            let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
            if ptr.is_null() {
                return;
            }
            let app = &mut *ptr;
            match snap {
                MenuSnapshot::Card { series_key, .. } => match cmd {
                    CMD_CARD_OPEN => {
                        if let Some(idx) = app.state.find_card_index(&series_key) {
                            app.state.open_drawer_for(idx);
                            app.sync_layout_and_inputs();
                            app.refresh_hover_from_cursor();
                            app.invalidate();
                        }
                    }
                    CMD_CARD_RENAME => app.queue_action(DeferredAction::RenameCard(series_key)),
                    CMD_CARD_RESET_TITLE => {
                        if app.state.reset_series_title(&series_key) {
                            app.sync_layout_and_inputs();
                            app.invalidate();
                        }
                    }
                    CMD_CARD_RECAPTURE => {
                        if let Some(idx) = app.state.find_card_index(&series_key) {
                            app.recapture_card_cover(idx);
                        }
                    }
                    CMD_CARD_REVEAL => {
                        if let Some(idx) = app.state.find_card_index(&series_key) {
                            let card = &app.state.cards[idx];
                            let path = card
                                .series
                                .first_file()
                                .map(|f| f.full_path.as_str())
                                .unwrap_or(&card.series.folder_path);
                            util::reveal_in_explorer(path);
                        }
                    }
                    CMD_CARD_DELETE => app.queue_action(DeferredAction::DeleteCard(series_key)),
                    _ => {}
                },
                MenuSnapshot::Episode {
                    series_key,
                    full_path,
                    ..
                } => match cmd {
                    CMD_EP_PLAY => app.play_episode_by_path(&series_key, &full_path),
                    CMD_EP_TOGGLE_WATCH => {
                        app.state.toggle_watched(&full_path);
                        app.invalidate();
                    }
                    CMD_EP_REVEAL => util::reveal_in_explorer(&full_path),
                    CMD_EP_DELETE => app.queue_action(DeferredAction::DeleteEpisode {
                        series_key,
                        full_path,
                    }),
                    _ => {}
                },
            }
        }
        DeferredAction::Minimize => {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
        DeferredAction::ToggleMaximize => {
            let cmd = {
                let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
                if ptr.is_null() {
                    return;
                }
                if (*ptr).state.maximized {
                    SW_RESTORE
                } else {
                    SW_MAXIMIZE
                }
            };
            let _ = ShowWindow(hwnd, cmd);
        }
        DeferredAction::CloseWindow => {
            let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
            if !ptr.is_null() {
                (*ptr).prepare_close();
            }
            let _ = DestroyWindow(hwnd);
        }
        DeferredAction::FocusMain => {
            let _ = SetFocus(hwnd);
        }
        DeferredAction::FocusSearch => {
            let child = {
                let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
                if ptr.is_null() {
                    return;
                }
                (*ptr).search_input.hwnd()
            };
            let _ = SetFocus(child);
        }
        DeferredAction::FocusSearchSelectAll => {
            let child = {
                let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
                if ptr.is_null() {
                    return;
                }
                (*ptr).search_input.hwnd()
            };
            text_input::focus_hwnd_select_all(child);
        }
        DeferredAction::FocusFfmpegSelectAll => {
            let child = {
                let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
                if ptr.is_null() {
                    return;
                }
                (*ptr).ffmpeg_input.hwnd()
            };
            text_input::focus_hwnd_select_all(child);
        }
    }
}

fn build_cover_job_if_missing(
    card: &mut crate::state::CardEntry,
    storage: &videomanager_core::storage::AppStorage,
) -> Option<CoverJob> {
    if card.has_cover || card.cover_pending {
        return None;
    }
    let first = card.series.first_file()?;
    let output_path = storage.cover_path_for(&card.series.key);
    if output_path.is_file() {
        card.has_cover = true;
        card.series.cover_path = Some(output_path.to_string_lossy().into_owned());
        return None;
    }
    let video_path = PathBuf::from(&first.full_path);
    if !video_path.is_file() {
        return None;
    }
    Some(CoverJob {
        series_key: card.series.key.clone(),
        video_path,
        output_path,
    })
}

unsafe fn append_menu_item(menu: HMENU, id: usize, label: &str) {
    let wide = util::to_wide(label);
    let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(wide.as_ptr()));
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCALCSIZE && wparam.0 != 0 {
        if IsIconic(hwnd).as_bool() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
        if IsZoomed(hwnd).as_bool() {
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut mi).as_bool() {
                params.rgrc[0] = mi.rcWork;
            }
        }
        return LRESULT(0);
    }

    let ptr = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    // 下列消息会销毁窗口或同步触发子消息回调，先结束 `&mut AppWindow` 借用再调用 Win32 API
    if msg == WM_NCDESTROY {
        util::set_window_ptr(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(ptr));
        PostQuitMessage(0);
        return LRESULT(0);
    }
    if msg == WM_CLOSE {
        (*ptr).prepare_close();
        let _ = DestroyWindow(hwnd);
        return LRESULT(0);
    }
    if msg == WM_DPICHANGED {
        let next_dpi = ((wparam.0 as u32) & 0xFFFF).max(96);
        let suggested = *(lparam.0 as *const RECT);
        {
            let app = &mut *ptr;
            app.dpi = next_dpi;
            app.renderer.set_dpi(next_dpi);
            app.search_input.update_dpi(next_dpi, 12.5);
            app.ffmpeg_input.update_dpi(next_dpi, 12.5);
        }
        let _ = SetWindowPos(
            hwnd,
            HWND::default(),
            suggested.left,
            suggested.top,
            suggested.right - suggested.left,
            suggested.bottom - suggested.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let ptr_after = util::get_window_ptr(hwnd, GWLP_USERDATA) as *mut AppWindow;
        if !ptr_after.is_null() {
            let app = &mut *ptr_after;
            app.sync_layout_and_inputs();
            app.force_invalidate();
        }
        return LRESULT(0);
    }
    let app = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
            mmi.ptMinTrackSize.x = util::dip_to_px(theme::MIN_WINDOW_WIDTH as f32, app.dpi);
            mmi.ptMinTrackSize.y = util::dip_to_px(theme::MIN_WINDOW_HEIGHT as f32, app.dpi);
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: util::loword_i16(lparam.0 as usize),
                y: util::hiword_i16(lparam.0 as usize),
            };
            let _ = ScreenToClient(hwnd, &mut pt);
            let x = util::px_to_dip(pt.x, app.dpi);
            let y = util::px_to_dip(pt.y, app.dpi);
            let layout = app.layout();

            if !app.state.maximized {
                let b = 6.0;
                let left = x < b;
                let right = x >= layout.width - b;
                let over_caption_btn = x >= layout.btn_min.left && y < theme::TITLEBAR_HEIGHT;
                let top = y < if over_caption_btn { 3.5 } else { b };
                let bottom = y >= layout.height - b;
                let hit = match (left, right, top, bottom) {
                    (true, _, true, _) => Some(HTTOPLEFT),
                    (_, true, true, _) => Some(HTTOPRIGHT),
                    (true, _, _, true) => Some(HTBOTTOMLEFT),
                    (_, true, _, true) => Some(HTBOTTOMRIGHT),
                    (true, _, _, _) => Some(HTLEFT),
                    (_, true, _, _) => Some(HTRIGHT),
                    (_, _, true, _) => Some(HTTOP),
                    (_, _, _, true) => Some(HTBOTTOM),
                    _ => None,
                };
                if let Some(code) = hit {
                    return LRESULT(code as isize);
                }
            }

            if layout.hit_test(x, y, &app.state) == HitTarget::CaptionDrag {
                LRESULT(HTCAPTION as isize)
            } else {
                LRESULT(HTCLIENT as isize)
            }
        }
        WM_SIZE => {
            if wparam.0 == SIZE_MINIMIZED as usize || IsIconic(hwnd).as_bool() {
                return LRESULT(0);
            }
            let w_px = (lparam.0 as u32) & 0xFFFF;
            let h_px = ((lparam.0 as u32) >> 16) & 0xFFFF;
            app.state.maximized = IsZoomed(hwnd).as_bool();
            if w_px > 0 && h_px > 0 {
                app.width_dip = util::px_to_dip(w_px as i32, app.dpi);
                app.height_dip = util::px_to_dip(h_px as i32, app.dpi);
                app.renderer.resize(w_px, h_px);
                app.sync_layout_and_inputs();
                app.force_invalidate();
            }
            LRESULT(0)
        }
        WM_APP_DEFERRED => LRESULT(0),
        WM_CTLCOLOREDIT => {
            let child = HWND(lparam.0 as *mut core::ffi::c_void);
            let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
            if child == app.search_input.hwnd() {
                return app.search_input.handle_ctlcolor(hdc);
            }
            if child == app.ffmpeg_input.hwnd() {
                return app.ffmpeg_input.handle_ctlcolor(hdc);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as u16;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            match (id, code) {
                (ID_SEARCH_EDIT, EN_CHANGE) => {
                    if !app.search_input.is_suppressing_change() {
                        let _ = SetTimer(hwnd, TIMER_SEARCH, 120, None);
                    }
                }
                (ID_SEARCH_EDIT, EN_SETFOCUS) => {
                    app.state.search_focused = true;
                    app.invalidate();
                }
                (ID_SEARCH_EDIT, EN_KILLFOCUS) => {
                    app.state.search_focused = false;
                    app.invalidate();
                }
                (ID_FFMPEG_EDIT, EN_SETFOCUS) => {
                    app.state.ffmpeg_focused = true;
                    app.invalidate();
                }
                (ID_FFMPEG_EDIT, EN_KILLFOCUS) => {
                    app.state.ffmpeg_focused = false;
                    app.commit_ffmpeg_input();
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_INPUT_ENTER => {
            let id = wparam.0 as u16;
            if id == ID_SEARCH_EDIT {
                app.apply_search_now();
            } else if id == ID_FFMPEG_EDIT {
                app.commit_ffmpeg_input();
                app.queue_action(DeferredAction::FocusMain);
            }
            LRESULT(0)
        }
        WM_APP_INPUT_ESCAPE => {
            app.handle_escape();
            LRESULT(0)
        }
        WM_APP_INPUT_SHORTCUT_F5 => {
            app.trigger_scan(true);
            LRESULT(0)
        }
        WM_APP_INPUT_SHORTCUT_FIND => {
            app.queue_action(DeferredAction::FocusSearchSelectAll);
            LRESULT(0)
        }
        WM_APP_EVENT => {
            app.handle_worker_events();
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_SEARCH {
                app.apply_search_now();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !app.tracking_mouse {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
                app.tracking_mouse = true;
            }
            let x = util::px_to_dip(util::loword_i16(lparam.0 as usize), app.dpi);
            let y = util::px_to_dip(util::hiword_i16(lparam.0 as usize), app.dpi);
            let layout = app.layout();

            if let Some(drag) = app.state.scrollbar_drag {
                match drag {
                    ScrollbarDrag::Main { grab_offset } => {
                        if let Some(sb) = layout.main_scrollbar {
                            let next = sb.offset_for_thumb_top(y - grab_offset as f32);
                            app.state.main_scroll.set_immediate(next);
                            if app.state.section == NavSection::Settings {
                                app.sync_layout_and_inputs();
                            }
                            app.invalidate();
                        }
                    }
                    ScrollbarDrag::Drawer { grab_offset } => {
                        if let Some(ref d) = layout.drawer {
                            if let Some(sb) = d.scrollbar {
                                let next = sb.offset_for_thumb_top(y - grab_offset as f32);
                                app.state.drawer_scroll.set_immediate(next);
                                app.invalidate();
                            }
                        }
                    }
                }
                return LRESULT(0);
            }

            let next_hover = layout.hit_test(x, y, &app.state);
            if next_hover != app.state.hover {
                app.state.hover = next_hover;
                app.invalidate();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            app.tracking_mouse = false;
            if app.state.scrollbar_drag.is_none() && app.state.hover != HitTarget::None {
                app.state.hover = HitTarget::None;
                app.invalidate();
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 as u16) as u32 == HTCLIENT {
                app.apply_hover_cursor();
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let x = util::px_to_dip(util::loword_i16(lparam.0 as usize), app.dpi);
            let y = util::px_to_dip(util::hiword_i16(lparam.0 as usize), app.dpi);
            app.handle_lbutton_down(x, y);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if app.state.scrollbar_drag.take().is_some() {
                let _ = ReleaseCapture();
                app.invalidate();
                return LRESULT(0);
            }
            let x = util::px_to_dip(util::loword_i16(lparam.0 as usize), app.dpi);
            let y = util::px_to_dip(util::hiword_i16(lparam.0 as usize), app.dpi);
            let target = app.layout().hit_test(x, y, &app.state);
            let pressed = std::mem::take(&mut app.state.pressed);
            if target != HitTarget::None && target == pressed {
                app.handle_click(target);
            } else {
                app.invalidate();
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let x = util::px_to_dip(util::loword_i16(lparam.0 as usize), app.dpi);
            let y = util::px_to_dip(util::hiword_i16(lparam.0 as usize), app.dpi);
            if app.layout().hit_test(x, y, &app.state) == HitTarget::DrawerTitle {
                if let Some(key) = app.state.selected_key.clone() {
                    app.queue_action(DeferredAction::RenameCard(key));
                }
                return LRESULT(0);
            }
            // 快速连点排序、翻页等按钮时视作普通按下，避免第二次点击被双击消息吞掉
            app.handle_lbutton_down(x, y);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let x_px = util::loword_i16(lparam.0 as usize);
            let y_px = util::hiword_i16(lparam.0 as usize);
            app.queue_action(DeferredAction::ContextMenu { x_px, y_px });
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if app.state.scrollbar_drag.take().is_some() {
                app.invalidate();
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let wheel_delta = util::hiword_i16(wparam.0) as f32 / (WHEEL_DELTA as f32);
            let step = -wheel_delta * 126.0;
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = ScreenToClient(hwnd, &mut pt);
            let x = util::px_to_dip(pt.x, app.dpi);
            let y = util::px_to_dip(pt.y, app.dpi);
            let layout = app.layout();

            let in_drawer = app.state.drawer_open
                && layout
                    .drawer
                    .as_ref()
                    .map(|d| contains(d.panel, x, y))
                    .unwrap_or(false);
            let changed = if in_drawer {
                app.state.drawer_scroll.clamp(layout.drawer_max_scroll());
                let prev = app.state.drawer_scroll.target;
                app.state.drawer_scroll.scroll_by(step);
                (app.state.drawer_scroll.target - prev).abs() > f32::EPSILON
            } else {
                app.state.main_scroll.clamp(layout.main_max_scroll);
                let prev = app.state.main_scroll.target;
                app.state.main_scroll.scroll_by(step);
                (app.state.main_scroll.target - prev).abs() > f32::EPSILON
            };
            if changed {
                app.invalidate();
            }
            LRESULT(0)
        }
        WM_DROPFILES => {
            let hdrop = HDROP(wparam.0 as *mut core::ffi::c_void);
            app.handle_drop_files(hdrop);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            if vk == VK_F5.0 {
                app.trigger_scan(true);
                return LRESULT(0);
            }
            if ctrl && vk == VK_F.0 {
                app.queue_action(DeferredAction::FocusSearchSelectAll);
                return LRESULT(0);
            }
            if vk == VK_ESCAPE.0 {
                app.handle_escape();
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let layout = app.layout();
            app.state.main_scroll.clamp(layout.main_max_scroll);
            app.state.drawer_scroll.clamp(layout.drawer_max_scroll());
            app.dirty = false;
            app.renderer.render(&app.state, &layout, &app.workers);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }

        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
