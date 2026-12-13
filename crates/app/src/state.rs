//! 应用运行时状态、筛选排序、已看与最近播放索引、滚动与抽屉动画状态。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use videomanager_core::cover::CoverService;
use videomanager_core::models::{
    clean_absolute_path, eq_path, is_subpath_or_eq, now_unix_secs, path_map_key, AppConfig,
    CardSize, LibraryRoot, MediaFile, Series, SortField, CURRENT_CACHE_VERSION,
};
use videomanager_core::natural::{compare_natural, compare_str_ci};
use videomanager_core::scanner;
use videomanager_core::storage::AppStorage;

use crate::hit_test::HitTarget;

const MAX_RECENT_ITEMS: usize = 60;

/// 左侧导航分区。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavSection {
    All,
    Recent,
    Roots,
    Settings,
}

impl NavSection {
    pub fn title(self) -> &'static str {
        match self {
            NavSection::All => "全部作品",
            NavSection::Recent => "最近播放",
            NavSection::Roots => "媒体目录",
            NavSection::Settings => "设置",
        }
    }

    pub fn is_library(self) -> bool {
        matches!(self, NavSection::All | NavSection::Recent)
    }
}

/// 界面展示的作品卡片条目（派生字段在变更时同步计算，避免渲染期重复分配）。
pub struct CardEntry {
    pub series: Series,
    pub search_blob: String,
    pub initial: String,
    pub has_cover: bool,
    pub cover_pending: bool,
    pub cover_revision: u32,
    pub recent_rank: usize,
    pub cached_display_names: Vec<String>,
}

impl CardEntry {
    pub fn from_series(series: Series, recent_ranks: &HashMap<String, usize>) -> Self {
        let has_cover = series
            .cover_path
            .as_deref()
            .map(|p| !p.is_empty() && Path::new(p).is_file())
            .unwrap_or(false);
        let search_blob = build_search_blob(&series);
        let initial = crate::theme::title_initial(&series.title);
        let recent_rank = compute_recent_rank(&series, recent_ranks);
        let cached_display_names = series.files.iter().map(MediaFile::display_name).collect();
        Self {
            series,
            search_blob,
            initial,
            has_cover,
            cover_pending: false,
            cover_revision: 1,
            recent_rank,
            cached_display_names,
        }
    }

    pub fn refresh_metadata(&mut self, recent_ranks: &HashMap<String, usize>) {
        self.series.season_label = scanner::compute_season_label(&self.series.files);
        self.search_blob = build_search_blob(&self.series);
        self.initial = crate::theme::title_initial(&self.series.title);
        self.recent_rank = compute_recent_rank(&self.series, recent_ranks);
        self.cached_display_names = self
            .series
            .files
            .iter()
            .map(MediaFile::display_name)
            .collect();
    }
}

/// 媒体目录页的一条根目录视图数据。
pub struct RootEntry {
    pub path: String,
    pub name: String,
    pub enabled: bool,
    pub series_count: usize,
    pub exists: bool,
}

/// 垂直滚动状态（支持滚轮平滑阻尼插值）。
#[derive(Debug, Default, Clone, Copy)]
pub struct ScrollState {
    pub offset: f32,
    pub target: f32,
    pub max: f32,
}

impl ScrollState {
    pub fn scroll_by(&mut self, delta: f32) {
        self.target = (self.target + delta).clamp(0.0, self.max);
    }

    pub fn set_immediate(&mut self, value: f32) {
        let v = value.clamp(0.0, self.max);
        self.offset = v;
        self.target = v;
    }

    pub fn clamp(&mut self, max: f32) {
        self.max = max.max(0.0);
        self.offset = self.offset.clamp(0.0, self.max);
        self.target = self.target.clamp(0.0, self.max);
    }

    /// 按帧间隔 `dt`（秒）推进指数阻尼滚动；若仍在移动返回 `true`。
    pub fn step(&mut self, dt: f32, speed: f32) -> bool {
        let diff = self.target - self.offset;
        if diff.abs() < 0.35 {
            let moved = self.offset != self.target;
            self.offset = self.target;
            return moved;
        }
        let factor = 1.0 - (-speed * dt).exp();
        self.offset += diff * factor;
        if (self.target - self.offset).abs() < 0.35 {
            self.offset = self.target;
        }
        true
    }
}

/// 正在拖拽的滚动条。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollbarDrag {
    Main { grab_offset: i32 },
    Drawer { grab_offset: i32 },
}

/// 进度条状态。
#[derive(Debug, Clone, Copy)]
pub enum BusyState {
    Idle,
    Indeterminate,
    Determinate(f32),
}

impl BusyState {
    pub fn is_busy(self) -> bool {
        !matches!(self, BusyState::Idle)
    }
}

pub struct AppState {
    pub storage: Arc<AppStorage>,
    pub covers: Arc<CoverService>,
    pub config: AppConfig,

    pub section: NavSection,
    pub search_text: String,
    pub search_tokens: Vec<String>,
    pub search_focused: bool,
    pub ffmpeg_focused: bool,

    pub cards: Vec<CardEntry>,
    pub visible_indices: Vec<usize>,
    pub roots_view: Vec<RootEntry>,
    pub total_video_count: usize,
    pub recent_ranks: HashMap<String, usize>,
    pub watched_keys: HashSet<String>,

    pub selected_key: Option<String>,
    pub drawer_open: bool,
    pub drawer_progress: f32,

    pub main_scroll: ScrollState,
    pub drawer_scroll: ScrollState,
    pub scrollbar_drag: Option<ScrollbarDrag>,

    pub hover: HitTarget,
    pub pressed: HitTarget,
    pub maximized: bool,

    pub status_text: String,
    pub cover_cache_info: String,
    pub busy: BusyState,
    pub scanning: bool,
    pub pending_cover_count: usize,
    pub batch_pending_keys: HashSet<String>,
    pub single_pending_keys: HashMap<String, u32>,
    pub failed_covers_dirty: bool,
    pub anim_phase: f32,
    pub cover_variant: u32,
}

impl AppState {
    pub fn new() -> Self {
        let storage = Arc::new(AppStorage::open(None));
        let mut config = storage.load_config();
        if config.cache_version != CURRENT_CACHE_VERSION {
            storage.clear_cache();
            config.cache_version = CURRENT_CACHE_VERSION;
            config.last_scan_unix = None;
            storage.save_config(&config);
        }

        let covers = Arc::new(CoverService::new(config.ffmpeg_path.as_deref()));
        let recent_ranks = build_recent_ranks(&config.recent);
        let watched_keys = config.watched.keys().map(|k| path_map_key(k)).collect();

        let mut state = Self {
            storage,
            covers,
            config,
            section: NavSection::All,
            search_text: String::new(),
            search_tokens: Vec::new(),
            search_focused: false,
            ffmpeg_focused: false,
            cards: Vec::new(),
            visible_indices: Vec::new(),
            roots_view: Vec::new(),
            total_video_count: 0,
            recent_ranks,
            watched_keys,
            selected_key: None,
            drawer_open: false,
            drawer_progress: 0.0,
            main_scroll: ScrollState::default(),
            drawer_scroll: ScrollState::default(),
            scrollbar_drag: None,
            hover: HitTarget::None,
            pressed: HitTarget::None,
            maximized: false,
            status_text: "就绪".to_string(),
            cover_cache_info: "统计中…".to_string(),
            busy: BusyState::Idle,
            scanning: false,
            pending_cover_count: 0,
            batch_pending_keys: HashSet::new(),
            single_pending_keys: HashMap::new(),
            failed_covers_dirty: false,
            anim_phase: 0.0,
            cover_variant: 0,
        };

        let cached = state.storage.load_cache();
        if !cached.is_empty() {
            state.apply_series_list(cached, &[]);
        }
        state.sync_roots_view();
        state
    }

    pub fn save_config(&self) {
        self.storage.save_config(&self.config);
    }

    pub fn save_cache_and_config(&self) {
        let list: Vec<Series> = self.cards.iter().map(|c| c.series.clone()).collect();
        self.storage.save_cache(&list);
        self.storage.save_config(&self.config);
    }

    pub fn apply_series_list(&mut self, mut list: Vec<Series>, offline_roots: &[String]) {
        let preserved: Vec<CardEntry> = if offline_roots.is_empty() {
            Vec::new()
        } else {
            self.cards
                .drain(..)
                .filter(|c| offline_roots.iter().any(|r| eq_path(&c.series.root_path, r)))
                .collect()
        };

        let mut next = Vec::with_capacity(list.len() + preserved.len());
        let mut seen_keys = HashSet::with_capacity(list.len() + preserved.len());
        for mut s in list.drain(..) {
            if s.files.is_empty() {
                continue;
            }
            s.files.sort_by(scanner::compare_media_files);
            if let Some(custom) = map_get_ci(&self.config.title_overrides, &s.key) {
                s.title = custom.to_string();
            }
            let cover_path = self.storage.cover_path_for(&s.key);
            s.cover_path = Some(cover_path.to_string_lossy().into_owned());
            s.season_label = scanner::compute_season_label(&s.files);
            seen_keys.insert(path_map_key(&s.key));
            next.push(CardEntry::from_series(s, &self.recent_ranks));
        }
        for mut card in preserved {
            if seen_keys.insert(path_map_key(&card.series.key)) {
                card.recent_rank = compute_recent_rank(&card.series, &self.recent_ranks);
                next.push(card);
            }
        }

        self.cards = next;
        self.recompute_total_videos();
        self.batch_pending_keys.clear();
        self.sync_cover_pending();

        // 若之前选中的作品已不存在则关闭抽屉
        if let Some(ref key) = self.selected_key {
            if self.find_card_index(key).is_none() {
                self.selected_key = None;
                self.drawer_open = false;
            }
        }

        self.rebuild_visible();
        self.sync_roots_view();
    }

    pub fn find_card_index(&self, key: &str) -> Option<usize> {
        let target = path_map_key(key);
        self.cards
            .iter()
            .position(|c| path_map_key(&c.series.key) == target)
    }

    pub fn selected_card(&self) -> Option<&CardEntry> {
        let idx = self.selected_card_index()?;
        self.cards.get(idx)
    }

    pub fn sync_cover_pending(&mut self) {
        let mut count = 0usize;
        for card in &mut self.cards {
            let norm = path_map_key(&card.series.key);
            let pending = self.batch_pending_keys.contains(&norm)
                || self.single_pending_keys.contains_key(&norm);
            card.cover_pending = pending;
            if pending {
                count += 1;
            }
        }
        self.pending_cover_count = count;
    }

    pub fn is_cover_marked_failed(&self, series: &Series) -> bool {
        let Some(fp) = cover_fingerprint(series) else {
            return false;
        };
        map_get_ci(&self.config.failed_covers, &series.key) == Some(fp.as_str())
    }

    /// 记录封面抽取结果；返回 `failed_covers` 是否发生变化。
    /// 若源文件当前不存在（例如外接盘中途断开），不将其记为失败。
    pub fn record_cover_outcome(&mut self, series_key: &str, ok: bool) -> bool {
        if ok {
            return map_remove_ci(&mut self.config.failed_covers, series_key);
        }
        let Some(idx) = self.find_card_index(series_key) else {
            return false;
        };
        let Some(first) = self.cards[idx].series.first_file() else {
            return false;
        };
        if !Path::new(&first.full_path).is_file() {
            return false;
        }
        let Some(fp) = cover_fingerprint(&self.cards[idx].series) else {
            return false;
        };
        if map_get_ci(&self.config.failed_covers, series_key) == Some(fp.as_str()) {
            false
        } else {
            map_insert_ci(&mut self.config.failed_covers, series_key, fp);
            true
        }
    }

    pub fn selected_card_index(&self) -> Option<usize> {
        let key = self.selected_key.as_deref()?;
        self.find_card_index(key)
    }

    pub fn is_watched(&self, full_path: &str) -> bool {
        self.watched_keys.contains(&path_map_key(full_path))
    }

    pub fn set_section(&mut self, section: NavSection) {
        if self.section == section {
            return;
        }
        self.section = section;
        self.main_scroll.set_immediate(0.0);
        self.drawer_open = false;
        self.rebuild_visible();
    }

    pub fn set_search_text(&mut self, value: String) {
        if self.search_text == value {
            return;
        }
        self.search_tokens = value
            .split_whitespace()
            .map(|s| s.to_lowercase())
            .collect();
        self.search_text = value;
        self.main_scroll.set_immediate(0.0);
        self.rebuild_visible();
    }

    pub fn set_sort(&mut self, field: SortField) {
        if self.config.sort_field == field {
            self.config.sort_desc = !self.config.sort_desc;
        } else {
            self.config.sort_field = field;
            self.config.sort_desc = matches!(field, SortField::EpisodeCount);
        }
        self.save_config();
        self.rebuild_visible();
    }

    pub fn toggle_sort_dir(&mut self) {
        self.config.sort_desc = !self.config.sort_desc;
        self.save_config();
        self.rebuild_visible();
    }

    pub fn set_card_size(&mut self, size: CardSize) {
        if self.config.card_size == size {
            return;
        }
        self.config.card_size = size;
        self.save_config();
    }

    pub fn open_drawer_for(&mut self, card_index: usize) {
        if let Some(card) = self.cards.get(card_index) {
            let changed = self.selected_key.as_deref() != Some(card.series.key.as_str());
            self.selected_key = Some(card.series.key.clone());
            self.drawer_open = true;
            if changed {
                self.drawer_scroll.set_immediate(0.0);
            }
        }
    }

    pub fn close_drawer(&mut self) {
        self.drawer_open = false;
    }

    pub fn record_recent_play(&mut self, full_path: &str) {
        let target_key = path_map_key(full_path);
        self.config
            .recent
            .retain(|p| path_map_key(p) != target_key);
        self.config.recent.insert(0, full_path.to_string());
        if self.config.recent.len() > MAX_RECENT_ITEMS {
            self.config.recent.truncate(MAX_RECENT_ITEMS);
        }
        self.recent_ranks = build_recent_ranks(&self.config.recent);
        for card in &mut self.cards {
            card.recent_rank = compute_recent_rank(&card.series, &self.recent_ranks);
        }
        self.save_config();
        if self.section == NavSection::Recent {
            self.rebuild_visible();
        }
    }

    pub fn toggle_watched(&mut self, full_path: &str) -> bool {
        let key = path_map_key(full_path);
        let now_watched = if self.watched_keys.remove(&key) {
            self.config.watched.retain(|k, _| path_map_key(k) != key);
            false
        } else {
            self.watched_keys.insert(key);
            self.config
                .watched
                .insert(full_path.to_string(), now_unix_secs());
            true
        };
        self.save_config();
        now_watched
    }

    pub fn rename_series(&mut self, key: &str, new_title: &str) -> bool {
        let trimmed = new_title.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(idx) = self.find_card_index(key) else {
            return false;
        };
        if self.cards[idx].series.title == trimmed {
            return false;
        }
        self.cards[idx].series.title = trimmed.to_string();
        self.cards[idx].refresh_metadata(&self.recent_ranks);
        map_insert_ci(&mut self.config.title_overrides, key, trimmed.to_string());
        self.rebuild_visible();
        self.save_cache_and_config();
        self.status_text = format!("已重命名为「{trimmed}」");
        true
    }

    pub fn reset_series_title(&mut self, key: &str) -> bool {
        let Some(idx) = self.find_card_index(key) else {
            return false;
        };
        let orig = self.cards[idx].series.original_title.clone();
        map_remove_ci(&mut self.config.title_overrides, key);
        if self.cards[idx].series.title == orig {
            self.save_config();
            return false;
        }
        self.cards[idx].series.title = orig.clone();
        self.cards[idx].refresh_metadata(&self.recent_ranks);
        self.rebuild_visible();
        self.save_cache_and_config();
        self.status_text = format!("已恢复默认名称「{orig}」");
        true
    }

    pub fn add_root_paths(&mut self, paths: &[String]) -> usize {
        let mut candidates: Vec<String> = paths
            .iter()
            .map(|raw| raw.trim())
            .filter(|t| !t.is_empty() && Path::new(t).is_dir())
            .map(|t| clean_absolute_path(Path::new(t)))
            .collect();
        // 先处理层级更浅的目录，避免同批拖入父子目录时保留子目录而丢弃父目录
        candidates.sort_by_key(|p| Path::new(p).components().count());

        let mut added = 0usize;
        let mut skipped_overlap = 0usize;
        for full in candidates {
            if self
                .config
                .roots
                .iter()
                .any(|r| is_subpath_or_eq(&full, &r.path) || is_subpath_or_eq(&r.path, &full))
            {
                skipped_overlap += 1;
                continue;
            }
            self.config.roots.push(LibraryRoot::new(full));
            added += 1;
        }
        if added > 0 {
            self.save_config();
            self.sync_roots_view();
            self.status_text = if skipped_overlap > 0 {
                format!("已添加 {added} 个媒体目录，忽略 {skipped_overlap} 个重复或嵌套目录")
            } else {
                format!("已添加 {added} 个媒体目录")
            };
        } else if skipped_overlap > 0 {
            self.status_text = "目录已存在或与现有目录存在嵌套".to_string();
        }
        added
    }

    pub fn toggle_root(&mut self, index: usize) {
        if let Some(root) = self.config.roots.get_mut(index) {
            root.enabled = !root.enabled;
            let label = if root.enabled { "已启用" } else { "已停用" };
            let name = root.name().to_string();
            self.save_config();
            self.sync_roots_view();
            self.status_text = format!("{label}目录「{name}」");
        }
    }

    pub fn remove_root(&mut self, index: usize) {
        if index >= self.config.roots.len() {
            return;
        }
        let removed = self.config.roots.remove(index);
        if let Some(card) = self.selected_card() {
            if eq_path(&card.series.root_path, &removed.path) {
                self.selected_key = None;
                self.drawer_open = false;
            }
        }
        self.cards
            .retain(|c| !eq_path(&c.series.root_path, &removed.path));
        self.recompute_total_videos();
        self.sync_cover_pending();
        self.rebuild_visible();
        self.sync_roots_view();
        self.save_cache_and_config();
        self.status_text = format!("已移除目录「{}」", removed.name());
    }

    pub fn remove_deleted_files(&mut self, deleted_paths: &[String]) {
        if deleted_paths.is_empty() {
            return;
        }
        let removed_set: HashSet<String> = deleted_paths.iter().map(|p| path_map_key(p)).collect();

        for card in &mut self.cards {
            let before = card.series.files.len();
            card.series
                .files
                .retain(|f| !removed_set.contains(&path_map_key(&f.full_path)));
            if card.series.files.len() != before {
                card.refresh_metadata(&self.recent_ranks);
            }
        }
        self.cards.retain(|c| !c.series.files.is_empty());

        for key in &removed_set {
            self.watched_keys.remove(key);
        }
        self.config
            .watched
            .retain(|k, _| !removed_set.contains(&path_map_key(k)));
        self.config
            .recent
            .retain(|p| !removed_set.contains(&path_map_key(p)));
        self.recent_ranks = build_recent_ranks(&self.config.recent);
        for card in &mut self.cards {
            card.recent_rank = compute_recent_rank(&card.series, &self.recent_ranks);
        }

        if let Some(ref key) = self.selected_key {
            if self.find_card_index(key).is_none() {
                self.selected_key = None;
                self.drawer_open = false;
            }
        }

        self.recompute_total_videos();
        self.sync_cover_pending();
        self.rebuild_visible();
        self.sync_roots_view();
        self.save_cache_and_config();
    }

    pub fn set_ffmpeg_path(&mut self, value: &str) {
        let trimmed = value.trim().trim_matches('"');
        let next = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        if self.config.ffmpeg_path == next {
            return;
        }
        self.config.ffmpeg_path = next;
        self.save_config();
        self.covers = Arc::new(CoverService::new(self.config.ffmpeg_path.as_deref()));
        self.status_text = if self.covers.is_available() {
            "ffmpeg 已就绪".to_string()
        } else {
            "未找到 ffmpeg".to_string()
        };
    }

    pub fn configured_ffmpeg_display(&self) -> &str {
        self.config.ffmpeg_path.as_deref().unwrap_or("")
    }

    pub fn ffmpeg_status_text(&self) -> String {
        match self.covers.ffmpeg_path() {
            Some(p) => format!("已就绪 · {}", p.to_string_lossy()),
            None => "未检测到 ffmpeg".to_string(),
        }
    }

    pub fn next_cover_variant(&mut self) -> u32 {
        self.cover_variant = self.cover_variant.wrapping_add(1).max(1);
        self.cover_variant
    }

    pub fn rebuild_visible(&mut self) {
        let only_recent = self.section == NavSection::Recent;
        let tokens = &self.search_tokens;
        let mut indices: Vec<usize> = self
            .cards
            .iter()
            .enumerate()
            .filter(|(_, card)| {
                if only_recent && card.recent_rank == usize::MAX {
                    return false;
                }
                tokens.iter().all(|tok| card.search_blob.contains(tok))
            })
            .map(|(idx, _)| idx)
            .collect();

        if only_recent {
            indices.sort_by_key(|&i| self.cards[i].recent_rank);
        } else {
            let field = self.config.sort_field;
            let desc = self.config.sort_desc;
            indices.sort_by(|&a, &b| {
                let ca = &self.cards[a];
                let cb = &self.cards[b];
                let ord = match field {
                    SortField::Title => compare_str_ci(&ca.series.title, &cb.series.title)
                        .then_with(|| {
                            compare_natural(&ca.series.folder_path, &cb.series.folder_path)
                        }),
                    SortField::EpisodeCount => ca
                        .series
                        .files
                        .len()
                        .cmp(&cb.series.files.len())
                        .then_with(|| compare_str_ci(&ca.series.title, &cb.series.title)),
                    SortField::Folder => {
                        compare_natural(&ca.series.folder_path, &cb.series.folder_path)
                            .then_with(|| compare_str_ci(&ca.series.title, &cb.series.title))
                    }
                };
                if desc {
                    ord.reverse()
                } else {
                    ord
                }
            });
        }

        self.visible_indices = indices;
    }

    pub fn sync_roots_view(&mut self) {
        self.roots_view = self
            .config
            .roots
            .iter()
            .map(|root| {
                let count = self
                    .cards
                    .iter()
                    .filter(|c| eq_path(&c.series.root_path, &root.path))
                    .count();
                RootEntry {
                    path: root.path.clone(),
                    name: root.name().to_string(),
                    enabled: root.enabled,
                    series_count: count,
                    exists: Path::new(&root.path).is_dir(),
                }
            })
            .collect();
    }

    pub fn recompute_total_videos(&mut self) {
        self.total_video_count = self.cards.iter().map(|c| c.series.files.len()).sum();
    }

    pub fn step_animations(&mut self, dt: f32) -> bool {
        let mut active = false;
        if self.main_scroll.step(dt, 18.0) {
            active = true;
        }
        if self.drawer_scroll.step(dt, 18.0) {
            active = true;
        }

        let target_drawer = if self.drawer_open { 1.0f32 } else { 0.0f32 };
        let d_diff = target_drawer - self.drawer_progress;
        if d_diff.abs() < 0.002 {
            if self.drawer_progress != target_drawer {
                self.drawer_progress = target_drawer;
                active = true;
            }
        } else {
            let factor = 1.0 - (-24.0 * dt).exp();
            self.drawer_progress += d_diff * factor;
            if (target_drawer - self.drawer_progress).abs() < 0.002 {
                self.drawer_progress = target_drawer;
            }
            active = true;
        }

        if self.pending_cover_count > 0 || matches!(self.busy, BusyState::Indeterminate) {
            self.anim_phase = (self.anim_phase + dt * 5.4) % (std::f32::consts::TAU * 100.0);
            active = true;
        }

        active
    }

    pub fn needs_animation(&self) -> bool {
        let target_drawer = if self.drawer_open { 1.0f32 } else { 0.0f32 };
        self.main_scroll.offset != self.main_scroll.target
            || self.drawer_scroll.offset != self.drawer_scroll.target
            || self.drawer_progress != target_drawer
            || self.pending_cover_count > 0
            || matches!(self.busy, BusyState::Indeterminate)
    }

    pub fn empty_state_copy(&self) -> (&'static str, bool) {
        if !self.search_tokens.is_empty() {
            ("未找到匹配作品", false)
        } else if self.section == NavSection::Recent {
            ("暂无播放记录", false)
        } else {
            ("暂无视频", true)
        }
    }

    pub fn count_summary(&self) -> String {
        format!("{} / {} 部作品", self.visible_indices.len(), self.cards.len())
    }

    pub fn sidebar_footer_summary(&self) -> String {
        format!(
            "{} 个目录 · {} 个视频",
            self.config.roots.len(),
            self.total_video_count
        )
    }
}

fn build_recent_ranks(recent: &[String]) -> HashMap<String, usize> {
    let mut map = HashMap::with_capacity(recent.len());
    for (idx, path) in recent.iter().enumerate() {
        map.entry(path_map_key(path)).or_insert(idx);
    }
    map
}

fn compute_recent_rank(series: &Series, ranks: &HashMap<String, usize>) -> usize {
    if ranks.is_empty() {
        return usize::MAX;
    }
    series
        .files
        .iter()
        .filter_map(|f| ranks.get(&path_map_key(&f.full_path)).copied())
        .min()
        .unwrap_or(usize::MAX)
}

fn cover_fingerprint(series: &Series) -> Option<String> {
    let first = series.first_file()?;
    Some(format!(
        "{}|{}|{}",
        path_map_key(&first.full_path),
        first.size_bytes,
        first.modified_unix
    ))
}

fn map_get_ci<'a>(map: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    if let Some(v) = map.get(key) {
        return Some(v.as_str());
    }
    let norm = path_map_key(key);
    map.iter()
        .find(|(k, _)| path_map_key(k) == norm)
        .map(|(_, v)| v.as_str())
}

fn map_insert_ci(map: &mut HashMap<String, String>, key: &str, value: String) {
    let norm = path_map_key(key);
    map.retain(|k, _| path_map_key(k) != norm);
    map.insert(key.to_string(), value);
}

fn map_remove_ci(map: &mut HashMap<String, String>, key: &str) -> bool {
    let norm = path_map_key(key);
    let before = map.len();
    map.retain(|k, _| path_map_key(k) != norm);
    map.len() != before
}

fn build_search_blob(series: &Series) -> String {
    let mut blob = String::new();
    blob.push_str(&series.title);
    blob.push(' ');
    blob.push_str(&series.folder_path);
    blob.push(' ');
    for f in &series.files {
        blob.push_str(&f.file_name);
        blob.push(' ');
    }
    if series.title != series.original_title {
        blob.push_str(&series.original_title);
    }
    blob.to_lowercase()
}
