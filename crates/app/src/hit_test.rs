//! 统一布局计算与命中测试（全部采用逻辑 DIP 坐标），确保渲染与交互区域完全一致。

use std::ops::Range;

use videomanager_core::models::{CardSize, SortField};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;

use crate::state::{AppState, NavSection};
use crate::theme;

#[inline]
pub fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

#[inline]
pub fn contains(r: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// 所有可交互区域的逻辑标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HitTarget {
    #[default]
    None,
    CaptionDrag,
    WinMinimize,
    WinMaximize,
    WinClose,
    SearchBox,
    SearchClear,
    AddRoot,
    Nav(NavSection),
    Rescan,
    Sort(SortField),
    SortDirToggle,
    CardSize(CardSize),
    Card(usize), // 指向 `state.cards` 的索引
    MainScrollThumb,
    MainScrollTrack,
    RootToggle(usize),
    RootReveal(usize),
    RootRemove(usize),
    SettingsFfmpegBox,
    SettingsBrowseFfmpeg,
    SettingsClearCovers,
    SettingsOpenDataDir,
    DrawerBackdrop,
    DrawerPanel,
    DrawerClose,
    DrawerTitle,
    DrawerPlay,
    DrawerRecapture,
    DrawerRename,
    DrawerReveal,
    DrawerDelete,
    EpisodeRow(usize),
    EpisodeWatch(usize),
    DrawerScrollThumb,
    DrawerScrollTrack,
}

impl HitTarget {
    pub fn uses_hand_cursor(self) -> bool {
        matches!(
            self,
            HitTarget::WinMinimize
                | HitTarget::WinMaximize
                | HitTarget::WinClose
                | HitTarget::SearchClear
                | HitTarget::AddRoot
                | HitTarget::Nav(_)
                | HitTarget::Rescan
                | HitTarget::Sort(_)
                | HitTarget::SortDirToggle
                | HitTarget::CardSize(_)
                | HitTarget::Card(_)
                | HitTarget::RootToggle(_)
                | HitTarget::RootReveal(_)
                | HitTarget::RootRemove(_)
                | HitTarget::SettingsBrowseFfmpeg
                | HitTarget::SettingsClearCovers
                | HitTarget::SettingsOpenDataDir
                | HitTarget::DrawerClose
                | HitTarget::DrawerTitle
                | HitTarget::DrawerPlay
                | HitTarget::DrawerRecapture
                | HitTarget::DrawerRename
                | HitTarget::DrawerReveal
                | HitTarget::DrawerDelete
                | HitTarget::EpisodeRow(_)
                | HitTarget::EpisodeWatch(_)
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ScrollbarLayout {
    pub track: D2D_RECT_F,
    pub thumb: D2D_RECT_F,
    pub content_height: f32,
    pub viewport_height: f32,
}

impl ScrollbarLayout {
    pub fn compute(track: D2D_RECT_F, content_height: f32, offset: f32) -> Option<Self> {
        let viewport_height = track.bottom - track.top;
        if !(viewport_height > 1.0) || !(content_height > viewport_height + 1.0) {
            return None;
        }
        let max_scroll = content_height - viewport_height;
        let min_thumb = 32.0f32.min(viewport_height);
        let thumb_h =
            (viewport_height * (viewport_height / content_height)).clamp(min_thumb, viewport_height);
        let travel = (viewport_height - thumb_h).max(1.0);
        let ratio = (offset / max_scroll).clamp(0.0, 1.0);
        let top = track.top + travel * ratio;
        Some(Self {
            track,
            thumb: rect(track.left + 2.0, top, track.right - 2.0, top + thumb_h),
            content_height,
            viewport_height,
        })
    }

    pub fn offset_for_thumb_top(&self, thumb_top: f32) -> f32 {
        let thumb_h = self.thumb.bottom - self.thumb.top;
        let travel = (self.viewport_height - thumb_h).max(1.0);
        let max_scroll = (self.content_height - self.viewport_height).max(0.0);
        let ratio = ((thumb_top - self.track.top) / travel).clamp(0.0, 1.0);
        ratio * max_scroll
    }
}

#[derive(Debug, Clone)]
pub struct GridMetrics {
    pub origin_x: f32,
    pub origin_y: f32,
    pub columns: usize,
    pub card_w: f32,
    pub cover_h: f32,
    pub card_h: f32,
    pub step_x: f32,
    pub step_y: f32,
    pub total_height: f32,
    pub visible_range: Range<usize>,
}

impl GridMetrics {
    pub fn item_rect(&self, visible_pos: usize, scroll_offset: f32) -> D2D_RECT_F {
        let row = visible_pos / self.columns;
        let col = visible_pos % self.columns;
        let x = self.origin_x + (col as f32) * self.step_x;
        let y = self.origin_y + (row as f32) * self.step_y - scroll_offset;
        rect(x, y, x + self.card_w, y + self.card_h)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RootRowLayout {
    pub index: usize,
    pub card: D2D_RECT_F,
    pub checkbox: D2D_RECT_F,
    pub open_btn: D2D_RECT_F,
    pub remove_btn: D2D_RECT_F,
}

#[derive(Debug, Clone, Copy)]
pub struct SettingsLayout {
    pub ffmpeg_card: D2D_RECT_F,
    pub ffmpeg_box: D2D_RECT_F,
    pub ffmpeg_edit: D2D_RECT_F,
    pub browse_btn: D2D_RECT_F,
    pub clear_covers_btn: D2D_RECT_F,
    pub data_card: D2D_RECT_F,
    pub open_data_btn: D2D_RECT_F,
    pub total_height: f32,
}

#[derive(Debug, Clone)]
pub struct DrawerLayout {
    pub backdrop: D2D_RECT_F,
    pub panel: D2D_RECT_F,
    pub header: D2D_RECT_F,
    pub close_btn: D2D_RECT_F,
    pub title_rect: D2D_RECT_F,
    pub play_btn: D2D_RECT_F,
    pub recapture_btn: D2D_RECT_F,
    pub rename_btn: D2D_RECT_F,
    pub reveal_btn: D2D_RECT_F,
    pub delete_btn: D2D_RECT_F,
    pub list_viewport: D2D_RECT_F,
    pub total_list_height: f32,
    pub visible_episodes: Range<usize>,
    pub scrollbar: Option<ScrollbarLayout>,
}

impl DrawerLayout {
    pub fn episode_rects(&self, idx: usize, scroll_offset: f32) -> (D2D_RECT_F, D2D_RECT_F) {
        let step = theme::EPISODE_ROW_HEIGHT + theme::EPISODE_ROW_GAP;
        let top = self.list_viewport.top + (idx as f32) * step - scroll_offset;
        let row = rect(
            self.panel.left + 16.0,
            top,
            self.panel.right - 18.0,
            top + theme::EPISODE_ROW_HEIGHT,
        );
        let watch = rect(row.right - 34.0, top + 14.0, row.right - 8.0, top + 40.0);
        (row, watch)
    }
}

pub struct Layout {
    pub width: f32,
    pub height: f32,

    pub titlebar: D2D_RECT_F,
    pub btn_min: D2D_RECT_F,
    pub btn_max: D2D_RECT_F,
    pub btn_close: D2D_RECT_F,
    pub search_box: D2D_RECT_F,
    pub search_edit: D2D_RECT_F,
    pub search_clear: Option<D2D_RECT_F>,

    pub sidebar: D2D_RECT_F,
    pub add_root_btn: D2D_RECT_F,
    pub nav_items: [(NavSection, D2D_RECT_F); 4],
    pub rescan_btn: D2D_RECT_F,
    pub sidebar_footer: D2D_RECT_F,

    pub toolbar: D2D_RECT_F,
    pub viewport: D2D_RECT_F,
    pub statusbar: D2D_RECT_F,

    pub sort_buttons: [(SortField, D2D_RECT_F); 3],
    pub sort_dir_btn: D2D_RECT_F,
    pub size_buttons: [(CardSize, D2D_RECT_F); 3],
    pub empty_add_btn: Option<D2D_RECT_F>,

    pub grid: GridMetrics,
    pub root_rows: Vec<RootRowLayout>,
    pub settings: SettingsLayout,
    pub main_max_scroll: f32,
    pub main_scrollbar: Option<ScrollbarLayout>,

    pub drawer: Option<DrawerLayout>,
}

impl Layout {
    pub fn compute(width: f32, height: f32, state: &AppState) -> Self {
        let w = width.max(320.0);
        let h = height.max(240.0);

        let tb_h = theme::TITLEBAR_HEIGHT;
        let titlebar = rect(0.0, 0.0, w, tb_h);
        let cw = theme::CAPTION_BTN_WIDTH;
        let btn_close = rect(w - cw, 0.0, w, tb_h);
        let btn_max = rect(w - cw * 2.0, 0.0, w - cw, tb_h);
        let btn_min = rect(w - cw * 3.0, 0.0, w - cw * 2.0, tb_h);

        let search_w = (w - 420.0).clamp(220.0, 440.0);
        let search_h = 32.0;
        let search_l = ((w - search_w) * 0.5).round();
        let search_t = ((tb_h - search_h) * 0.5).round();
        let search_box = rect(search_l, search_t, search_l + search_w, search_t + search_h);
        let has_query = !state.search_text.is_empty();
        let search_clear = if has_query {
            Some(rect(
                search_box.right - 28.0,
                search_box.top + 4.0,
                search_box.right - 4.0,
                search_box.bottom - 4.0,
            ))
        } else {
            None
        };
        let edit_right = if has_query {
            search_box.right - 30.0
        } else {
            search_box.right - 10.0
        };
        let search_edit = rect(
            search_box.left + 32.0,
            search_box.top + 7.0,
            edit_right,
            search_box.bottom - 6.0,
        );

        let sb_w = theme::SIDEBAR_WIDTH;
        let sidebar = rect(0.0, tb_h, sb_w, h);
        let add_root_btn = rect(14.0, tb_h + 16.0, sb_w - 14.0, tb_h + 52.0);
        let nav_items = [
            (NavSection::All, rect(10.0, tb_h + 90.0, sb_w - 10.0, tb_h + 126.0)),
            (NavSection::Recent, rect(10.0, tb_h + 130.0, sb_w - 10.0, tb_h + 166.0)),
            (NavSection::Roots, rect(10.0, tb_h + 206.0, sb_w - 10.0, tb_h + 242.0)),
            (NavSection::Settings, rect(10.0, tb_h + 246.0, sb_w - 10.0, tb_h + 282.0)),
        ];
        let sidebar_footer = rect(16.0, h - 30.0, sb_w - 16.0, h - 12.0);
        let rescan_btn = rect(14.0, h - 74.0, sb_w - 14.0, h - 40.0);

        let content_l = sb_w;
        let status_t = h - theme::STATUSBAR_HEIGHT;
        let content_area = rect(content_l, tb_h, w, status_t);
        let toolbar = rect(content_l, tb_h, w, tb_h + theme::TOOLBAR_HEIGHT);
        let viewport = rect(content_l, toolbar.bottom, w, status_t);
        let statusbar = rect(content_l, status_t, w, h);

        // 工具条右侧控件（基于前一项左边界从右向左排布）
        let btn_h = 28.0;
        let btn_t = toolbar.top + (theme::TOOLBAR_HEIGHT - btn_h) * 0.5;
        let sz_w = 30.0;
        let right_edge = w - theme::CONTENT_PAD_X;
        let r_large = rect(right_edge - sz_w, btn_t, right_edge, btn_t + btn_h);
        let r_med = rect(r_large.left - 4.0 - sz_w, btn_t, r_large.left - 4.0, btn_t + btn_h);
        let r_small = rect(r_med.left - 4.0 - sz_w, btn_t, r_med.left - 4.0, btn_t + btn_h);
        let size_buttons = [
            (CardSize::Small, r_small),
            (CardSize::Medium, r_med),
            (CardSize::Large, r_large),
        ];

        let sort_dir_r = r_small.left - 24.0;
        let sort_dir_btn = rect(sort_dir_r - 30.0, btn_t, sort_dir_r, btn_t + btn_h);
        let r_folder = rect(sort_dir_btn.left - 6.0 - 62.0, btn_t, sort_dir_btn.left - 6.0, btn_t + btn_h);
        let r_count = rect(r_folder.left - 6.0 - 50.0, btn_t, r_folder.left - 6.0, btn_t + btn_h);
        let r_title = rect(r_count.left - 6.0 - 50.0, btn_t, r_count.left - 6.0, btn_t + btn_h);
        let sort_buttons = [
            (SortField::Title, r_title),
            (SortField::EpisodeCount, r_count),
            (SortField::Folder, r_folder),
        ];

        // 卡片网格虚拟化布局
        let card_size = state.config.card_size;
        let card_w = card_size.card_width();
        let cover_h = card_size.cover_height();
        let card_h = card_size.card_height();
        let step_x = card_w + theme::CARD_GAP_X;
        let step_y = card_h + theme::CARD_GAP_Y;
        let origin_x = viewport.left + theme::CONTENT_PAD_X;
        let origin_y = viewport.top + 4.0;
        let avail_w = (viewport.right - viewport.left - theme::CONTENT_PAD_X * 2.0 - theme::SCROLLBAR_WIDTH).max(card_w);
        let columns = (((avail_w + theme::CARD_GAP_X) / step_x).floor() as usize).max(1);
        let total_items = state.visible_indices.len();
        let total_rows = if total_items == 0 {
            0
        } else {
            (total_items + columns - 1) / columns
        };
        let grid_total_h = if total_rows == 0 {
            0.0
        } else {
            4.0 + (total_rows as f32) * step_y + 12.0
        };
        let scroll = state.main_scroll.offset;
        let vp_h = (viewport.bottom - viewport.top).max(1.0);
        let first_row = ((scroll - 4.0).max(0.0) / step_y).floor() as usize;
        let last_row = (((scroll + vp_h - 4.0).max(0.0)) / step_y).ceil() as usize;
        let start_idx = (first_row.saturating_sub(1) * columns).min(total_items);
        let end_idx = ((last_row + 1) * columns).min(total_items);
        let grid = GridMetrics {
            origin_x,
            origin_y,
            columns,
            card_w,
            cover_h,
            card_h,
            step_x,
            step_y,
            total_height: grid_total_h,
            visible_range: start_idx..end_idx,
        };

        let (_, show_add) = state.empty_state_copy();
        let empty_add_btn = if state.section.is_library() && total_items == 0 && show_add {
            let cx = (viewport.left + viewport.right) * 0.5;
            let cy = (viewport.top + viewport.bottom) * 0.5 + 48.0;
            Some(rect(cx - 72.0, cy, cx + 72.0, cy + 36.0))
        } else {
            None
        };

        // 媒体目录页行布局（仅在目录页构建）
        let list_l = viewport.left + theme::CONTENT_PAD_X;
        let list_r = (viewport.right - theme::CONTENT_PAD_X - theme::SCROLLBAR_WIDTH).max(list_l + 300.0);
        let row_step = theme::ROOT_ROW_HEIGHT + theme::ROOT_ROW_GAP;
        let root_rows = if state.section == NavSection::Roots {
            let mut rows = Vec::with_capacity(state.roots_view.len());
            let mut ry = viewport.top + 8.0 - scroll;
            for idx in 0..state.roots_view.len() {
                let card = rect(list_l, ry, list_r, ry + theme::ROOT_ROW_HEIGHT);
                let cy = (card.top + card.bottom) * 0.5;
                let checkbox = rect(card.left + 16.0, cy - 9.0, card.left + 34.0, cy + 9.0);
                let remove_btn = rect(card.right - 42.0, cy - 15.0, card.right - 12.0, cy + 15.0);
                let open_btn = rect(remove_btn.left - 60.0, cy - 15.0, remove_btn.left - 8.0, cy + 15.0);
                rows.push(RootRowLayout {
                    index: idx,
                    card,
                    checkbox,
                    open_btn,
                    remove_btn,
                });
                ry += row_step;
            }
            rows
        } else {
            Vec::new()
        };
        let roots_total_height = 8.0 + (state.roots_view.len() as f32) * row_step + 20.0;

        // 设置页卡片布局
        let set_r = (list_l + 720.0).min(list_r);
        let sy = viewport.top + 6.0 - scroll;
        let ffmpeg_card = rect(list_l, sy, set_r, sy + 198.0);
        let browse_btn = rect(ffmpeg_card.right - 92.0, sy + 62.0, ffmpeg_card.right - 20.0, sy + 96.0);
        let ffmpeg_box = rect(ffmpeg_card.left + 20.0, sy + 62.0, browse_btn.left - 10.0, sy + 96.0);
        let ffmpeg_edit = rect(
            ffmpeg_box.left + 10.0,
            ffmpeg_box.top + 8.0,
            ffmpeg_box.right - 10.0,
            ffmpeg_box.bottom - 7.0,
        );
        let clear_covers_btn = rect(
            ffmpeg_card.right - 116.0,
            sy + 150.0,
            ffmpeg_card.right - 20.0,
            sy + 184.0,
        );
        let data_card = rect(list_l, ffmpeg_card.bottom + 14.0, set_r, ffmpeg_card.bottom + 136.0);
        let open_data_btn = rect(
            data_card.left + 20.0,
            data_card.top + 72.0,
            data_card.left + 126.0,
            data_card.top + 106.0,
        );
        let settings = SettingsLayout {
            ffmpeg_card,
            ffmpeg_box,
            ffmpeg_edit,
            browse_btn,
            clear_covers_btn,
            data_card,
            open_data_btn,
            total_height: 6.0 + 198.0 + 14.0 + 122.0 + 24.0,
        };

        let content_h = match state.section {
            NavSection::All | NavSection::Recent => grid.total_height,
            NavSection::Roots => roots_total_height,
            NavSection::Settings => settings.total_height,
        };
        let main_max_scroll = (content_h - vp_h).max(0.0);
        let sb_track = rect(w - theme::SCROLLBAR_WIDTH - 2.0, viewport.top + 2.0, w - 2.0, viewport.bottom - 2.0);
        let main_scrollbar = ScrollbarLayout::compute(sb_track, content_h, scroll);

        // 右侧详情抽屉
        let drawer = if state.drawer_progress > 0.001 {
            if let Some(card) = state.selected_card() {
                let drawer_w = theme::DRAWER_WIDTH.min((w - sb_w).max(320.0));
                let slide_x = (1.0 - state.drawer_progress) * drawer_w;
                let pl = (w - drawer_w + slide_x).round();
                let panel = rect(pl, tb_h, pl + drawer_w, status_t);
                let header = rect(pl, tb_h, panel.right, tb_h + theme::DRAWER_HEADER_HEIGHT);
                let close_btn = rect(panel.right - 44.0, header.top + 12.0, panel.right - 12.0, header.top + 44.0);
                let title_rect = rect(pl + 20.0, header.bottom - 90.0, panel.right - 20.0, header.bottom - 56.0);

                let act_t = header.bottom + 14.0;
                let act_b = act_t + 34.0;
                let play_btn = rect(pl + 20.0, act_t, pl + 108.0, act_b);
                let recapture_btn = rect(play_btn.right + 8.0, act_t, play_btn.right + 72.0, act_b);
                let rename_btn = rect(recapture_btn.right + 8.0, act_t, recapture_btn.right + 72.0, act_b);
                let reveal_btn = rect(rename_btn.right + 8.0, act_t, rename_btn.right + 44.0, act_b);
                let delete_btn = rect(panel.right - 56.0, act_t, panel.right - 20.0, act_b);

                let list_vp = rect(pl, act_b + 12.0, panel.right, panel.bottom - 8.0);
                let ep_count = card.series.files.len();
                let step = theme::EPISODE_ROW_HEIGHT + theme::EPISODE_ROW_GAP;
                let total_list_h = (ep_count as f32) * step + 10.0;
                let d_scroll = state.drawer_scroll.offset;
                let d_vp_h = (list_vp.bottom - list_vp.top).max(1.0);
                let first_ep = (d_scroll.max(0.0) / step).floor() as usize;
                let last_ep = ((d_scroll + d_vp_h).max(0.0) / step).ceil() as usize;
                let vis_ep = first_ep.min(ep_count)..(last_ep + 1).min(ep_count);
                let d_track = rect(panel.right - theme::SCROLLBAR_WIDTH - 2.0, list_vp.top, panel.right - 2.0, list_vp.bottom);
                let d_sb = ScrollbarLayout::compute(d_track, total_list_h, d_scroll);

                Some(DrawerLayout {
                    backdrop: content_area,
                    panel,
                    header,
                    close_btn,
                    title_rect,
                    play_btn,
                    recapture_btn,
                    rename_btn,
                    reveal_btn,
                    delete_btn,
                    list_viewport: list_vp,
                    total_list_height: total_list_h,
                    visible_episodes: vis_ep,
                    scrollbar: d_sb,
                })
            } else {
                None
            }
        } else {
            None
        };

        Self {
            width: w,
            height: h,
            titlebar,
            btn_min,
            btn_max,
            btn_close,
            search_box,
            search_edit,
            search_clear,
            sidebar,
            add_root_btn,
            nav_items,
            rescan_btn,
            sidebar_footer,
            toolbar,
            viewport,
            statusbar,
            sort_buttons,
            sort_dir_btn,
            size_buttons,
            empty_add_btn,
            grid,
            root_rows,
            settings,
            main_max_scroll,
            main_scrollbar,
            drawer,
        }
    }

    pub fn drawer_max_scroll(&self) -> f32 {
        match self.drawer {
            Some(ref d) => (d.total_list_height - (d.list_viewport.bottom - d.list_viewport.top)).max(0.0),
            None => 0.0,
        }
    }

    /// 计算设置页 ffmpeg 输入框的可见定位矩形；滚出视口或抽屉展开时隐藏。
    pub fn visible_ffmpeg_edit_rect(&self, state: &AppState) -> Option<D2D_RECT_F> {
        if state.section != NavSection::Settings {
            return None;
        }
        if self
            .drawer
            .as_ref()
            .map_or(false, |d| d.panel.left < self.settings.ffmpeg_edit.right + 4.0)
        {
            return None;
        }
        let r = self.settings.ffmpeg_edit;
        if r.top >= self.viewport.top + 4.0 && r.bottom <= self.viewport.bottom - 4.0 {
            Some(r)
        } else {
            None
        }
    }

    pub fn hit_test(&self, x: f32, y: f32, state: &AppState) -> HitTarget {
        if contains(self.titlebar, x, y) {
            if contains(self.btn_close, x, y) {
                return HitTarget::WinClose;
            }
            if contains(self.btn_max, x, y) {
                return HitTarget::WinMaximize;
            }
            if contains(self.btn_min, x, y) {
                return HitTarget::WinMinimize;
            }
            if let Some(clear) = self.search_clear {
                if contains(clear, x, y) {
                    return HitTarget::SearchClear;
                }
            }
            if contains(self.search_box, x, y) {
                return HitTarget::SearchBox;
            }
            return HitTarget::CaptionDrag;
        }

        if contains(self.sidebar, x, y) {
            if contains(self.add_root_btn, x, y) {
                return HitTarget::AddRoot;
            }
            for (sec, r) in self.nav_items {
                if contains(r, x, y) {
                    return HitTarget::Nav(sec);
                }
            }
            if contains(self.rescan_btn, x, y) {
                return HitTarget::Rescan;
            }
            return HitTarget::None;
        }

        // 抽屉进入关闭状态后立即放行底层输入，避免退场动画期间拦截点击
        if state.drawer_open {
            if let Some(ref drawer) = self.drawer {
                if contains(drawer.panel, x, y) {
                    if contains(drawer.close_btn, x, y) {
                        return HitTarget::DrawerClose;
                    }
                    if contains(drawer.title_rect, x, y) {
                        return HitTarget::DrawerTitle;
                    }
                    if contains(drawer.play_btn, x, y) {
                        return HitTarget::DrawerPlay;
                    }
                    if contains(drawer.recapture_btn, x, y) {
                        return HitTarget::DrawerRecapture;
                    }
                    if contains(drawer.rename_btn, x, y) {
                        return HitTarget::DrawerRename;
                    }
                    if contains(drawer.reveal_btn, x, y) {
                        return HitTarget::DrawerReveal;
                    }
                    if contains(drawer.delete_btn, x, y) {
                        return HitTarget::DrawerDelete;
                    }
                    if let Some(sb) = drawer.scrollbar {
                        if contains(sb.thumb, x, y) {
                            return HitTarget::DrawerScrollThumb;
                        }
                        if contains(sb.track, x, y) {
                            return HitTarget::DrawerScrollTrack;
                        }
                    }
                    if contains(drawer.list_viewport, x, y) {
                        for ep_idx in drawer.visible_episodes.clone() {
                            let (row, watch) = drawer.episode_rects(ep_idx, state.drawer_scroll.offset);
                            if contains(watch, x, y) {
                                return HitTarget::EpisodeWatch(ep_idx);
                            }
                            if contains(row, x, y) {
                                return HitTarget::EpisodeRow(ep_idx);
                            }
                        }
                    }
                    return HitTarget::DrawerPanel;
            }
                if contains(drawer.backdrop, x, y) {
                    return HitTarget::DrawerBackdrop;
            }
            }
        }

        if contains(self.toolbar, x, y) && state.section.is_library() {
            if state.section == NavSection::All {
                for (field, r) in self.sort_buttons {
                    if contains(r, x, y) {
                        return HitTarget::Sort(field);
                    }
                }
                if contains(self.sort_dir_btn, x, y) {
                    return HitTarget::SortDirToggle;
                }
            }
            for (sz, r) in self.size_buttons {
                if contains(r, x, y) {
                    return HitTarget::CardSize(sz);
                }
            }
            return HitTarget::None;
        }

        if contains(self.viewport, x, y) {
            if let Some(sb) = self.main_scrollbar {
                if contains(sb.thumb, x, y) {
                    return HitTarget::MainScrollThumb;
                }
                if contains(sb.track, x, y) {
                    return HitTarget::MainScrollTrack;
                }
            }
            match state.section {
                NavSection::All | NavSection::Recent => {
                    if let Some(btn) = self.empty_add_btn {
                        if contains(btn, x, y) {
                            return HitTarget::AddRoot;
                        }
                    }
                    let scroll = state.main_scroll.offset;
                    for vis_pos in self.grid.visible_range.clone() {
                        let card_rect = self.grid.item_rect(vis_pos, scroll);
                        if contains(card_rect, x, y) {
                            if let Some(&card_idx) = state.visible_indices.get(vis_pos) {
                                return HitTarget::Card(card_idx);
                            }
                        }
                    }
                }
                NavSection::Roots => {
                    for row in &self.root_rows {
                        if !contains(row.card, x, y) {
                            continue;
                        }
                        if contains(row.checkbox, x, y) {
                            return HitTarget::RootToggle(row.index);
                        }
                        if contains(row.open_btn, x, y) {
                            return HitTarget::RootReveal(row.index);
                        }
                        if contains(row.remove_btn, x, y) {
                            return HitTarget::RootRemove(row.index);
                        }
                    }
                }
                NavSection::Settings => {
                    if contains(self.settings.browse_btn, x, y) {
                        return HitTarget::SettingsBrowseFfmpeg;
                    }
                    if contains(self.settings.ffmpeg_box, x, y) {
                        return HitTarget::SettingsFfmpegBox;
                    }
                    if contains(self.settings.clear_covers_btn, x, y) {
                        return HitTarget::SettingsClearCovers;
                    }
                    if contains(self.settings.open_data_btn, x, y) {
                        return HitTarget::SettingsOpenDataDir;
                    }
                }
            }
        }

        HitTarget::None
    }
}
