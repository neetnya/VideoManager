//! 基于 Direct2D / DirectWrite / WIC 的硬件加速界面渲染器。
//!
//! 卡片圆角采用预构建凹角几何遮盖配合硬件轴对齐裁切，完全避免每卡 `PushLayer`
//! 导致的离屏合成与批处理打断；常用矢量路径与 UTF-16 文本缓冲跨帧复用。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use videomanager_core::models::{path_map_key, CardSize};
use windows::core::{w, Interface, Result, PCWSTR};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
    D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1LinearGradientBrush,
    ID2D1PathGeometry, ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_ALIASED,
    D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_LINE_JOIN_ROUND, D2D1_PRESENT_OPTIONS_IMMEDIATELY, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE,
    D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE, D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeMedianCut,
    WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use crate::hit_test::{rect, DrawerLayout, HitTarget, Layout, ScrollbarLayout};
use crate::state::{AppState, BusyState, CardEntry, NavSection, ScrollbarDrag};
use crate::theme;
use crate::util;
use crate::worker::WorkerHub;

const BITMAP_CACHE_CAPACITY: usize = 280;

#[inline]
fn pt(x: f32, y: f32) -> D2D_POINT_2F {
    D2D_POINT_2F { x, y }
}

#[inline]
fn rrect(r: D2D_RECT_F, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: r,
        radiusX: radius,
        radiusY: radius,
    }
}

#[inline]
fn mat_translate(x: f32, y: f32) -> Matrix3x2 {
    Matrix3x2 {
        M11: 1.0,
        M12: 0.0,
        M21: 0.0,
        M22: 1.0,
        M31: x,
        M32: y,
    }
}

#[inline]
fn mat_flip_x_translate(x: f32, y: f32) -> Matrix3x2 {
    Matrix3x2 {
        M11: -1.0,
        M12: 0.0,
        M21: 0.0,
        M22: 1.0,
        M31: x,
        M32: y,
    }
}

#[inline]
fn mat_scale_translate(s: f32, x: f32, y: f32) -> Matrix3x2 {
    Matrix3x2 {
        M11: s,
        M12: 0.0,
        M21: 0.0,
        M22: s,
        M31: x,
        M32: y,
    }
}

struct CachedGeometries {
    corner_tl: ID2D1PathGeometry,
    play_unit: ID2D1PathGeometry,
    folder_icon: ID2D1PathGeometry,
}

impl CachedGeometries {
    unsafe fn new(d2d: &ID2D1Factory) -> Result<Self> {
        let r = theme::CARD_RADIUS;
        let corner_tl = d2d.CreatePathGeometry()?;
        let sink = corner_tl.Open()?;
        sink.BeginFigure(pt(-0.5, -0.5), D2D1_FIGURE_BEGIN_FILLED);
        sink.AddLine(pt(r, -0.5));
        sink.AddLine(pt(r, 0.0));
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: pt(0.0, r),
            size: D2D_SIZE_F { width: r, height: r },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
            arcSize: D2D1_ARC_SIZE_SMALL,
        });
        sink.AddLine(pt(-0.5, r));
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;

        let play_unit = d2d.CreatePathGeometry()?;
        let ps = play_unit.Open()?;
        ps.BeginFigure(pt(-0.65, -0.85), D2D1_FIGURE_BEGIN_FILLED);
        ps.AddLine(pt(0.95, 0.0));
        ps.AddLine(pt(-0.65, 0.85));
        ps.EndFigure(D2D1_FIGURE_END_CLOSED);
        ps.Close()?;

        let folder_icon = d2d.CreatePathGeometry()?;
        let fs = folder_icon.Open()?;
        fs.BeginFigure(pt(-6.5, -4.5), D2D1_FIGURE_BEGIN_HOLLOW);
        fs.AddLine(pt(-1.8, -4.5));
        fs.AddLine(pt(-0.3, -2.6));
        fs.AddLine(pt(6.5, -2.6));
        fs.AddLine(pt(6.5, 4.8));
        fs.AddLine(pt(-6.5, 4.8));
        fs.EndFigure(D2D1_FIGURE_END_CLOSED);
        fs.Close()?;

        Ok(Self {
            corner_tl,
            play_unit,
            folder_icon,
        })
    }
}

struct TextFormats {
    brand: IDWriteTextFormat,
    heading: IDWriteTextFormat,
    drawer_title: IDWriteTextFormat,
    card_section: IDWriteTextFormat,
    nav_label: IDWriteTextFormat,
    body: IDWriteTextFormat,
    body_center: IDWriteTextFormat,
    body_semibold: IDWriteTextFormat,
    body_semibold_center: IDWriteTextFormat,
    small: IDWriteTextFormat,
    small_center: IDWriteTextFormat,
    small_right: IDWriteTextFormat,
    caption: IDWriteTextFormat,
    caption_center: IDWriteTextFormat,
    badge_center: IDWriteTextFormat,
    card_title_sm: IDWriteTextFormat,
    card_title_md: IDWriteTextFormat,
    card_title_lg: IDWriteTextFormat,
    watermark: IDWriteTextFormat,
    watermark_lg: IDWriteTextFormat,
    empty_title: IDWriteTextFormat,
}

impl TextFormats {
    unsafe fn new(dwrite: &IDWriteFactory) -> Result<Self> {
        let lead = DWRITE_TEXT_ALIGNMENT_LEADING;
        let center = DWRITE_TEXT_ALIGNMENT_CENTER;
        let trail = DWRITE_TEXT_ALIGNMENT_TRAILING;
        let mid = DWRITE_PARAGRAPH_ALIGNMENT_CENTER;

        Ok(Self {
            brand: create_format(dwrite, 13.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, lead, mid)?,
            heading: create_format(dwrite, 20.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, lead, mid)?,
            drawer_title: create_format(dwrite, 19.5, DWRITE_FONT_WEIGHT_BOLD, lead, mid)?,
            card_section: create_format(dwrite, 14.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, lead, mid)?,
            nav_label: create_format(dwrite, 11.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, lead, mid)?,
            body: create_format(dwrite, 13.0, DWRITE_FONT_WEIGHT_NORMAL, lead, mid)?,
            body_center: create_format(dwrite, 13.0, DWRITE_FONT_WEIGHT_NORMAL, center, mid)?,
            body_semibold: create_format(dwrite, 13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, lead, mid)?,
            body_semibold_center: create_format(
                dwrite,
                13.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                center,
                mid,
            )?,
            small: create_format(dwrite, 12.0, DWRITE_FONT_WEIGHT_NORMAL, lead, mid)?,
            small_center: create_format(dwrite, 12.0, DWRITE_FONT_WEIGHT_MEDIUM, center, mid)?,
            small_right: create_format(dwrite, 11.5, DWRITE_FONT_WEIGHT_NORMAL, trail, mid)?,
            caption: create_format(dwrite, 11.0, DWRITE_FONT_WEIGHT_NORMAL, lead, mid)?,
            caption_center: create_format(dwrite, 11.0, DWRITE_FONT_WEIGHT_NORMAL, center, mid)?,
            badge_center: create_format(dwrite, 10.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, center, mid)?,
            card_title_sm: create_format(
                dwrite,
                CardSize::Small.title_font_size(),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                lead,
                mid,
            )?,
            card_title_md: create_format(
                dwrite,
                CardSize::Medium.title_font_size(),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                lead,
                mid,
            )?,
            card_title_lg: create_format(
                dwrite,
                CardSize::Large.title_font_size(),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                lead,
                mid,
            )?,
            watermark: create_format(dwrite, 40.0, DWRITE_FONT_WEIGHT_BOLD, center, mid)?,
            watermark_lg: create_format(dwrite, 64.0, DWRITE_FONT_WEIGHT_BOLD, center, mid)?,
            empty_title: create_format(dwrite, 15.0, DWRITE_FONT_WEIGHT_MEDIUM, center, mid)?,
        })
    }

    fn card_title(&self, size: CardSize) -> &IDWriteTextFormat {
        match size {
            CardSize::Small => &self.card_title_sm,
            CardSize::Medium => &self.card_title_md,
            CardSize::Large => &self.card_title_lg,
        }
    }
}

unsafe fn create_format(
    dwrite: &IDWriteFactory,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    align: DWRITE_TEXT_ALIGNMENT,
    valign: DWRITE_PARAGRAPH_ALIGNMENT,
) -> Result<IDWriteTextFormat> {
    let family = util::to_wide(theme::FONT_FAMILY);
    let fmt = dwrite.CreateTextFormat(
        PCWSTR(family.as_ptr()),
        None,
        weight,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        size,
        w!("zh-CN"),
    )?;
    fmt.SetTextAlignment(align)?;
    fmt.SetParagraphAlignment(valign)?;
    fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
    let sign = dwrite.CreateEllipsisTrimmingSign(&fmt)?;
    let trimming = DWRITE_TRIMMING {
        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
        delimiter: 0,
        delimiterCount: 0,
    };
    fmt.SetTrimming(&trimming, &sign)?;
    Ok(fmt)
}

struct TargetResources {
    rt: ID2D1HwndRenderTarget,
    brush: ID2D1SolidColorBrush,
    sidebar_grad: ID2D1LinearGradientBrush,
    accent_grad: ID2D1LinearGradientBrush,
    cover_fade: ID2D1LinearGradientBrush,
    drawer_fade: ID2D1LinearGradientBrush,
    drawer_shadow: ID2D1LinearGradientBrush,
    wide_buf: RefCell<Vec<u16>>,
}

impl TargetResources {
    unsafe fn create(factory: &ID2D1Factory, hwnd: HWND, w_px: u32, h_px: u32, dpi: u32) -> Result<Self> {
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_UNKNOWN,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: dpi as f32,
            dpiY: dpi as f32,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U {
                width: w_px.max(1),
                height: h_px.max(1),
            },
            // 帧步调统一由消息循环配合 DwmFlush 控制，避免悬停/缩放时双重垂直同步掉帧
            presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
        };
        let rt = factory.CreateHwndRenderTarget(&rt_props, &hwnd_props)?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);

        let brush = rt.CreateSolidColorBrush(&theme::TEXT, None)?;

        let sidebar_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: theme::SIDEBAR_TOP,
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: theme::SIDEBAR_BOTTOM,
            },
        ];
        let sidebar_grad = make_linear_gradient(&rt, &sidebar_stops)?;

        let accent_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: theme::ACCENT,
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: theme::ACCENT_END,
            },
        ];
        let accent_grad = make_linear_gradient(&rt, &accent_stops)?;

        let cover_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: theme::rgba(0x05, 0x09, 0x0F, 0.0),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: theme::rgba(0x05, 0x09, 0x0F, 0.48),
            },
        ];
        let cover_fade = make_linear_gradient(&rt, &cover_stops)?;

        let drawer_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: theme::rgba(0x05, 0x09, 0x0F, 0.18),
            },
            D2D1_GRADIENT_STOP {
                position: 0.58,
                color: theme::rgba(0x0A, 0x12, 0x20, 0.72),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: theme::DRAWER_BG,
            },
        ];
        let drawer_fade = make_linear_gradient(&rt, &drawer_stops)?;

        let shadow_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: theme::rgba(0x00, 0x00, 0x00, 0.0),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: theme::rgba(0x00, 0x00, 0x00, 0.45),
            },
        ];
        let drawer_shadow = make_linear_gradient(&rt, &shadow_stops)?;

        Ok(Self {
            rt,
            brush,
            sidebar_grad,
            accent_grad,
            cover_fade,
            drawer_fade,
            drawer_shadow,
            wide_buf: RefCell::new(Vec::with_capacity(128)),
        })
    }

    #[inline]
    unsafe fn set_color(&self, color: D2D1_COLOR_F) {
        self.brush.SetColor(&color);
    }

    unsafe fn draw_text(&self, text: &str, fmt: &IDWriteTextFormat, bounds: D2D_RECT_F, color: D2D1_COLOR_F) {
        if text.is_empty() || bounds.right <= bounds.left || bounds.bottom <= bounds.top {
            return;
        }
        let mut buf = self.wide_buf.borrow_mut();
        buf.clear();
        buf.extend(OsStr::new(text).encode_wide());
        self.set_color(color);
        self.rt.DrawText(
            &buf,
            fmt,
            &bounds,
            &self.brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

unsafe fn make_linear_gradient(
    rt: &ID2D1HwndRenderTarget,
    stops: &[D2D1_GRADIENT_STOP],
) -> Result<ID2D1LinearGradientBrush> {
    let collection = rt.CreateGradientStopCollection(stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
    let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
        startPoint: pt(0.0, 0.0),
        endPoint: pt(0.0, 1.0),
    };
    rt.CreateLinearGradientBrush(&props, None, &collection)
}

struct CachedBitmap {
    revision: u32,
    bitmap: ID2D1Bitmap,
    last_used: u64,
}

struct BitmapCache {
    entries: HashMap<String, CachedBitmap>,
    failed: HashSet<(String, u32)>,
    tick: u64,
    capacity: usize,
}

impl BitmapCache {
    fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::with_capacity(capacity.min(64)),
            failed: HashSet::new(),
            tick: 0,
            capacity,
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.failed.clear();
    }

    fn invalidate(&mut self, path: &str) {
        let key = path_map_key(path);
        self.entries.remove(&key);
        self.failed.retain(|(k, _)| k != &key);
    }

    fn get_or_request(&mut self, path: &str, revision: u32, workers: &WorkerHub) -> Option<ID2D1Bitmap> {
        let key = path_map_key(path);
        self.tick = self.tick.wrapping_add(1);
        let now = self.tick;

        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_used = now;
            if entry.revision == revision {
                return Some(entry.bitmap.clone());
            }
            let stale = entry.bitmap.clone();
            if !self.failed.contains(&(key, revision)) {
                workers.request_cover_bytes(path, revision);
            }
            return Some(stale);
        }

        if !self.failed.contains(&(key, revision)) {
            workers.request_cover_bytes(path, revision);
        }
        None
    }

    unsafe fn upload_bytes(
        &mut self,
        wic: &IWICImagingFactory,
        rt: &ID2D1HwndRenderTarget,
        path: &str,
        revision: u32,
        bytes: Option<&[u8]>,
        max_width: u32,
    ) -> bool {
        let key = path_map_key(path);
        let Some(raw) = bytes.filter(|b| !b.is_empty()) else {
            self.failed.insert((key, revision));
            return false;
        };

        let Ok(bitmap) = decode_wic_bitmap(wic, rt, raw, max_width) else {
            self.failed.insert((key, revision));
            return false;
        };

        self.failed.retain(|(k, _)| k != &key);
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(
            key,
            CachedBitmap {
                revision,
                bitmap,
                last_used: self.tick,
            },
        );

        while self.entries.len() > self.capacity {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    self.entries.remove(&k);
                }
                None => break,
            }
        }
        true
    }
}

unsafe fn decode_wic_bitmap(
    wic: &IWICImagingFactory,
    rt: &ID2D1HwndRenderTarget,
    bytes: &[u8],
    max_width: u32,
) -> Result<ID2D1Bitmap> {
    let stream = wic.CreateStream()?;
    stream.InitializeFromMemory(bytes)?;
    let decoder = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)?;
    let frame = decoder.GetFrame(0)?;
    let mut w = 0u32;
    let mut h = 0u32;
    frame.GetSize(&mut w, &mut h)?;

    let source: IWICBitmapSource = if max_width > 0 && w > max_width && h > 0 {
        let target_h = ((h as u64) * (max_width as u64) / (w as u64)).max(1) as u32;
        let scaler = wic.CreateBitmapScaler()?;
        scaler.Initialize(&frame, max_width, target_h, WICBitmapInterpolationModeFant)?;
        scaler.cast()?
    } else {
        frame.cast()?
    };

    let converter = wic.CreateFormatConverter()?;
    converter.Initialize(
        &source,
        &GUID_WICPixelFormat32bppPBGRA,
        WICBitmapDitherTypeNone,
        None,
        0.0,
        WICBitmapPaletteTypeMedianCut,
    )?;
    rt.CreateBitmapFromWicBitmap(&converter, None)
}

pub struct Renderer {
    hwnd: HWND,
    dpi: u32,
    width_px: u32,
    height_px: u32,
    d2d: ID2D1Factory,
    wic: IWICImagingFactory,
    round_stroke: ID2D1StrokeStyle,
    geom: CachedGeometries,
    formats: TextFormats,
    target: Option<TargetResources>,
    bitmaps: BitmapCache,
}

impl Renderer {
    pub unsafe fn new(hwnd: HWND, width_px: u32, height_px: u32, dpi: u32) -> Result<Self> {
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            miterLimit: 4.0,
            dashStyle: D2D1_DASH_STYLE_SOLID,
            dashOffset: 0.0,
        };
        let round_stroke = d2d.CreateStrokeStyle(&stroke_props, None)?;
        let geom = CachedGeometries::new(&d2d)?;
        let formats = TextFormats::new(&dwrite)?;

        let mut renderer = Self {
            hwnd,
            dpi: dpi.max(96),
            width_px: width_px.max(1),
            height_px: height_px.max(1),
            d2d,
            wic,
            round_stroke,
            geom,
            formats,
            target: None,
            bitmaps: BitmapCache::new(BITMAP_CACHE_CAPACITY),
        };
        renderer.ensure_target()?;
        Ok(renderer)
    }

    unsafe fn ensure_target(&mut self) -> Result<()> {
        if self.target.is_none() {
            let res = TargetResources::create(
                &self.d2d,
                self.hwnd,
                self.width_px,
                self.height_px,
                self.dpi,
            )?;
            self.target = Some(res);
        }
        Ok(())
    }

    pub unsafe fn discard_target(&mut self) {
        self.bitmaps.clear();
        self.target = None;
    }

    pub unsafe fn resize(&mut self, width_px: u32, height_px: u32) {
        self.width_px = width_px.max(1);
        self.height_px = height_px.max(1);
        if let Some(ref res) = self.target {
            let size = D2D_SIZE_U {
                width: self.width_px,
                height: self.height_px,
            };
            if res.rt.Resize(&size).is_err() {
                self.discard_target();
            }
        }
    }

    pub unsafe fn set_dpi(&mut self, dpi: u32) {
        self.dpi = dpi.max(96);
        if let Some(ref res) = self.target {
            res.rt.SetDpi(self.dpi as f32, self.dpi as f32);
        }
    }

    pub fn invalidate_cover(&mut self, path: &str) {
        self.bitmaps.invalidate(path);
    }

    pub fn clear_covers(&mut self) {
        self.bitmaps.clear();
    }

    pub unsafe fn upload_cover_bytes(
        &mut self,
        path: &str,
        revision: u32,
        bytes: Option<&[u8]>,
        max_width: u32,
    ) -> bool {
        if self.ensure_target().is_err() {
            return false;
        }
        let Some(ref res) = self.target else {
            return false;
        };
        self.bitmaps
            .upload_bytes(&self.wic, &res.rt, path, revision, bytes, max_width)
    }

    pub unsafe fn render(&mut self, state: &AppState, layout: &Layout, workers: &WorkerHub) {
        if self.ensure_target().is_err() {
            return;
        }
        let Some(ref res) = self.target else {
            return;
        };

        let ctx = DrawCtx {
            d2d: &self.d2d,
            stroke: &self.round_stroke,
            geom: &self.geom,
            fmt: &self.formats,
            res,
        };

        res.rt.BeginDraw();
        res.rt.SetTransform(&Matrix3x2::identity());
        res.rt.Clear(Some(&theme::BG));

        ctx.draw_content(state, layout, &mut self.bitmaps, workers);
        ctx.draw_statusbar(state, layout);
        if let Some(ref drawer) = layout.drawer {
            if let Some(card) = state.selected_card() {
                ctx.draw_drawer(state, drawer, card, &mut self.bitmaps, workers);
            }
        }
        ctx.draw_sidebar(state, layout);
        ctx.draw_titlebar(state, layout);

        if !state.maximized {
            res.set_color(theme::BORDER);
            let outer = rect(0.5, 0.5, layout.width - 0.5, layout.height - 0.5);
            res.rt.DrawRectangle(&outer, &res.brush, 1.0, None);
        }

        if let Err(err) = res.rt.EndDraw(None, None) {
            if err.code() == D2DERR_RECREATE_TARGET {
                self.discard_target();
            }
        }
    }
}

struct DrawCtx<'a> {
    d2d: &'a ID2D1Factory,
    stroke: &'a ID2D1StrokeStyle,
    geom: &'a CachedGeometries,
    fmt: &'a TextFormats,
    res: &'a TargetResources,
}

impl<'a> DrawCtx<'a> {
    unsafe fn fill_round(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F) {
        self.res.set_color(color);
        self.res.rt.FillRoundedRectangle(&rrect(r, radius), &self.res.brush);
    }

    unsafe fn stroke_round(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F, width: f32) {
        self.res.set_color(color);
        let inset = width * 0.5;
        let ir = rect(r.left + inset, r.top + inset, r.right - inset, r.bottom - inset);
        self.res.rt.DrawRoundedRectangle(
            &rrect(ir, (radius - inset).max(0.0)),
            &self.res.brush,
            width,
            None,
        );
    }

    unsafe fn fill_rect(&self, r: D2D_RECT_F, color: D2D1_COLOR_F) {
        self.res.set_color(color);
        self.res.rt.FillRectangle(&r, &self.res.brush);
    }

    unsafe fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32, color: D2D1_COLOR_F, width: f32, rounded: bool) {
        self.res.set_color(color);
        let style = if rounded { Some(self.stroke) } else { None };
        self.res.rt.DrawLine(pt(x0, y0), pt(x1, y1), &self.res.brush, width, style);
    }

    fn button_surface(&self, state: &AppState, target: HitTarget, active: bool) -> (D2D1_COLOR_F, D2D1_COLOR_F, D2D1_COLOR_F) {
        if active {
            return (theme::ACCENT_TINT, theme::ACCENT_BORDER, theme::WHITE);
        }
        if state.pressed == target {
            return (theme::SURFACE_PRESSED, theme::BORDER_STRONG, theme::TEXT);
        }
        if state.hover == target {
            return (theme::SURFACE_HOVER, theme::BORDER_STRONG, theme::TEXT);
        }
        (theme::SURFACE, theme::BORDER, theme::TEXT_DIM)
    }

    unsafe fn fill_accent_button(&self, state: &AppState, target: HitTarget, r: D2D_RECT_F, radius: f32) {
        if state.pressed == target {
            self.fill_round(r, radius, theme::ACCENT_PRESSED);
        } else if state.hover == target {
            self.fill_round(r, radius, theme::ACCENT_HOVER);
        } else {
            self.res.accent_grad.SetStartPoint(pt(r.left, r.top));
            self.res.accent_grad.SetEndPoint(pt(r.right, r.bottom));
            self.res.rt.FillRoundedRectangle(&rrect(r, radius), &self.res.accent_grad);
        }
    }

    // ─── 顶部标题栏 ───

    unsafe fn draw_titlebar(&self, state: &AppState, layout: &Layout) {
        let tb = layout.titlebar;
        self.fill_rect(tb, theme::TITLEBAR);
        self.line(tb.left, tb.bottom - 0.5, tb.right, tb.bottom - 0.5, theme::BORDER, 1.0, false);

        let icon_r = rect(16.0, 12.0, 40.0, 36.0);
        self.fill_round(icon_r, 6.0, theme::ACCENT_TINT);
        self.stroke_round(icon_r, 6.0, theme::ACCENT_BORDER, 1.0);
        self.draw_play_triangle(28.8, 24.0, 5.2, theme::ACCENT);
        self.res.draw_text(
            theme::APP_TITLE,
            &self.fmt.brand,
            rect(50.0, 0.0, layout.search_box.left - 16.0, tb.bottom),
            theme::TEXT,
        );

        let sb = layout.search_box;
        let sb_border = if state.search_focused {
            theme::BORDER_FOCUS
        } else if matches!(state.hover, HitTarget::SearchBox | HitTarget::SearchClear) {
            theme::BORDER_STRONG
        } else {
            theme::BORDER
        };
        self.fill_round(sb, 8.0, theme::INPUT_BG);
        self.stroke_round(sb, 8.0, sb_border, 1.0);
        self.draw_search_icon(sb.left + 16.0, (sb.top + sb.bottom) * 0.5, theme::TEXT_MUTED);

        if let Some(clear_r) = layout.search_clear {
            if state.hover == HitTarget::SearchClear {
                self.fill_round(clear_r, 5.0, theme::CHROME_HOVER);
            }
            let cx = (clear_r.left + clear_r.right) * 0.5;
            let cy = (clear_r.top + clear_r.bottom) * 0.5;
            let c = if state.hover == HitTarget::SearchClear {
                theme::TEXT
            } else {
                theme::TEXT_MUTED
            };
            self.draw_cross_icon(cx, cy, 4.0, c, 1.4);
        }

        self.draw_caption_button(state, layout.btn_min, HitTarget::WinMinimize, false);
        self.draw_caption_button(state, layout.btn_max, HitTarget::WinMaximize, false);
        self.draw_caption_button(state, layout.btn_close, HitTarget::WinClose, true);
    }

    unsafe fn draw_caption_button(&self, state: &AppState, r: D2D_RECT_F, target: HitTarget, is_close: bool) {
        let bg = if state.pressed == target {
            if is_close {
                Some(theme::CLOSE_PRESSED)
            } else {
                Some(theme::rgba(0xFF, 0xFF, 0xFF, 0.13))
            }
        } else if state.hover == target {
            if is_close {
                Some(theme::CLOSE_HOVER)
            } else {
                Some(theme::CHROME_HOVER)
            }
        } else {
            None
        };
        if let Some(fill) = bg {
            self.fill_rect(r, fill);
        }
        let fg = if state.hover == target || state.pressed == target {
            theme::WHITE
        } else {
            theme::TEXT_DIM
        };
        let cx = ((r.left + r.right) * 0.5).floor() + 0.5;
        let cy = ((r.top + r.bottom) * 0.5).floor() + 0.5;
        match target {
            HitTarget::WinMinimize => {
                self.line(cx - 5.0, cy, cx + 5.0, cy, fg, 1.1, false);
            }
            HitTarget::WinMaximize => {
                self.res.set_color(fg);
                if state.maximized {
                    let front = rect(cx - 5.0, cy - 3.0, cx + 3.0, cy + 5.0);
                    self.res.rt.DrawRectangle(&front, &self.res.brush, 1.1, None);
                    self.line(cx - 3.0, cy - 5.0, cx + 5.0, cy - 5.0, fg, 1.1, false);
                    self.line(cx + 5.0, cy - 5.0, cx + 5.0, cy + 3.0, fg, 1.1, false);
                } else {
                    let box_r = rect(cx - 5.0, cy - 5.0, cx + 5.0, cy + 5.0);
                    self.res.rt.DrawRectangle(&box_r, &self.res.brush, 1.1, None);
                }
            }
            HitTarget::WinClose => {
                self.draw_cross_icon(cx, cy, 4.8, fg, 1.15);
            }
            _ => {}
        }
    }

    // ─── 左侧导航栏 ───

    unsafe fn draw_sidebar(&self, state: &AppState, layout: &Layout) {
        let sb = layout.sidebar;
        self.res.sidebar_grad.SetStartPoint(pt(0.0, sb.top));
        self.res.sidebar_grad.SetEndPoint(pt(0.0, sb.bottom));
        self.res.rt.FillRectangle(&sb, &self.res.sidebar_grad);
        self.line(sb.right - 0.5, sb.top, sb.right - 0.5, sb.bottom, theme::BORDER, 1.0, false);

        let add_r = layout.add_root_btn;
        self.fill_accent_button(state, HitTarget::AddRoot, add_r, 8.0);
        let plus_cx = add_r.left + 50.0;
        let plus_cy = (add_r.top + add_r.bottom) * 0.5;
        self.line(plus_cx - 4.5, plus_cy, plus_cx + 4.5, plus_cy, theme::ACCENT_TEXT, 1.7, true);
        self.line(plus_cx, plus_cy - 4.5, plus_cx, plus_cy + 4.5, theme::ACCENT_TEXT, 1.7, true);
        self.res.draw_text(
            "添加目录",
            &self.fmt.body_semibold,
            rect(plus_cx + 10.0, add_r.top, add_r.right - 10.0, add_r.bottom),
            theme::ACCENT_TEXT,
        );

        self.res.draw_text(
            "浏览",
            &self.fmt.nav_label,
            rect(22.0, sb.top + 68.0, sb.right - 16.0, sb.top + 86.0),
            theme::TEXT_MUTED,
        );
        self.res.draw_text(
            "管理",
            &self.fmt.nav_label,
            rect(22.0, sb.top + 184.0, sb.right - 16.0, sb.top + 202.0),
            theme::TEXT_MUTED,
        );

        for (sec, r) in layout.nav_items {
            let active = state.section == sec;
            let hovered = state.hover == HitTarget::Nav(sec);
            if active {
                self.fill_round(r, 8.0, theme::ACCENT_TINT);
                let pill = rect(r.left + 2.0, r.top + 9.0, r.left + 5.0, r.bottom - 9.0);
                self.fill_round(pill, 1.5, theme::ACCENT);
            } else if hovered {
                self.fill_round(r, 8.0, theme::NAV_HOVER);
            }
            let fg = if active {
                theme::WHITE
            } else if hovered {
                theme::TEXT
            } else {
                theme::TEXT_DIM
            };
            let icx = r.left + 22.0;
            let icy = (r.top + r.bottom) * 0.5;
            self.draw_nav_icon(sec, icx, icy, fg);
            self.res.draw_text(
                sec.title(),
                if active { &self.fmt.body_semibold } else { &self.fmt.body },
                rect(r.left + 40.0, r.top, r.right - 12.0, r.bottom),
                fg,
            );
        }

        let div_y = layout.rescan_btn.top - 14.0;
        self.line(sb.left + 14.0, div_y, sb.right - 14.0, div_y, theme::BORDER, 1.0, false);

        let rs = layout.rescan_btn;
        let (rs_bg, rs_border, _) = self.button_surface(state, HitTarget::Rescan, false);
        self.fill_round(rs, 8.0, rs_bg);
        self.stroke_round(rs, 8.0, rs_border, 1.0);
        let rs_label = if state.scanning { "正在扫描…" } else { "重新扫描" };
        self.res.draw_text(rs_label, &self.fmt.small_center, rs, theme::TEXT);

        let summary = state.sidebar_footer_summary();
        self.res.draw_text(&summary, &self.fmt.caption, layout.sidebar_footer, theme::TEXT_MUTED);
    }

    // ─── 主内容区 ───

    unsafe fn draw_content(
        &self,
        state: &AppState,
        layout: &Layout,
        bitmaps: &mut BitmapCache,
        workers: &WorkerHub,
    ) {
        self.draw_toolbar(state, layout);

        self.res
            .rt
            .PushAxisAlignedClip(&layout.viewport, D2D1_ANTIALIAS_MODE_ALIASED);
        match state.section {
            NavSection::All | NavSection::Recent => {
                self.draw_library_grid(state, layout, bitmaps, workers);
            }
            NavSection::Roots => {
                self.draw_roots_page(state, layout);
            }
            NavSection::Settings => {
                self.draw_settings_page(state, layout);
            }
        }
        self.res.rt.PopAxisAlignedClip();

        if let Some(sb) = layout.main_scrollbar {
            let hovered = matches!(state.hover, HitTarget::MainScrollThumb);
            let dragging = matches!(state.scrollbar_drag, Some(ScrollbarDrag::Main { .. }));
            self.draw_scrollbar(sb, hovered, dragging);
        }
    }

    unsafe fn draw_toolbar(&self, state: &AppState, layout: &Layout) {
        let tb = layout.toolbar;
        let title_r = rect(tb.left + theme::CONTENT_PAD_X, tb.top + 8.0, tb.left + 210.0, tb.bottom - 8.0);
        self.res.draw_text(state.section.title(), &self.fmt.heading, title_r, theme::TEXT);

        if state.section.is_library() {
            let right_limit = if state.section == NavSection::All {
                layout.sort_buttons[0].1.left - 14.0
            } else {
                layout.size_buttons[0].1.left - 14.0
            };
            let count_l = tb.left + theme::CONTENT_PAD_X + 98.0;
            if right_limit > count_l + 20.0 {
                let count = state.count_summary();
                self.res.draw_text(
                    &count,
                    &self.fmt.small,
                    rect(count_l, tb.top + 11.0, right_limit, tb.bottom - 6.0),
                    theme::TEXT_MUTED,
                );
            }

            if state.section == NavSection::All {
                for (field, r) in layout.sort_buttons {
                    let active = state.config.sort_field == field;
                    let (bg, border, fg) = self.button_surface(state, HitTarget::Sort(field), active);
                    self.fill_round(r, 7.0, bg);
                    self.stroke_round(r, 7.0, border, 1.0);
                    self.res.draw_text(field.label(), &self.fmt.small_center, r, fg);
                }

                let dir_r = layout.sort_dir_btn;
                let (dbg, dbd, dfg) = self.button_surface(state, HitTarget::SortDirToggle, false);
                self.fill_round(dir_r, 7.0, dbg);
                self.stroke_round(dir_r, 7.0, dbd, 1.0);
                self.draw_sort_arrow(
                    (dir_r.left + dir_r.right) * 0.5,
                    (dir_r.top + dir_r.bottom) * 0.5,
                    state.config.sort_desc,
                    dfg,
                );

                let sep_x = layout.size_buttons[0].1.left - 12.0;
                self.line(sep_x, tb.top + 22.0, sep_x, tb.bottom - 22.0, theme::BORDER, 1.0, false);
            }

            for (sz, r) in layout.size_buttons {
                let active = state.config.card_size == sz;
                let (bg, border, fg) = self.button_surface(state, HitTarget::CardSize(sz), active);
                self.fill_round(r, 7.0, bg);
                self.stroke_round(r, 7.0, border, 1.0);
                let label = match sz {
                    CardSize::Small => "小",
                    CardSize::Medium => "中",
                    CardSize::Large => "大",
                };
                self.res.draw_text(label, &self.fmt.small_center, r, fg);
            }
        }
    }

    unsafe fn draw_library_grid(
        &self,
        state: &AppState,
        layout: &Layout,
        bitmaps: &mut BitmapCache,
        workers: &WorkerHub,
    ) {
        if state.visible_indices.is_empty() {
            self.draw_empty_state(state, layout);
            return;
        }

        let grid = &layout.grid;
        let scroll = state.main_scroll.offset;
        let card_size = state.config.card_size;
        let title_fmt = self.fmt.card_title(card_size);
        let identity = Matrix3x2::identity();

        for vis_pos in grid.visible_range.clone() {
            let Some(&card_idx) = state.visible_indices.get(vis_pos) else {
                continue;
            };
            let card = &state.cards[card_idx];
            let card_r = grid.item_rect(vis_pos, scroll);
            if card_r.bottom < layout.viewport.top - 4.0 || card_r.top > layout.viewport.bottom + 4.0 {
                continue;
            }
            let hovered = state.hover == HitTarget::Card(card_idx);
            let cover_r = rect(card_r.left, card_r.top, card_r.right, card_r.top + grid.cover_h);

            let card_bg = if hovered {
                theme::SURFACE_HOVER
            } else {
                theme::SURFACE
            };
            self.fill_round(card_r, theme::CARD_RADIUS, card_bg);

            // 使用纯硬件轴对齐裁切绘制封面，再用预构建凹角几何遮盖顶部两角（零离屏 Layer）
            self.res
                .rt
                .PushAxisAlignedClip(&cover_r, D2D1_ANTIALIAS_MODE_ALIASED);
            self.draw_cover_surface(card, cover_r, bitmaps, workers, false);

            let fade_r = rect(cover_r.left, cover_r.bottom - 28.0, cover_r.right, cover_r.bottom);
            self.res.cover_fade.SetStartPoint(pt(0.0, fade_r.top));
            self.res.cover_fade.SetEndPoint(pt(0.0, fade_r.bottom));
            self.res.rt.FillRectangle(&fade_r, &self.res.cover_fade);

            if card.cover_pending {
                self.fill_rect(cover_r, theme::PENDING_OVERLAY);
                let cx = (cover_r.left + cover_r.right) * 0.5;
                let cy = (cover_r.top + cover_r.bottom) * 0.5 - 8.0;
                self.draw_spinner(cx, cy, 10.0, state.anim_phase, theme::ACCENT);
                self.res.draw_text(
                    "提取封面中…",
                    &self.fmt.caption_center,
                    rect(cover_r.left + 8.0, cy + 15.0, cover_r.right - 8.0, cy + 33.0),
                    theme::TEXT_DIM,
                );
            }
            self.res.rt.PopAxisAlignedClip();

            // 遮盖顶部左右两角形成平滑抗锯齿圆角
            self.res.set_color(theme::BG);
            let m_tl = mat_translate(card_r.left, card_r.top);
            self.res.rt.SetTransform(&m_tl);
            self.res.rt.FillGeometry(&self.geom.corner_tl, &self.res.brush, None);
            let m_tr = mat_flip_x_translate(card_r.right, card_r.top);
            self.res.rt.SetTransform(&m_tr);
            self.res.rt.FillGeometry(&self.geom.corner_tl, &self.res.brush, None);
            self.res.rt.SetTransform(&identity);

            // 右上角季/集数徽章
            if !card.series.season_label.is_empty() {
                let badge_w = estimate_badge_width(&card.series.season_label, grid.card_w - 16.0);
                let badge_r = rect(
                    cover_r.right - badge_w - 8.0,
                    cover_r.top + 8.0,
                    cover_r.right - 8.0,
                    cover_r.top + 27.0,
                );
                self.fill_round(badge_r, 5.0, theme::BADGE_BG);
                self.stroke_round(badge_r, 5.0, theme::BORDER_SUBTLE, 0.8);
                self.res
                    .draw_text(&card.series.season_label, &self.fmt.badge_center, badge_r, theme::ACCENT_SOFT);
            }

            if hovered && !card.cover_pending {
                let cx = (cover_r.left + cover_r.right) * 0.5;
                let cy = (cover_r.top + cover_r.bottom) * 0.5;
                let circle = D2D1_ELLIPSE {
                    point: pt(cx, cy),
                    radiusX: 19.0,
                    radiusY: 19.0,
                };
                self.res.set_color(theme::rgba(0x05, 0x09, 0x0F, 0.80));
                self.res.rt.FillEllipse(&circle, &self.res.brush);
                self.res.set_color(theme::rgba(0xFF, 0xFF, 0xFF, 0.53));
                self.res.rt.DrawEllipse(&circle, &self.res.brush, 1.4, None);
                self.draw_play_triangle(cx + 1.4, cy, 6.2, theme::WHITE);
            }

            // 卡片底部仅保留垂直居中标题（集数标记统一显示在右上角）
            let title_r = rect(card_r.left + 12.0, cover_r.bottom, card_r.right - 12.0, card_r.bottom);
            self.res.draw_text(&card.series.title, title_fmt, title_r, theme::TEXT);

            let border_c = if hovered {
                theme::BORDER_FOCUS
            } else {
                theme::BORDER
            };
            self.stroke_round(card_r, theme::CARD_RADIUS, border_c, 1.0);
        }
    }

    unsafe fn draw_cover_surface(
        &self,
        card: &CardEntry,
        dest: D2D_RECT_F,
        bitmaps: &mut BitmapCache,
        workers: &WorkerHub,
        large: bool,
    ) {
        self.fill_rect(dest, theme::placeholder_color(&card.series.title));

        let bmp = if card.has_cover {
            card.series
                .cover_path
                .as_deref()
                .and_then(|p| bitmaps.get_or_request(p, card.cover_revision, workers))
        } else {
            None
        };

        if let Some(bitmap) = bmp {
            let src = center_crop_src(bitmap.GetSize(), dest);
            self.res.rt.DrawBitmap(
                &bitmap,
                Some(&dest),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                Some(&src),
            );
        } else {
            let fmt = if large {
                &self.fmt.watermark_lg
            } else {
                &self.fmt.watermark
            };
            self.res.draw_text(&card.initial, fmt, dest, theme::WATERMARK_TEXT);
        }
    }

    unsafe fn draw_empty_state(&self, state: &AppState, layout: &Layout) {
        let vp = layout.viewport;
        let cx = (vp.left + vp.right) * 0.5;
        let cy = (vp.top + vp.bottom) * 0.5 - 18.0;

        let frame = rect(cx - 28.0, cy - 22.0, cx + 28.0, cy + 16.0);
        self.fill_round(frame, 7.0, theme::SURFACE);
        self.stroke_round(frame, 7.0, theme::BORDER_STRONG, 1.4);
        for dy in [-12.0f32, -2.0, 8.0] {
            self.fill_round(
                rect(frame.left + 5.0, cy + dy - 4.0, frame.left + 9.0, cy + dy + 1.0),
                1.0,
                theme::BORDER_STRONG,
            );
            self.fill_round(
                rect(frame.right - 9.0, cy + dy - 4.0, frame.right - 5.0, cy + dy + 1.0),
                1.0,
                theme::BORDER_STRONG,
            );
        }
        self.draw_play_triangle(cx + 1.5, cy - 3.0, 7.0, theme::TEXT_MUTED);

        let (title, _) = state.empty_state_copy();
        self.res.draw_text(
            title,
            &self.fmt.empty_title,
            rect(vp.left + 32.0, cy + 28.0, vp.right - 32.0, cy + 54.0),
            theme::TEXT_DIM,
        );

        if let Some(btn) = layout.empty_add_btn {
            self.fill_accent_button(state, HitTarget::AddRoot, btn, 8.0);
            self.res
                .draw_text("＋ 添加目录", &self.fmt.body_semibold_center, btn, theme::ACCENT_TEXT);
        }
    }

    // ─── 媒体目录页 ───

    unsafe fn draw_roots_page(&self, state: &AppState, layout: &Layout) {
        let vp = layout.viewport;
        if state.roots_view.is_empty() {
            self.res.draw_text(
                "暂无媒体目录",
                &self.fmt.body_center,
                rect(vp.left + 32.0, vp.top + 96.0, vp.right - 32.0, vp.top + 130.0),
                theme::TEXT_MUTED,
            );
            return;
        }

        for row in &layout.root_rows {
            if row.card.bottom < vp.top || row.card.top > vp.bottom {
                continue;
            }
            let Some(entry) = state.roots_view.get(row.index) else {
                continue;
            };
            self.fill_round(row.card, 10.0, theme::SURFACE);
            self.stroke_round(row.card, 10.0, theme::BORDER, 1.0);

            let cb_hover = state.hover == HitTarget::RootToggle(row.index);
            if entry.enabled {
                self.fill_round(
                    row.checkbox,
                    4.5,
                    if cb_hover { theme::ACCENT_HOVER } else { theme::ACCENT },
                );
                self.draw_check_icon(
                    (row.checkbox.left + row.checkbox.right) * 0.5,
                    (row.checkbox.top + row.checkbox.bottom) * 0.5,
                    4.6,
                    theme::ACCENT_TEXT,
                    1.8,
                );
            } else {
                self.fill_round(row.checkbox, 4.5, theme::INPUT_BG);
                self.stroke_round(
                    row.checkbox,
                    4.5,
                    if cb_hover { theme::BORDER_STRONG } else { theme::BORDER },
                    1.2,
                );
            }

            let text_l = row.checkbox.right + 14.0;
            let text_r = row.open_btn.left - 14.0;
            let name_color = if entry.enabled { theme::TEXT } else { theme::TEXT_MUTED };
            let status_text = if entry.exists {
                format!("{} 部作品", entry.series_count)
            } else {
                "目录不存在".to_string()
            };
            let status_color = if entry.exists { theme::TEXT_MUTED } else { theme::DANGER };
            let status_w = 88.0;
            let status_l = (text_r - status_w).max(text_l);
            let info_r = (status_l - 8.0).max(text_l);

            self.res.draw_text(
                &entry.name,
                &self.fmt.body_semibold,
                rect(text_l, row.card.top + 11.0, info_r, row.card.top + 32.0),
                name_color,
            );
            self.res.draw_text(
                &status_text,
                &self.fmt.small_right,
                rect(status_l, row.open_btn.top, text_r, row.open_btn.bottom),
                status_color,
            );
            self.res.draw_text(
                &entry.path,
                &self.fmt.caption,
                rect(text_l, row.card.top + 35.0, info_r, row.card.top + 53.0),
                theme::TEXT_DIM,
            );

            let (obg, obd, ofg) = self.button_surface(state, HitTarget::RootReveal(row.index), false);
            self.fill_round(row.open_btn, 6.0, obg);
            self.stroke_round(row.open_btn, 6.0, obd, 1.0);
            self.res.draw_text("打开", &self.fmt.small_center, row.open_btn, ofg);

            let rm_hover = state.hover == HitTarget::RootRemove(row.index);
            let rm_bg = if rm_hover { theme::DANGER_TINT } else { theme::SURFACE };
            let rm_bd = if rm_hover { theme::DANGER } else { theme::BORDER };
            let rm_fg = if rm_hover { theme::DANGER } else { theme::TEXT_DIM };
            self.fill_round(row.remove_btn, 6.0, rm_bg);
            self.stroke_round(row.remove_btn, 6.0, rm_bd, 1.0);
            self.draw_cross_icon(
                (row.remove_btn.left + row.remove_btn.right) * 0.5,
                (row.remove_btn.top + row.remove_btn.bottom) * 0.5,
                4.0,
                rm_fg,
                1.4,
            );
        }
    }

    // ─── 设置页 ───

    unsafe fn draw_settings_page(&self, state: &AppState, layout: &Layout) {
        let s = &layout.settings;

        let fc = s.ffmpeg_card;
        self.fill_round(fc, 12.0, theme::SURFACE);
        self.stroke_round(fc, 12.0, theme::BORDER, 1.0);
        self.res.draw_text(
            "封面抓取",
            &self.fmt.card_section,
            rect(fc.left + 20.0, fc.top + 16.0, fc.right - 20.0, fc.top + 38.0),
            theme::TEXT,
        );
        self.res.draw_text(
            "ffmpeg 路径",
            &self.fmt.caption,
            rect(fc.left + 20.0, fc.top + 40.0, fc.right - 20.0, fc.top + 56.0),
            theme::TEXT_DIM,
        );

        let f_border = if state.ffmpeg_focused {
            theme::BORDER_FOCUS
        } else if state.hover == HitTarget::SettingsFfmpegBox {
            theme::BORDER_STRONG
        } else {
            theme::BORDER
        };
        self.fill_round(s.ffmpeg_box, 7.0, theme::INPUT_BG);
        self.stroke_round(s.ffmpeg_box, 7.0, f_border, 1.0);

        let (bbg, bbd, bfg) = self.button_surface(state, HitTarget::SettingsBrowseFfmpeg, false);
        self.fill_round(s.browse_btn, 7.0, bbg);
        self.stroke_round(s.browse_btn, 7.0, bbd, 1.0);
        self.res.draw_text("浏览…", &self.fmt.small_center, s.browse_btn, bfg);

        let ff_status = state.ffmpeg_status_text();
        let ff_color = if state.covers.is_available() {
            theme::OK
        } else {
            theme::TEXT_MUTED
        };
        self.res.draw_text(
            &ff_status,
            &self.fmt.caption,
            rect(fc.left + 20.0, fc.top + 104.0, fc.right - 20.0, fc.top + 122.0),
            ff_color,
        );

        let div_y = fc.top + 134.0;
        self.line(fc.left + 20.0, div_y, fc.right - 20.0, div_y, theme::BORDER, 1.0, false);

        self.res.draw_text(
            "封面缓存",
            &self.fmt.body_semibold,
            rect(fc.left + 20.0, div_y + 13.0, s.clear_covers_btn.left - 12.0, div_y + 32.0),
            theme::TEXT,
        );
        self.res.draw_text(
            &state.cover_cache_info,
            &self.fmt.caption,
            rect(fc.left + 20.0, div_y + 34.0, s.clear_covers_btn.left - 12.0, div_y + 52.0),
            theme::TEXT_DIM,
        );
        let (cbg, cbd, cfg) = self.button_surface(state, HitTarget::SettingsClearCovers, false);
        self.fill_round(s.clear_covers_btn, 7.0, cbg);
        self.stroke_round(s.clear_covers_btn, 7.0, cbd, 1.0);
        self.res
            .draw_text("清空并重抓", &self.fmt.small_center, s.clear_covers_btn, cfg);

        let dc = s.data_card;
        self.fill_round(dc, 12.0, theme::SURFACE);
        self.stroke_round(dc, 12.0, theme::BORDER, 1.0);
        self.res.draw_text(
            "数据目录",
            &self.fmt.card_section,
            rect(dc.left + 20.0, dc.top + 16.0, dc.right - 20.0, dc.top + 38.0),
            theme::TEXT,
        );
        let dir_text = state.storage.data_dir().to_string_lossy();
        self.res.draw_text(
            &dir_text,
            &self.fmt.small,
            rect(dc.left + 20.0, dc.top + 42.0, dc.right - 20.0, dc.top + 62.0),
            theme::TEXT_DIM,
        );
        let (dbg, dbd, dfg) = self.button_surface(state, HitTarget::SettingsOpenDataDir, false);
        self.fill_round(s.open_data_btn, 7.0, dbg);
        self.stroke_round(s.open_data_btn, 7.0, dbd, 1.0);
        self.res
            .draw_text("打开文件夹", &self.fmt.small_center, s.open_data_btn, dfg);
    }

    // ─── 右侧详情抽屉 ───

    unsafe fn draw_drawer(
        &self,
        state: &AppState,
        d: &DrawerLayout,
        card: &CardEntry,
        bitmaps: &mut BitmapCache,
        workers: &WorkerHub,
    ) {
        self.res
            .rt
            .PushAxisAlignedClip(&d.backdrop, D2D1_ANTIALIAS_MODE_ALIASED);
        let alpha = state.drawer_progress.clamp(0.0, 1.0) * theme::SCRIM.a;
        self.fill_rect(d.backdrop, D2D1_COLOR_F { a: alpha, ..theme::SCRIM });

        let shadow_r = rect(d.panel.left - 22.0, d.panel.top, d.panel.left, d.panel.bottom);
        self.res.drawer_shadow.SetStartPoint(pt(shadow_r.left, 0.0));
        self.res.drawer_shadow.SetEndPoint(pt(shadow_r.right, 0.0));
        self.res.rt.FillRectangle(&shadow_r, &self.res.drawer_shadow);

        self.fill_rect(d.panel, theme::DRAWER_BG);
        self.line(d.panel.left + 0.5, d.panel.top, d.panel.left + 0.5, d.panel.bottom, theme::BORDER, 1.0, false);

        self.res
            .rt
            .PushAxisAlignedClip(&d.header, D2D1_ANTIALIAS_MODE_ALIASED);
        self.draw_cover_surface(card, d.header, bitmaps, workers, true);
        self.res.drawer_fade.SetStartPoint(pt(0.0, d.header.top));
        self.res.drawer_fade.SetEndPoint(pt(0.0, d.header.bottom));
        self.res.rt.FillRectangle(&d.header, &self.res.drawer_fade);

        if card.cover_pending {
            self.fill_rect(d.header, theme::PENDING_OVERLAY);
            let cx = (d.header.left + d.header.right) * 0.5;
            let cy = d.header.top + 92.0;
            self.draw_spinner(cx, cy, 12.0, state.anim_phase, theme::ACCENT);
        }
        self.res.rt.PopAxisAlignedClip();

        let close_bg = if state.hover == HitTarget::DrawerClose {
            theme::rgba(0x1E, 0x2F, 0x4C, 0.94)
        } else {
            theme::rgba(0x05, 0x09, 0x0F, 0.72)
        };
        self.fill_round(d.close_btn, 16.0, close_bg);
        self.stroke_round(d.close_btn, 16.0, theme::BORDER_SUBTLE, 1.0);
        self.draw_cross_icon(
            (d.close_btn.left + d.close_btn.right) * 0.5,
            (d.close_btn.top + d.close_btn.bottom) * 0.5,
            4.8,
            theme::TEXT,
            1.5,
        );

        if state.hover == HitTarget::DrawerTitle {
            let hl = rect(d.title_rect.left - 6.0, d.title_rect.top, d.title_rect.right + 6.0, d.title_rect.bottom);
            self.fill_round(hl, 6.0, theme::rgba(0xFF, 0xFF, 0xFF, 0.06));
        }
        self.res
            .draw_text(&card.series.title, &self.fmt.drawer_title, d.title_rect, theme::TEXT);

        let fallback_meta;
        let meta = if card.series.season_label.is_empty() {
            fallback_meta = format!("{} 集", card.series.files.len());
            fallback_meta.as_str()
        } else {
            card.series.season_label.as_str()
        };
        self.res.draw_text(
            meta,
            &self.fmt.small,
            rect(d.panel.left + 20.0, d.header.bottom - 52.0, d.panel.right - 20.0, d.header.bottom - 33.0),
            theme::ACCENT_SOFT,
        );
        self.res.draw_text(
            &card.series.folder_path,
            &self.fmt.caption,
            rect(d.panel.left + 20.0, d.header.bottom - 31.0, d.panel.right - 20.0, d.header.bottom - 12.0),
            theme::TEXT_DIM,
        );

        self.fill_accent_button(state, HitTarget::DrawerPlay, d.play_btn, 8.0);
        let p_cx = d.play_btn.left + 27.0;
        let p_cy = (d.play_btn.top + d.play_btn.bottom) * 0.5;
        self.draw_play_triangle(p_cx, p_cy, 4.6, theme::ACCENT_TEXT);
        self.res.draw_text(
            "播放",
            &self.fmt.body_semibold,
            rect(p_cx + 10.0, d.play_btn.top, d.play_btn.right - 8.0, d.play_btn.bottom),
            theme::ACCENT_TEXT,
        );

        let (rbg, rbd, rfg) = self.button_surface(state, HitTarget::DrawerRecapture, false);
        self.fill_round(d.recapture_btn, 8.0, rbg);
        self.stroke_round(d.recapture_btn, 8.0, rbd, 1.0);
        self.res.draw_text("重抓", &self.fmt.small_center, d.recapture_btn, rfg);

        let (nbg, nbd, nfg) = self.button_surface(state, HitTarget::DrawerRename, false);
        self.fill_round(d.rename_btn, 8.0, nbg);
        self.stroke_round(d.rename_btn, 8.0, nbd, 1.0);
        self.res.draw_text("重命名", &self.fmt.small_center, d.rename_btn, nfg);

        let (fbg, fbd, ffg) = self.button_surface(state, HitTarget::DrawerReveal, false);
        self.fill_round(d.reveal_btn, 8.0, fbg);
        self.stroke_round(d.reveal_btn, 8.0, fbd, 1.0);
        self.draw_folder_icon(
            (d.reveal_btn.left + d.reveal_btn.right) * 0.5,
            (d.reveal_btn.top + d.reveal_btn.bottom) * 0.5,
            ffg,
        );

        let del_hover = state.hover == HitTarget::DrawerDelete;
        let del_bg = if del_hover { theme::DANGER_TINT } else { theme::SURFACE };
        let del_bd = if del_hover { theme::DANGER } else { theme::BORDER };
        let del_fg = if del_hover { theme::DANGER_HOVER } else { theme::TEXT_DIM };
        self.fill_round(d.delete_btn, 8.0, del_bg);
        self.stroke_round(d.delete_btn, 8.0, del_bd, 1.0);
        self.draw_trash_icon(
            (d.delete_btn.left + d.delete_btn.right) * 0.5,
            (d.delete_btn.top + d.delete_btn.bottom) * 0.5,
            del_fg,
        );

        self.res
            .rt
            .PushAxisAlignedClip(&d.list_viewport, D2D1_ANTIALIAS_MODE_ALIASED);
        for ep_idx in d.visible_episodes.clone() {
            let Some(file) = card.series.files.get(ep_idx) else {
                continue;
            };
            let (row_r, watch_r) = d.episode_rects(ep_idx, state.drawer_scroll.offset);
            if row_r.bottom < d.list_viewport.top || row_r.top > d.list_viewport.bottom {
                continue;
            }
            let row_hover = state.hover == HitTarget::EpisodeRow(ep_idx);
            let watch_hover = state.hover == HitTarget::EpisodeWatch(ep_idx);
            let watched = state.is_watched(&file.full_path);

            let bg = if row_hover || watch_hover {
                theme::SURFACE_HOVER
            } else {
                theme::SURFACE
            };
            self.fill_round(row_r, 8.0, bg);
            self.stroke_round(
                row_r,
                8.0,
                if row_hover { theme::BORDER_STRONG } else { theme::BORDER },
                1.0,
            );

            let ep_label = file.season_episode_label();
            let badge_w = if ep_label.len() > 4 { 56.0 } else { 44.0 };
            let badge_r = rect(
                row_r.left + 10.0,
                row_r.top + 14.0,
                row_r.left + 10.0 + badge_w,
                row_r.bottom - 14.0,
            );
            self.fill_round(
                badge_r,
                5.0,
                if watched {
                    theme::rgba(0x4F, 0xD1, 0xA5, 0.14)
                } else {
                    theme::EP_BADGE_BG
                },
            );
            self.res.draw_text(
                &ep_label,
                &self.fmt.badge_center,
                badge_r,
                if watched { theme::OK } else { theme::ACCENT_SOFT },
            );

            let size_w = 58.0;
            let size_r = rect(
                watch_r.left - size_w - 6.0,
                row_r.top + 10.0,
                watch_r.left - 6.0,
                row_r.bottom - 10.0,
            );
            let text_l = badge_r.right + 10.0;
            let text_r = (size_r.left - 6.0).max(text_l);
            let display_name = card
                .cached_display_names
                .get(ep_idx)
                .map(String::as_str)
                .unwrap_or(&file.file_name);

            self.res.draw_text(
                display_name,
                &self.fmt.small,
                rect(text_l, row_r.top + 8.0, text_r, row_r.top + 28.0),
                if watched { theme::TEXT_DIM } else { theme::TEXT },
            );
            self.res.draw_text(
                &file.file_name,
                &self.fmt.caption,
                rect(text_l, row_r.top + 28.0, text_r, row_r.bottom - 7.0),
                theme::TEXT_MUTED,
            );
            self.res
                .draw_text(&file.size_text(), &self.fmt.small_right, size_r, theme::TEXT_MUTED);

            let wcx = (watch_r.left + watch_r.right) * 0.5;
            let wcy = (watch_r.top + watch_r.bottom) * 0.5;
            let circle = D2D1_ELLIPSE {
                point: pt(wcx, wcy),
                radiusX: 10.0,
                radiusY: 10.0,
            };
            if watched {
                self.res.set_color(theme::rgba(0x4F, 0xD1, 0xA5, 0.20));
                self.res.rt.FillEllipse(&circle, &self.res.brush);
                self.res.set_color(theme::OK);
                self.res.rt.DrawEllipse(&circle, &self.res.brush, 1.3, None);
                self.draw_check_icon(wcx, wcy, 4.3, theme::OK, 1.6);
            } else {
                if watch_hover {
                    self.res.set_color(theme::NAV_HOVER);
                    self.res.rt.FillEllipse(&circle, &self.res.brush);
                }
                self.res
                    .set_color(if watch_hover { theme::TEXT_DIM } else { theme::BORDER_STRONG });
                self.res.rt.DrawEllipse(&circle, &self.res.brush, 1.2, None);
                if watch_hover {
                    self.draw_check_icon(wcx, wcy, 4.0, theme::TEXT_DIM, 1.3);
                }
            }
        }
        self.res.rt.PopAxisAlignedClip();

        if let Some(sb) = d.scrollbar {
            let hovered = matches!(state.hover, HitTarget::DrawerScrollThumb);
            let dragging = matches!(state.scrollbar_drag, Some(ScrollbarDrag::Drawer { .. }));
            self.draw_scrollbar(sb, hovered, dragging);
        }
        self.res.rt.PopAxisAlignedClip();
    }

    // ─── 底部状态栏 ───

    unsafe fn draw_statusbar(&self, state: &AppState, layout: &Layout) {
        let sb = layout.statusbar;
        self.fill_rect(sb, theme::STATUS_BG);
        self.line(sb.left, sb.top + 0.5, sb.right, sb.top + 0.5, theme::BORDER, 1.0, false);

        let bar_w = 152.0;
        let text_r = if state.busy.is_busy() {
            sb.right - bar_w - 34.0
        } else {
            sb.right - 20.0
        };
        self.res.draw_text(
            &state.status_text,
            &self.fmt.caption,
            rect(sb.left + 20.0, sb.top, text_r.max(sb.left + 40.0), sb.bottom),
            theme::TEXT_DIM,
        );

        match state.busy {
            BusyState::Idle => {}
            BusyState::Determinate(ratio) => {
                let track = rect(sb.right - bar_w - 20.0, sb.top + 14.5, sb.right - 20.0, sb.top + 19.5);
                self.fill_round(track, 2.5, theme::SURFACE_HOVER);
                let fill_w = (bar_w * ratio.clamp(0.0, 1.0)).max(4.0);
                let fill = rect(track.left, track.top, (track.left + fill_w).min(track.right), track.bottom);
                self.fill_round(fill, 2.5, theme::ACCENT);
            }
            BusyState::Indeterminate => {
                let track = rect(sb.right - bar_w - 20.0, sb.top + 14.5, sb.right - 20.0, sb.top + 19.5);
                self.fill_round(track, 2.5, theme::SURFACE_HOVER);
                self.res
                    .rt
                    .PushAxisAlignedClip(&track, D2D1_ANTIALIAS_MODE_ALIASED);
                let seg_w = bar_w * 0.34;
                let t = (state.anim_phase * 0.36).fract();
                let x = track.left - seg_w + (bar_w + seg_w) * t;
                self.fill_round(rect(x, track.top, x + seg_w, track.bottom), 2.5, theme::ACCENT);
                self.res.rt.PopAxisAlignedClip();
            }
        }
    }

    unsafe fn draw_scrollbar(&self, sb: ScrollbarLayout, hovered: bool, dragging: bool) {
        let color = if dragging {
            theme::SCROLL_THUMB_DRAG
        } else if hovered {
            theme::SCROLL_THUMB_HOVER
        } else {
            theme::SCROLL_THUMB
        };
        let radius = (sb.thumb.right - sb.thumb.left) * 0.5;
        self.fill_round(sb.thumb, radius, color);
    }

    // ─── 矢量图标 ───

    unsafe fn draw_play_triangle(&self, cx: f32, cy: f32, r: f32, color: D2D1_COLOR_F) {
        let m = mat_scale_translate(r, cx, cy);
        self.res.rt.SetTransform(&m);
        self.res.set_color(color);
        self.res.rt.FillGeometry(&self.geom.play_unit, &self.res.brush, None);
        self.res.rt.SetTransform(&Matrix3x2::identity());
    }

    unsafe fn draw_sort_arrow(&self, cx: f32, cy: f32, desc: bool, color: D2D1_COLOR_F) {
        self.line(cx, cy - 4.8, cx, cy + 4.8, color, 1.4, true);
        if desc {
            self.line(cx - 3.3, cy + 1.5, cx, cy + 4.8, color, 1.4, true);
            self.line(cx + 3.3, cy + 1.5, cx, cy + 4.8, color, 1.4, true);
        } else {
            self.line(cx - 3.3, cy - 1.5, cx, cy - 4.8, color, 1.4, true);
            self.line(cx + 3.3, cy - 1.5, cx, cy - 4.8, color, 1.4, true);
        }
    }

    unsafe fn draw_search_icon(&self, cx: f32, cy: f32, color: D2D1_COLOR_F) {
        self.res.set_color(color);
        let lens = D2D1_ELLIPSE {
            point: pt(cx - 1.5, cy - 1.5),
            radiusX: 4.8,
            radiusY: 4.8,
        };
        self.res.rt.DrawEllipse(&lens, &self.res.brush, 1.4, None);
        self.line(cx + 2.0, cy + 2.0, cx + 5.6, cy + 5.6, color, 1.5, true);
    }

    unsafe fn draw_cross_icon(&self, cx: f32, cy: f32, half: f32, color: D2D1_COLOR_F, width: f32) {
        self.line(cx - half, cy - half, cx + half, cy + half, color, width, true);
        self.line(cx + half, cy - half, cx - half, cy + half, color, width, true);
    }

    unsafe fn draw_check_icon(&self, cx: f32, cy: f32, r: f32, color: D2D1_COLOR_F, width: f32) {
        self.line(cx - r * 0.85, cy + r * 0.05, cx - r * 0.2, cy + r * 0.72, color, width, true);
        self.line(cx - r * 0.2, cy + r * 0.72, cx + r * 0.92, cy - r * 0.68, color, width, true);
    }

    unsafe fn draw_nav_icon(&self, sec: NavSection, cx: f32, cy: f32, color: D2D1_COLOR_F) {
        self.res.set_color(color);
        match sec {
            NavSection::All => {
                let s = 4.6;
                let g = 1.6;
                for (dx, dy) in [
                    (-s - g * 0.5, -s - g * 0.5),
                    (g * 0.5, -s - g * 0.5),
                    (-s - g * 0.5, g * 0.5),
                    (g * 0.5, g * 0.5),
                ] {
                    let cell = rrect(rect(cx + dx, cy + dy, cx + dx + s, cy + dy + s), 1.2);
                    self.res.rt.DrawRoundedRectangle(&cell, &self.res.brush, 1.3, None);
                }
            }
            NavSection::Recent => {
                let c = D2D1_ELLIPSE {
                    point: pt(cx, cy),
                    radiusX: 6.2,
                    radiusY: 6.2,
                };
                self.res.rt.DrawEllipse(&c, &self.res.brush, 1.35, None);
                self.line(cx, cy - 3.6, cx, cy, color, 1.35, true);
                self.line(cx, cy, cx + 2.8, cy + 1.8, color, 1.35, true);
            }
            NavSection::Roots => {
                self.draw_folder_icon(cx, cy, color);
            }
            NavSection::Settings => {
                let outer = D2D1_ELLIPSE {
                    point: pt(cx, cy),
                    radiusX: 4.9,
                    radiusY: 4.9,
                };
                let inner = D2D1_ELLIPSE {
                    point: pt(cx, cy),
                    radiusX: 2.0,
                    radiusY: 2.0,
                };
                self.res.rt.DrawEllipse(&outer, &self.res.brush, 1.3, None);
                self.res.rt.DrawEllipse(&inner, &self.res.brush, 1.2, None);
                for i in 0..6 {
                    let angle = (i as f32) * std::f32::consts::TAU / 6.0;
                    let (sin_a, cos_a) = angle.sin_cos();
                    self.line(
                        cx + cos_a * 4.9,
                        cy + sin_a * 4.9,
                        cx + cos_a * 6.9,
                        cy + sin_a * 6.9,
                        color,
                        1.4,
                        true,
                    );
                }
            }
        }
    }

    unsafe fn draw_folder_icon(&self, cx: f32, cy: f32, color: D2D1_COLOR_F) {
        let m = mat_translate(cx, cy);
        self.res.rt.SetTransform(&m);
        self.res.set_color(color);
        self.res
            .rt
            .DrawGeometry(&self.geom.folder_icon, &self.res.brush, 1.35, Some(self.stroke));
        self.res.rt.SetTransform(&Matrix3x2::identity());
    }

    unsafe fn draw_trash_icon(&self, cx: f32, cy: f32, color: D2D1_COLOR_F) {
        self.line(cx - 5.8, cy - 3.6, cx + 5.8, cy - 3.6, color, 1.35, true);
        self.line(cx - 2.4, cy - 5.8, cx + 2.4, cy - 5.8, color, 1.35, true);
        let body = rrect(rect(cx - 4.4, cy - 3.6, cx + 4.4, cy + 5.8), 1.2);
        self.res.set_color(color);
        self.res.rt.DrawRoundedRectangle(&body, &self.res.brush, 1.3, None);
        self.line(cx - 1.6, cy - 0.8, cx - 1.6, cy + 3.2, color, 1.15, true);
        self.line(cx + 1.6, cy - 0.8, cx + 1.6, cy + 3.2, color, 1.15, true);
    }

    unsafe fn draw_spinner(&self, cx: f32, cy: f32, radius: f32, phase: f32, color: D2D1_COLOR_F) {
        let track = D2D1_ELLIPSE {
            point: pt(cx, cy),
            radiusX: radius,
            radiusY: radius,
        };
        self.res.set_color(theme::rgba(0xFF, 0xFF, 0xFF, 0.14));
        self.res.rt.DrawEllipse(&track, &self.res.brush, 2.1, None);

        let sweep = std::f32::consts::PI * 0.72;
        let start = phase;
        let end = phase + sweep;
        let p0 = pt(cx + start.cos() * radius, cy + start.sin() * radius);
        let p1 = pt(cx + end.cos() * radius, cy + end.sin() * radius);

        let Ok(path) = self.d2d.CreatePathGeometry() else {
            return;
        };
        let Ok(sink) = path.Open() else {
            return;
        };
        sink.BeginFigure(p0, D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: p1,
            size: D2D_SIZE_F {
                width: radius,
                height: radius,
            },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: if sweep > std::f32::consts::PI {
                D2D1_ARC_SIZE_LARGE
            } else {
                D2D1_ARC_SIZE_SMALL
            },
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        if sink.Close().is_ok() {
            self.res.set_color(color);
            self.res
                .rt
                .DrawGeometry(&path, &self.res.brush, 2.2, Some(self.stroke));
        }
    }
}

fn estimate_badge_width(text: &str, max_w: f32) -> f32 {
    let mut w = 16.0f32;
    for ch in text.chars() {
        w += if ch.is_ascii() { 6.6 } else { 11.0 };
    }
    w.clamp(40.0, max_w.max(40.0))
}

fn center_crop_src(src_size: D2D_SIZE_F, dest: D2D_RECT_F) -> D2D_RECT_F {
    let sw = src_size.width.max(1.0);
    let sh = src_size.height.max(1.0);
    let dw = (dest.right - dest.left).max(1.0);
    let dh = (dest.bottom - dest.top).max(1.0);
    let src_ratio = sw / sh;
    let dst_ratio = dw / dh;

    if src_ratio > dst_ratio {
        let crop_w = sh * dst_ratio;
        let x = (sw - crop_w) * 0.5;
        rect(x, 0.0, x + crop_w, sh)
    } else {
        let crop_h = sw / dst_ratio;
        let y = (sh - crop_h) * 0.5;
        rect(0.0, y, sw, y + crop_h)
    }
}
