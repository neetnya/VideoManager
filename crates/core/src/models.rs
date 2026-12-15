//! 核心数据模型、配置结构与路径辅助函数。

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::chinese;

/// 当前缓存结构与解析规则版本；变更解析规则时递增以触发自动重建。
pub const CURRENT_CACHE_VERSION: u32 = 1;

/// 卡片网格尺寸预设。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CardSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl CardSize {
    pub fn card_width(self) -> f32 {
        match self {
            CardSize::Small => 172.0,
            CardSize::Medium => 220.0,
            CardSize::Large => 286.0,
        }
    }

    pub fn cover_height(self) -> f32 {
        (self.card_width() * 9.0 / 16.0).round()
    }

    pub fn title_font_size(self) -> f32 {
        match self {
            CardSize::Small => 12.5,
            CardSize::Medium => 13.5,
            CardSize::Large => 15.0,
        }
    }

    pub fn info_height(self) -> f32 {
        match self {
            CardSize::Small => 38.0,
            CardSize::Medium => 42.0,
            CardSize::Large => 46.0,
        }
    }

    pub fn card_height(self) -> f32 {
        self.cover_height() + self.info_height()
    }
}

/// 全部作品视图的排序依据。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortField {
    #[default]
    Title,
    EpisodeCount,
    Folder,
}

impl SortField {
    pub fn label(self) -> &'static str {
        match self {
            SortField::Title => "标题",
            SortField::EpisodeCount => "集数",
            SortField::Folder => "文件夹",
        }
    }
}

/// 持久化应用配置（保存于 `config.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub roots: Vec<LibraryRoot>,
    pub ffmpeg_path: Option<String>,
    pub cover_frame_ratio: f64,
    pub cover_width: u32,
    pub auto_cover: bool,
    pub title_overrides: HashMap<String, String>,
    pub watched: HashMap<String, u64>,
    pub recent: Vec<String>,
    pub window_width: i32,
    pub window_height: i32,
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    pub window_rect_px: Option<[i32; 4]>,
    pub window_maximized: bool,
    pub last_scan_unix: Option<u64>,
    pub cache_version: u32,
    pub card_size: CardSize,
    pub sort_field: SortField,
    pub sort_desc: bool,
    pub failed_covers: HashMap<String, String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            ffmpeg_path: None,
            cover_frame_ratio: 0.33,
            cover_width: 480,
            auto_cover: true,
            title_overrides: HashMap::new(),
            watched: HashMap::new(),
            recent: Vec::new(),
            window_width: 1360,
            window_height: 860,
            window_x: None,
            window_y: None,
            window_rect_px: None,
            window_maximized: true,
            last_scan_unix: None,
            cache_version: CURRENT_CACHE_VERSION,
            card_size: CardSize::Medium,
            sort_field: SortField::Title,
            sort_desc: false,
            failed_covers: HashMap::new(),
        }
    }
}

/// 一个媒体库根目录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryRoot {
    pub path: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "now_unix_secs")]
    pub added_unix: u64,
}

fn default_true() -> bool {
    true
}

impl LibraryRoot {
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: clean_absolute_path(path.as_ref()),
            enabled: true,
            added_unix: now_unix_secs(),
        }
    }

    pub fn name(&self) -> &str {
        folder_display_name(&self.path)
    }
}

/// 单条视频文件记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaFile {
    pub full_path: String,
    pub file_name: String,
    pub folder_path: String,
    pub root_path: String,
    pub show_title: Option<String>,
    pub episode_title: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub special_number: Option<u32>,
    pub is_special: bool,
    pub release_group: Option<String>,
    pub size_bytes: u64,
    pub modified_unix: u64,
}

impl MediaFile {
    /// 生成面向界面展示的集标题（优先本集标题，其次清理后的文件名，最后「第 N 集」）。
    pub fn display_name(&self) -> String {
        chinese::to_simplified(&self.compute_display_name())
    }

    fn compute_display_name(&self) -> String {
        if let Some(ref title) = self.episode_title {
            if !title.trim().is_empty() {
                return title.clone();
            }
        }
        if self.is_special {
            if let Some(num) = self.special_number {
                if num > 0 {
                    return format!("特别篇 {num}");
                }
            }
        }

        let stem = file_stem_str(&self.file_name);
        let stripped = strip_bracket_tags(stem);
        let trimmed = trim_show_prefix(&stripped, self.show_title.as_deref());
        let cleaned = if only_episode_code_re().is_match(&trimmed) {
            String::new()
        } else {
            trimmed
        };

        if cleaned.chars().count() >= 2 {
            return cleaned;
        }
        if let Some(ep) = self.episode {
            if ep > 0 {
                return format!("第 {ep} 集");
            }
        }
        stem.to_string()
    }

    /// 集数徽章文本（如 `E01`、`SP1`、`—`）。
    pub fn episode_label(&self) -> String {
        if self.is_special {
            match self.special_number {
                Some(n) if n > 0 => format!("SP{n}"),
                _ => "SP".to_string(),
            }
        } else {
            match self.episode {
                Some(n) if n > 0 => format!("E{n:02}"),
                _ => "—".to_string(),
            }
        }
    }

    /// 季与集组合标识（如 `S2 E05`）。
    pub fn season_episode_label(&self) -> String {
        let ep = self.episode_label();
        match self.season {
            Some(s) if s > 0 => format!("S{s} {ep}"),
            _ => ep,
        }
    }

    /// 人类可读的文件体积。
    pub fn size_text(&self) -> String {
        let mb = (self.size_bytes as f64) / (1024.0 * 1024.0);
        if mb >= 1024.0 {
            format!("{:.2} GB", mb / 1024.0)
        } else {
            format!("{:.1} MB", mb)
        }
    }
}

/// 归组后的一部作品（系列）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Series {
    pub key: String,
    pub title: String,
    pub original_title: String,
    pub root_path: String,
    pub folder_path: String,
    pub files: Vec<MediaFile>,
    pub cover_path: Option<String>,
    pub season_label: String,
}

impl Series {
    pub fn first_file(&self) -> Option<&MediaFile> {
        self.files.first()
    }

    /// 副标题：集数 + 所在目录名（若目录名与标题等价或为散装根目录文件，则仅显示集数）。
    pub fn subtitle(&self) -> String {
        let count = self.files.len();
        if eq_path(&self.folder_path, &self.root_path) {
            return format!("{count} 集");
        }
        let dir_name = chinese::to_simplified(folder_display_name(&self.folder_path));
        if squash_key(&dir_name) == squash_key(&self.title) {
            format!("{count} 集")
        } else {
            format!("{count} 集 · {dir_name}")
        }
    }
}

/// 磁盘扫描缓存文件结构（保存于 `library.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryCache {
    pub version: u32,
    pub series: Vec<Series>,
}

fn only_episode_code_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?i)s?\d{1,3}(?:ep?)?\d{0,4}(?:v\d+)?$").expect("valid episode code regex")
    })
}

fn strip_bracket_tags(name: &str) -> String {
    let mut buf = String::with_capacity(name.len());
    let mut depth: u32 = 0;
    for ch in name.chars() {
        match ch {
            '[' | '【' => depth += 1,
            ']' | '】' => depth = depth.saturating_sub(1),
            _ if depth == 0 => buf.push(ch),
            _ => {}
        }
    }
    let parts: Vec<&str> = buf
        .split([' ', '_', '.', '-', '·'])
        .filter(|s| !s.is_empty())
        .collect();
    parts.join(" ")
}

fn trim_show_prefix(text: &str, prefix: Option<&str>) -> String {
    let prefix = match prefix {
        Some(p) if !p.trim().is_empty() && !text.is_empty() => p,
        _ => return text.to_string(),
    };

    let simp_text = chinese::to_simplified(text);
    let simp_prefix = chinese::to_simplified(prefix);
    let prefix_norm: Vec<char> = simp_prefix.chars().filter_map(normalize_cmp_char).collect();
    if prefix_norm.is_empty() {
        return simp_text;
    }

    let mut pi = 0usize;
    let mut cut_byte = simp_text.len();

    for (byte_idx, ch) in simp_text.char_indices() {
        let Some(nc) = normalize_cmp_char(ch) else {
            continue;
        };
        if pi >= prefix_norm.len() {
            cut_byte = byte_idx;
            break;
        }
        if nc != prefix_norm[pi] {
            return simp_text;
        }
        pi += 1;
    }

    if pi < prefix_norm.len() {
        return simp_text;
    }

    simp_text[cut_byte..]
        .trim_matches(|c: char| {
            matches!(c, ' ' | '-' | '_' | '·' | '—' | '–' | ':' | '：')
        })
        .to_string()
}

fn normalize_cmp_char(c: char) -> Option<char> {
    if c.is_alphanumeric() {
        c.to_lowercase().next()
    } else {
        None
    }
}

/// 去除空白与标点并转为小写，用于判断目录名与作品名是否等价。
pub fn squash_key(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

/// 提取文件名主体（不含最后一个扩展名）。
pub fn file_stem_str(file_name: &str) -> &str {
    match file_name.rfind('.') {
        Some(idx) if idx > 0 => &file_name[..idx],
        _ => file_name,
    }
}

/// 提取目录末级名称，盘符根目录则返回原路径。
pub fn folder_display_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return path;
    }
    match trimmed.rfind(['\\', '/']) {
        Some(idx) if idx + 1 < trimmed.len() => &trimmed[idx + 1..],
        _ => trimmed,
    }
}

/// 将路径规范为不含 `\\?\` 前缀、折叠 `.` 与 `..` 的绝对路径字符串。
pub fn clean_absolute_path(path: &Path) -> String {
    let raw = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };

    let raw_str = raw.to_string_lossy();
    let stripped = if let Some(rest) = raw_str.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw_str.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw_str.into_owned()
    };

    let mut normalized = PathBuf::new();
    for comp in Path::new(&stripped).components() {
        match comp {
            Component::Prefix(p) => normalized.push(p.as_os_str()),
            Component::RootDir => normalized.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(seg) => normalized.push(seg),
        }
    }
    normalized.to_string_lossy().into_owned()
}

/// 去除目录末尾分隔符并用于键对比。
pub fn normalize_dir_key(path: &str) -> String {
    let trimmed = clean_absolute_path(Path::new(path));
    trimmed.trim_end_matches(['\\', '/']).to_string()
}

/// 路径相等比较（忽略末尾分隔符；Windows 下大小写不敏感）。
pub fn eq_path(a: &str, b: &str) -> bool {
    let ta = a.trim_end_matches(['\\', '/']);
    let tb = b.trim_end_matches(['\\', '/']);
    if cfg!(windows) {
        ta.to_lowercase() == tb.to_lowercase()
    } else {
        ta == tb
    }
}

/// 判断 `child` 是否与 `parent` 相同或位于其子目录下（规范化后按路径段比较）。
pub fn is_subpath_or_eq(child: &str, parent: &str) -> bool {
    let nc = normalize_dir_key(child);
    let np = normalize_dir_key(parent);
    if nc.is_empty() || np.is_empty() {
        return false;
    }
    if eq_path(&nc, &np) {
        return true;
    }
    let mut child_it = Path::new(&nc).components();
    for p_comp in Path::new(&np).components() {
        let Some(c_comp) = child_it.next() else {
            return false;
        };
        let ps = p_comp.as_os_str().to_string_lossy();
        let cs = c_comp.as_os_str().to_string_lossy();
        let matched = if cfg!(windows) {
            ps.to_lowercase() == cs.to_lowercase()
        } else {
            ps == cs
        };
        if !matched {
            return false;
        }
    }
    true
}

/// 生成用于 HashMap 的规范化路径键。
pub fn path_map_key(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    if cfg!(windows) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_string()
    }
}

/// 当前 UTC Unix 秒级时间戳。
pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 将 `SystemTime` 转为 UTC Unix 秒级时间戳。
pub fn system_time_to_unix(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser;

    #[test]
    fn display_name_strips_trailing_punctuation_after_show_title() {
        let file_name = "[ANi] 轉生哥布林有問題嗎？ - 11 [1080P][Baha][WEB-DL][AAC AVC][CHT].mp4";
        let parsed = parser::parse_file_name(file_name);
        let media = MediaFile {
            full_path: format!(r"D:\Anime\{file_name}"),
            file_name: file_name.to_string(),
            folder_path: r"D:\Anime".to_string(),
            root_path: r"D:\Anime".to_string(),
            show_title: chinese::to_simplified_opt(parsed.show_title.as_deref()),
            episode_title: chinese::to_simplified_opt(parsed.episode_title.as_deref()),
            season: parsed.season,
            episode: parsed.episode,
            special_number: parsed.special_number,
            is_special: parsed.is_special,
            release_group: parsed.release_group,
            size_bytes: 0,
            modified_unix: 0,
        };
        assert_eq!(media.episode, Some(11));
        assert_eq!(media.display_name(), "第 11 集");
    }

    #[test]
    fn trim_show_prefix_handles_punctuation_and_plain_titles() {
        assert_eq!(
            trim_show_prefix("轉生哥布林有問題嗎？ 11", Some("转生哥布林有问题吗?")),
            "11"
        );
        assert_eq!(
            trim_show_prefix("轉生哥布林有問題嗎？", Some("转生哥布林有问题吗?")),
            ""
        );
        assert_eq!(
            trim_show_prefix("干物妹！小埋！ 03 小埋的日常", Some("干物妹!小埋!")),
            "03 小埋的日常"
        );
    }
}
