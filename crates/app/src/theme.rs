//! 视觉设计令牌：沿用旧版深海夜蓝基底与天蓝—靛紫强调色体系。

use windows::Win32::Foundation::COLORREF;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

pub const APP_TITLE: &str = "媒体库";
pub const FONT_FAMILY: &str = "Microsoft YaHei UI";

// ─── 布局常量（DIP） ───

pub const MIN_WINDOW_WIDTH: i32 = 980;
pub const MIN_WINDOW_HEIGHT: i32 = 640;

pub const TITLEBAR_HEIGHT: f32 = 48.0;
pub const CAPTION_BTN_WIDTH: f32 = 46.0;
pub const SIDEBAR_WIDTH: f32 = 216.0;
pub const STATUSBAR_HEIGHT: f32 = 34.0;
pub const TOOLBAR_HEIGHT: f32 = 64.0;
pub const DRAWER_WIDTH: f32 = 472.0;
pub const DRAWER_HEADER_HEIGHT: f32 = 244.0;

pub const CONTENT_PAD_X: f32 = 26.0;
pub const CARD_GAP_X: f32 = 18.0;
pub const CARD_GAP_Y: f32 = 18.0;
pub const CARD_RADIUS: f32 = 12.0;

pub const EPISODE_ROW_HEIGHT: f32 = 54.0;
pub const EPISODE_ROW_GAP: f32 = 6.0;
pub const ROOT_ROW_HEIGHT: f32 = 64.0;
pub const ROOT_ROW_GAP: f32 = 10.0;
pub const SCROLLBAR_WIDTH: f32 = 10.0;

#[inline]
pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: (r as f32) / 255.0,
        g: (g as f32) / 255.0,
        b: (b as f32) / 255.0,
        a,
    }
}

#[inline]
pub const fn hex(r: u8, g: u8, b: u8) -> D2D1_COLOR_F {
    rgba(r, g, b, 1.0)
}

#[inline]
pub const fn colorref(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

// ─── 界面配色 ───

pub const BG: D2D1_COLOR_F = hex(0x0A, 0x10, 0x20);
pub const TITLEBAR: D2D1_COLOR_F = hex(0x0B, 0x12, 0x20);
pub const SIDEBAR_TOP: D2D1_COLOR_F = hex(0x0D, 0x15, 0x26);
pub const SIDEBAR_BOTTOM: D2D1_COLOR_F = hex(0x0A, 0x10, 0x20);
pub const SURFACE: D2D1_COLOR_F = hex(0x13, 0x1F, 0x36);
pub const SURFACE_HOVER: D2D1_COLOR_F = hex(0x1A, 0x29, 0x42);
pub const SURFACE_PRESSED: D2D1_COLOR_F = hex(0x12, 0x20, 0x3A);
pub const EP_BADGE_BG: D2D1_COLOR_F = hex(0x16, 0x23, 0x3A);
pub const INPUT_BG: D2D1_COLOR_F = hex(0x0E, 0x18, 0x2A);
pub const DRAWER_BG: D2D1_COLOR_F = hex(0x0E, 0x17, 0x28);
pub const STATUS_BG: D2D1_COLOR_F = hex(0x0C, 0x14, 0x24);
pub const BADGE_BG: D2D1_COLOR_F = rgba(0x05, 0x09, 0x0F, 0.72);
pub const SCRIM: D2D1_COLOR_F = rgba(0x05, 0x09, 0x10, 0.70);
pub const PENDING_OVERLAY: D2D1_COLOR_F = rgba(0x05, 0x09, 0x0F, 0.67);

pub const BORDER: D2D1_COLOR_F = hex(0x22, 0x31, 0x4C);
pub const BORDER_STRONG: D2D1_COLOR_F = hex(0x2E, 0x43, 0x66);
pub const BORDER_FOCUS: D2D1_COLOR_F = hex(0x3B, 0xA9, 0xE8);
pub const BORDER_SUBTLE: D2D1_COLOR_F = rgba(0xFF, 0xFF, 0xFF, 0.12);

pub const ACCENT: D2D1_COLOR_F = hex(0x3B, 0xA9, 0xE8);
pub const ACCENT_END: D2D1_COLOR_F = hex(0x7A, 0x6B, 0xE8);
pub const ACCENT_HOVER: D2D1_COLOR_F = hex(0x5F, 0xC4, 0xF5);
pub const ACCENT_PRESSED: D2D1_COLOR_F = hex(0x2D, 0x8E, 0xC9);
pub const ACCENT_SOFT: D2D1_COLOR_F = hex(0x5F, 0xC4, 0xF5);
pub const ACCENT_TEXT: D2D1_COLOR_F = hex(0x08, 0x11, 0x1F);
pub const ACCENT_TINT: D2D1_COLOR_F = rgba(0x3B, 0xA9, 0xE8, 0.18);
pub const ACCENT_BORDER: D2D1_COLOR_F = rgba(0x3B, 0xA9, 0xE8, 0.55);

pub const NAV_HOVER: D2D1_COLOR_F = rgba(0x1E, 0x33, 0x48, 0.48);
pub const CHROME_HOVER: D2D1_COLOR_F = hex(0x1E, 0x2F, 0x4C);
pub const CLOSE_HOVER: D2D1_COLOR_F = hex(0xD6, 0x4B, 0x4B);
pub const CLOSE_PRESSED: D2D1_COLOR_F = hex(0xB8, 0x3B, 0x3B);

pub const TEXT: D2D1_COLOR_F = hex(0xE8, 0xF1, 0xFA);
pub const TEXT_DIM: D2D1_COLOR_F = hex(0x8F, 0xA3, 0xBC);
pub const TEXT_MUTED: D2D1_COLOR_F = hex(0x5D, 0x70, 0x8A);
pub const WHITE: D2D1_COLOR_F = hex(0xFF, 0xFF, 0xFF);
pub const WATERMARK_TEXT: D2D1_COLOR_F = rgba(0xE8, 0xF1, 0xFA, 0.13);

pub const OK: D2D1_COLOR_F = hex(0x4F, 0xD1, 0xA5);
pub const DANGER: D2D1_COLOR_F = hex(0xD6, 0x4B, 0x4B);
pub const DANGER_HOVER: D2D1_COLOR_F = hex(0xE5, 0x62, 0x62);
pub const DANGER_TINT: D2D1_COLOR_F = rgba(0xD6, 0x4B, 0x4B, 0.16);

pub const SCROLL_THUMB: D2D1_COLOR_F = rgba(0xA9, 0xC7, 0xE8, 0.20);
pub const SCROLL_THUMB_HOVER: D2D1_COLOR_F = rgba(0xA9, 0xC7, 0xE8, 0.40);
pub const SCROLL_THUMB_DRAG: D2D1_COLOR_F = rgba(0xA9, 0xC7, 0xE8, 0.60);

pub const GDI_INPUT_BG: COLORREF = colorref(0x0E, 0x18, 0x2A);
pub const GDI_DIALOG_BG: COLORREF = colorref(0x10, 0x1B, 0x2D);
pub const GDI_DIALOG_BORDER: COLORREF = colorref(0x22, 0x31, 0x4C);
pub const GDI_BTN_BG: COLORREF = colorref(0x16, 0x23, 0x3A);
pub const GDI_BTN_HOVER: COLORREF = colorref(0x1E, 0x2F, 0x4C);
pub const GDI_ACCENT: COLORREF = colorref(0x3B, 0xA9, 0xE8);
pub const GDI_ACCENT_HOVER: COLORREF = colorref(0x5F, 0xC4, 0xF5);
pub const GDI_ACCENT_TEXT: COLORREF = colorref(0x08, 0x11, 0x1F);
pub const GDI_DANGER: COLORREF = colorref(0xD6, 0x4B, 0x4B);
pub const GDI_DANGER_HOVER: COLORREF = colorref(0xE5, 0x62, 0x62);
pub const GDI_TEXT: COLORREF = colorref(0xE8, 0xF1, 0xFA);
pub const GDI_TEXT_DIM: COLORREF = colorref(0x8F, 0xA3, 0xBC);
pub const GDI_WARN_TEXT: COLORREF = colorref(0xF2, 0xA6, 0x5B);

const PLACEHOLDER_PALETTE: [D2D1_COLOR_F; 6] = [
    hex(0x1B, 0x3A, 0x5C),
    hex(0x2A, 0x2C, 0x5E),
    hex(0x1E, 0x4A, 0x52),
    hex(0x3A, 0x2A, 0x50),
    hex(0x18, 0x39, 0x3F),
    hex(0x33, 0x2C, 0x42),
];

/// 按标题稳定映射到占位封面背景色。
pub fn placeholder_color(title: &str) -> D2D1_COLOR_F {
    let mut h: u32 = 2166136261;
    for b in title.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    PLACEHOLDER_PALETTE[(h as usize) % PLACEHOLDER_PALETTE.len()]
}

/// 提取无封面占位首字符。
pub fn title_initial(title: &str) -> String {
    for ch in title.chars() {
        if ch.is_alphanumeric() {
            return ch.to_uppercase().collect();
        }
    }
    "?".to_string()
}
