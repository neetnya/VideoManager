//! 便携式本地存储：优先将配置、缓存与封面存放在可执行文件同级目录，
//! 若程序目录只读则回退至 `%LOCALAPPDATA%\VideoManager`。

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use crate::cover::replace_file;
use crate::hash;
use crate::models::{
    clean_absolute_path, now_unix_secs, path_map_key, AppConfig, LibraryCache, Series,
    CURRENT_CACHE_VERSION,
};

static WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

pub struct AppStorage {
    data_dir: PathBuf,
    cover_dir: PathBuf,
    config_lock: Mutex<()>,
    cache_lock: Mutex<()>,
}

impl AppStorage {
    pub fn open(preferred_dir: Option<PathBuf>) -> Self {
        let preferred = preferred_dir.unwrap_or_else(default_portable_dir);
        let preferred_covers = preferred.join("covers");
        if try_prepare_dir(&preferred, &preferred_covers) {
            return Self {
                data_dir: preferred,
                cover_dir: preferred_covers,
                config_lock: Mutex::new(()),
                cache_lock: Mutex::new(()),
            };
        }

        let fallback = fallback_data_dir();
        let fallback_covers = fallback.join("covers");
        let _ = try_prepare_dir(&fallback, &fallback_covers);
        Self {
            data_dir: fallback,
            cover_dir: fallback_covers,
            config_lock: Mutex::new(()),
            cache_lock: Mutex::new(()),
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn cover_dir(&self) -> &Path {
        &self.cover_dir
    }

    pub fn config_file(&self) -> PathBuf {
        self.data_dir.join("config.json")
    }

    pub fn cache_file(&self) -> PathBuf {
        self.data_dir.join("library.json")
    }

    /// 读取 `config.json`；缺失或解析失败时返回默认配置（损坏的非空文件会先备份为 `.bak`）。
    pub fn load_config(&self) -> AppConfig {
        let _guard = self.config_lock.lock().unwrap_or_else(|e| e.into_inner());
        let path = self.config_file();
        let Ok(bytes) = fs::read(&path) else {
            return AppConfig::default();
        };
        let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
        if slice.iter().all(|b| b.is_ascii_whitespace()) {
            return AppConfig::default();
        }
        match serde_json::from_slice(slice) {
            Ok(cfg) => cfg,
            Err(_) => {
                backup_corrupt_file(&path);
                AppConfig::default()
            }
        }
    }

    /// 原子写入 `config.json`。
    pub fn save_config(&self, config: &AppConfig) {
        let _guard = self.config_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(json) = serde_json::to_string_pretty(config) else {
            return;
        };
        let _ = write_atomic(&self.config_file(), json.as_bytes());
    }

    /// 读取扫描缓存；版本不匹配或损坏时返回空列表。
    pub fn load_cache(&self) -> Vec<Series> {
        let _guard = self.cache_lock.lock().unwrap_or_else(|e| e.into_inner());
        let path = self.cache_file();
        let Ok(text) = fs::read_to_string(&path) else {
            return Vec::new();
        };
        match serde_json::from_str::<LibraryCache>(&text) {
            Ok(cache) if cache.version == CURRENT_CACHE_VERSION => cache.series,
            _ => {
                let _ = fs::remove_file(&path);
                Vec::new()
            }
        }
    }

    /// 原子写入扫描缓存。
    pub fn save_cache(&self, series: &[Series]) {
        let payload = LibraryCache {
            version: CURRENT_CACHE_VERSION,
            series: series.to_vec(),
        };
        let _guard = self.cache_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(json) = serde_json::to_string_pretty(&payload) else {
            return;
        };
        let _ = write_atomic(&self.cache_file(), json.as_bytes());
    }

    pub fn clear_cache(&self) {
        let _guard = self.cache_lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = fs::remove_file(self.cache_file());
    }

    /// 按规范化作品键的 SHA-256 前 20 位生成封面缓存路径（Windows 下忽略大小写差异）。
    pub fn cover_path_for(&self, series_key: &str) -> PathBuf {
        let norm_key = path_map_key(series_key);
        let name = format!("{}.jpg", hash::short_hex(norm_key.as_bytes(), 20));
        self.cover_dir.join(name)
    }

    /// 清空全部已缓存封面（保留非 jpg 文件）。
    pub fn clear_covers(&self) {
        let Ok(entries) = fs::read_dir(&self.cover_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .and_then(|s| s.to_str())
                .map_or(false, |e| e.eq_ignore_ascii_case("jpg"))
            {
                let _ = fs::remove_file(path);
            }
        }
    }

    /// 统计封面缓存张数与总字节数。
    pub fn cover_cache_stats(&self) -> (usize, u64) {
        let Ok(entries) = fs::read_dir(&self.cover_dir) else {
            return (0, 0);
        };
        let mut count = 0usize;
        let mut bytes = 0u64;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            if !lower.ends_with(".jpg") || lower.contains(".tmp.") {
                continue;
            }
            count += 1;
            if let Ok(meta) = entry.metadata() {
                bytes = bytes.saturating_add(meta.len());
            }
        }
        (count, bytes)
    }

    /// 清理不再被任何作品引用的孤儿封面，跳过正在写入或最近 `min_age` 内修改的文件。
    pub fn prune_unused_covers(&self, keep_paths: &[PathBuf], min_age: Duration) -> usize {
        let Ok(entries) = fs::read_dir(&self.cover_dir) else {
            return 0;
        };
        let keep: HashSet<String> = keep_paths
            .iter()
            .map(|p| path_map_key(&clean_absolute_path(p)))
            .collect();
        let cutoff = SystemTime::now().checked_sub(min_age);

        let mut removed = 0usize;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            if !lower.ends_with(".jpg") || lower.contains(".tmp.") {
                continue;
            }
            let path = entry.path();
            let key = path_map_key(&clean_absolute_path(&path));
            if keep.contains(&key) {
                continue;
            }
            if let (Some(limit), Ok(meta)) = (cutoff, entry.metadata()) {
                if let Ok(modified) = meta.modified() {
                    if modified > limit {
                        continue;
                    }
                }
            }
            if fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        removed
    }
}

fn default_portable_dir() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn fallback_data_dir() -> PathBuf {
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local).join("VideoManager");
    }
    env::temp_dir().join("VideoManager")
}

fn try_prepare_dir(data_dir: &Path, cover_dir: &Path) -> bool {
    if fs::create_dir_all(data_dir).is_err() || fs::create_dir_all(cover_dir).is_err() {
        return false;
    }
    let probe = data_dir.join(format!(".write-test-{}", std::process::id()));
    if fs::write(&probe, b"").is_err() {
        return false;
    }
    let _ = fs::remove_file(&probe);
    true
}

fn backup_corrupt_file(path: &Path) {
    let ts = now_unix_secs();
    let seq = WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let backup = PathBuf::from(format!("{}.{ts}-{seq}.bak", path.to_string_lossy()));
    if fs::rename(path, &backup).is_err() {
        let _ = fs::copy(path, &backup);
    }
}

fn write_atomic(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = PathBuf::from(format!(
        "{}.{}-{seq}.tmp",
        target.to_string_lossy(),
        std::process::id()
    ));
    fs::write(&tmp, bytes)?;
    let res = replace_file(&tmp, target);
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}
