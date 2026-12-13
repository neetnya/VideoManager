//! 媒体目录递归扫描、归组、标题合并与集数排序。

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

use crate::chinese;
use crate::models::{
    eq_path, folder_display_name, normalize_dir_key, path_map_key, system_time_to_unix,
    LibraryRoot, MediaFile, Series,
};
use crate::natural::{compare_natural, compare_str_ci};
use crate::parser::{self, ParsedName};

const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "avi", "ts", "m2ts", "wmv", "mov", "flv", "webm", "m4v", "rmvb", "rm", "mpg",
    "mpeg", "vob", "ogv", "3gp", "divx", "asf", "f4v",
];

/// 扫描进度回报。
#[derive(Debug, Clone)]
pub struct ScanProgress {
    pub message: String,
    pub done: usize,
    pub total: usize,
}

/// 扫描结果。
#[derive(Debug, Clone)]
pub struct ScanResult {
    pub series: Vec<Series>,
    pub file_count: usize,
    pub skipped: usize,
    pub skipped_links: usize,
    pub offline_roots: Vec<String>,
    pub elapsed: Duration,
    pub cancelled: bool,
}

/// 根据扩展名判断路径是否为支持的视频文件。
pub fn is_video_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    VIDEO_EXTENSIONS.contains(&lower.as_str())
}

/// 扫描所有已启用的媒体根目录并按「作品 → 季 → 集」整理。
pub fn scan_roots<F>(roots: &[LibraryRoot], cancel: &AtomicBool, mut on_progress: F) -> ScanResult
where
    F: FnMut(ScanProgress),
{
    let started = Instant::now();
    let active: Vec<&LibraryRoot> = roots.iter().filter(|r| r.enabled).collect();
    let total = active.len();

    let mut groups: HashMap<String, GroupBuilder> = HashMap::new();
    let mut file_count = 0usize;
    let mut skipped = 0usize;
    let mut skipped_links = 0usize;
    let mut offline_roots = Vec::new();

    for (idx, root) in active.iter().enumerate() {
        if cancel.load(AtomicOrdering::Relaxed) {
            return ScanResult {
                series: Vec::new(),
                file_count,
                skipped,
                skipped_links,
                offline_roots,
                elapsed: started.elapsed(),
                cancelled: true,
            };
        }

        on_progress(ScanProgress {
            message: format!("正在扫描 {} …", root.name()),
            done: idx + 1,
            total,
        });

        let root_dir = PathBuf::from(&root.path);
        if !root_dir.is_dir() {
            offline_roots.push(root.path.clone());
            continue;
        }

        let normalized_root = normalize_dir_key(&root.path);
        let mut stack = vec![root_dir];

        while let Some(dir) = stack.pop() {
            if cancel.load(AtomicOrdering::Relaxed) {
                return ScanResult {
                    series: Vec::new(),
                    file_count,
                    skipped,
                    skipped_links,
                    offline_roots,
                    elapsed: started.elapsed(),
                    cancelled: true,
                };
            }

            let entries = match fs::read_dir(&dir) {
                Ok(rd) => rd,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };

            for entry_res in entries {
                if cancel.load(AtomicOrdering::Relaxed) {
                    break;
                }
                let entry = match entry_res {
                    Ok(e) => e,
                    Err(_) => {
                        skipped += 1;
                        continue;
                    }
                };
                let file_type = match entry.file_type() {
                    Ok(ft) => ft,
                    Err(_) => {
                        skipped += 1;
                        continue;
                    }
                };
                if file_type.is_symlink() {
                    skipped_links += 1;
                    continue;
                }

                let path = entry.path();
                let meta = match entry.metadata() {
                    Ok(m) => m,
                    Err(_) => {
                        skipped += 1;
                        continue;
                    }
                };
                if is_system_entry(&meta) {
                    continue;
                }

                if file_type.is_dir() {
                    stack.push(path);
                } else if file_type.is_file() && is_video_path(&path) {
                    file_count += 1;
                    add_file(&path, &meta, root, &normalized_root, &mut groups);
                }
            }
        }
    }

    if cancel.load(AtomicOrdering::Relaxed) {
        return ScanResult {
            series: Vec::new(),
            file_count,
            skipped,
            skipped_links,
            offline_roots,
            elapsed: started.elapsed(),
            cancelled: true,
        };
    }

    let mut raw_groups: Vec<GroupBuilder> = groups.into_values().collect();
    raw_groups.sort_by(|a, b| compare_str_ci(&a.key, &b.key));
    let merged = merge_by_title(raw_groups);

    let mut series = Vec::with_capacity(merged.len());
    for g in merged {
        let mut item = g.into_series();
        if item.files.is_empty() {
            continue;
        }
        item.files.sort_by(compare_media_files);
        item.season_label = compute_season_label(&item.files);
        series.push(item);
    }

    series.sort_by(|a, b| {
        compare_str_ci(&a.title, &b.title)
            .then_with(|| compare_natural(&a.folder_path, &b.folder_path))
    });

    on_progress(ScanProgress {
        message: format!("扫描完成：{} 部作品，{} 个视频", series.len(), file_count),
        done: total.max(1),
        total: total.max(1),
    });

    ScanResult {
        series,
        file_count,
        skipped,
        skipped_links,
        offline_roots,
        elapsed: started.elapsed(),
        cancelled: false,
    }
}

#[cfg(windows)]
fn is_system_entry(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x0000_0004;
    (meta.file_attributes() & FILE_ATTRIBUTE_SYSTEM) != 0
}

#[cfg(not(windows))]
fn is_system_entry(_meta: &fs::Metadata) -> bool {
    false
}

fn add_file(
    file: &Path,
    meta: &fs::Metadata,
    root: &LibraryRoot,
    normalized_root: &str,
    groups: &mut HashMap<String, GroupBuilder>,
) {
    let folder = file
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.path.clone());
    let file_name = file
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parsed = parser::parse_file_name(&file_name);

    // 跳过季子目录（S2 / Season 3 / 第二季）及特典子目录（Extras / Specials / SP / 特典等），定位到作品主目录
    let mut show_folder = folder.clone();
    let mut folder_season = None;
    let mut folder_is_special = false;
    while !eq_path(&normalize_dir_key(&show_folder), normalized_root) {
        let dir_name = folder_display_name(&show_folder);
        let Some(parent) = Path::new(&show_folder).parent() else {
            break;
        };
        let parent_str = parent.to_string_lossy().into_owned();
        if parent_str.is_empty() || eq_path(&parent_str, &show_folder) {
            break;
        }
        if let Some(season) = parser::parse_season_folder(dir_name) {
            if folder_season.is_none() {
                folder_season = Some(season);
            }
            show_folder = parent_str;
        } else if is_extra_subfolder(dir_name)
            && !eq_path(&normalize_dir_key(&parent_str), normalized_root)
        {
            folder_is_special = true;
            show_folder = parent_str;
        } else {
            break;
        }
    }

    let normalized_show = normalize_dir_key(&show_folder);
    let is_root_level = eq_path(&normalized_show, normalized_root);
    let show_name = {
        let n = folder_display_name(&show_folder);
        if n.trim().is_empty() {
            root.name()
        } else {
            n
        }
    };

    let mut title = choose_title(show_name, parsed.show_title.as_deref(), is_root_level);
    if title.is_empty() {
        title = show_name.to_string();
    }

    let key = if is_root_level {
        format!("{normalized_root}\\::{}", normalize_title(&title))
    } else {
        normalized_show
    };
    let map_key = path_map_key(&key);

    let group = groups.entry(map_key).or_insert_with(|| GroupBuilder {
        key,
        root_path: root.path.clone(),
        folder_path: if is_root_level {
            root.path.clone()
        } else {
            show_folder
        },
        files: Vec::new(),
        titles: HashMap::new(),
    });

    *group.titles.entry(title).or_insert(0) += 1;
    let season = parsed.season.or(folder_season);
    group.files.push(build_media(
        file,
        &file_name,
        meta,
        root,
        &parsed,
        season,
        folder_is_special,
        folder,
    ));
}

fn is_extra_subfolder(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "extra"
            | "extras"
            | "special"
            | "specials"
            | "sp"
            | "sps"
            | "ova"
            | "ovas"
            | "oad"
            | "oads"
            | "bonus"
            | "featurettes"
            | "ncop"
            | "nced"
            | "oped"
            | "pv"
            | "cm"
            | "menu"
            | "menus"
            | "特典"
            | "映像特典"
            | "番外"
            | "番外篇"
            | "花絮"
            | "预告"
    )
}

#[allow(clippy::too_many_arguments)]
fn build_media(
    file: &Path,
    file_name: &str,
    meta: &fs::Metadata,
    root: &LibraryRoot,
    parsed: &ParsedName,
    season: Option<u32>,
    folder_is_special: bool,
    folder_path: String,
) -> MediaFile {
    let modified_unix = meta.modified().map(system_time_to_unix).unwrap_or(0);
    MediaFile {
        full_path: file.to_string_lossy().into_owned(),
        file_name: file_name.to_string(),
        folder_path,
        root_path: root.path.clone(),
        show_title: chinese::to_simplified_opt(parsed.show_title.as_deref()),
        episode_title: chinese::to_simplified_opt(parsed.episode_title.as_deref()),
        season,
        episode: parsed.episode,
        special_number: parsed.special_number,
        is_special: parsed.is_special || folder_is_special,
        release_group: parsed.release_group.clone(),
        size_bytes: meta.len(),
        modified_unix,
    }
}

fn choose_title(folder_name: &str, parsed_title: Option<&str>, folder_is_root: bool) -> String {
    let folder = folder_name.trim();
    let folder = if folder.is_empty() { "未命名" } else { folder };
    let chosen = match parsed_title.map(str::trim).filter(|s| !s.is_empty()) {
        None => folder,
        Some(pt) if folder_is_root => pt,
        Some(_) if parser::contains_cjk(folder) || folder.chars().count() >= 12 => folder,
        Some(pt) if pt.chars().count() > folder.chars().count() + 2 => pt,
        Some(_) => folder,
    };
    chinese::to_simplified(chosen)
}

fn merge_by_title(groups: Vec<GroupBuilder>) -> Vec<GroupBuilder> {
    let mut by_root: HashMap<String, HashMap<String, GroupBuilder>> = HashMap::new();

    for mut g in groups {
        let root_key = path_map_key(&g.root_path);
        let norm_title = normalize_title(&g.best_title());
        let buckets = by_root.entry(root_key).or_default();

        match buckets.get_mut(&norm_title) {
            None => {
                buckets.insert(norm_title, g);
            }
            Some(target) => {
                if g.files.len() > target.files.len() {
                    g.files.append(&mut target.files);
                    for (k, v) in target.titles.drain() {
                        *g.titles.entry(k).or_insert(0) += v;
                    }
                    *target = g;
                } else {
                    target.files.append(&mut g.files);
                    for (k, v) in g.titles.drain() {
                        *target.titles.entry(k).or_insert(0) += v;
                    }
                }
            }
        }
    }

    by_root
        .into_values()
        .flat_map(|buckets| buckets.into_values())
        .filter(|g| !g.files.is_empty())
        .collect()
}

/// 统一繁简并剥离标点与空白，用于同作品归并。
pub fn normalize_title(title: &str) -> String {
    let simplified = chinese::to_simplified(title);
    let mut out = String::with_capacity(simplified.len());
    for ch in simplified.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

/// 单集排序：季号升序 → 正片优先于特别篇 → 集号升序 → 文件名自然排序。
pub fn compare_media_files(a: &MediaFile, b: &MediaFile) -> Ordering {
    let sa = a.season.unwrap_or(u32::MAX);
    let sb = b.season.unwrap_or(u32::MAX);
    if sa != sb {
        return sa.cmp(&sb);
    }
    if a.is_special != b.is_special {
        return if a.is_special {
            Ordering::Greater
        } else {
            Ordering::Less
        };
    }
    let ea = if a.is_special {
        a.special_number.or(a.episode)
    } else {
        a.episode
    }
    .unwrap_or(u32::MAX);
    let eb = if b.is_special {
        b.special_number.or(b.episode)
    } else {
        b.episode
    }
    .unwrap_or(u32::MAX);
    if ea != eb {
        return ea.cmp(&eb);
    }
    compare_natural(&a.file_name, &b.file_name)
}

/// 按当前文件列表生成季/集标签（如 `S1 · 12 集`、`S1–S3 · 36 集`）。
pub fn compute_season_label(files: &[MediaFile]) -> String {
    let seasons: BTreeSet<u32> = files.iter().filter_map(|f| f.season).filter(|&s| s > 0).collect();
    if seasons.is_empty() {
        return if files.is_empty() {
            String::new()
        } else {
            format!("{} 集", files.len())
        };
    }
    let first = *seasons.iter().next().unwrap();
    let last = *seasons.iter().next_back().unwrap();
    if first == last {
        format!("S{first} · {} 集", files.len())
    } else {
        format!("S{first}–S{last} · {} 集", files.len())
    }
}

struct GroupBuilder {
    key: String,
    root_path: String,
    folder_path: String,
    files: Vec<MediaFile>,
    titles: HashMap<String, usize>,
}

impl GroupBuilder {
    fn best_title(&self) -> String {
        if self.titles.is_empty() {
            let n = folder_display_name(&self.folder_path);
            return chinese::to_simplified(if n.trim().is_empty() { "未命名" } else { n });
        }
        let best = self
            .titles
            .iter()
            .min_by(|(ka, va), (kb, vb)| {
                vb.cmp(va)
                    .then_with(|| ka.chars().count().cmp(&kb.chars().count()))
                    .then_with(|| ka.cmp(kb))
            })
            .map(|(k, _)| k.as_str())
            .unwrap_or("未命名");
        chinese::to_simplified(best)
    }

    fn into_series(self) -> Series {
        let title = self.best_title();
        Series {
            key: self.key,
            original_title: title.clone(),
            title,
            root_path: self.root_path,
            folder_path: self.folder_path,
            files: self.files,
            cover_path: None,
            season_label: String::new(),
        }
    }
}
