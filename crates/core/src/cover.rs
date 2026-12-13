//! 调用外部 `ffmpeg` / `ffprobe` 抽取视频封面帧。

use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread;
use std::time::{Duration, Instant};

use crate::models::{clean_absolute_path, path_map_key};

const FFMPEG_EXE: &str = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
const FFPROBE_EXE: &str = if cfg!(windows) {
    "ffprobe.exe"
} else {
    "ffprobe"
};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

fn lock_for_path(path: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Weak<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let key = path_map_key(path);
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.get(&key).and_then(Weak::upgrade) {
        return existing;
    }
    if guard.len() > 256 {
        guard.retain(|_, v| v.strong_count() > 0);
    }
    let lock = Arc::new(Mutex::new(()));
    guard.insert(key, Arc::downgrade(&lock));
    lock
}

/// 封面提取服务（不可变，可安全跨线程共享）。
#[derive(Debug, Clone)]
pub struct CoverService {
    ffmpeg_path: Option<PathBuf>,
    ffprobe_path: Option<PathBuf>,
}

impl CoverService {
    pub fn new(configured_ffmpeg: Option<&str>) -> Self {
        let ffmpeg_path = locate_executable(configured_ffmpeg, FFMPEG_EXE);
        let sibling_probe = ffmpeg_path
            .as_ref()
            .and_then(|p| p.parent())
            .map(|dir| dir.join(FFPROBE_EXE))
            .filter(|p| p.is_file());
        let ffprobe_path = sibling_probe.or_else(|| locate_executable(None, FFPROBE_EXE));
        Self {
            ffmpeg_path,
            ffprobe_path,
        }
    }

    pub fn is_available(&self) -> bool {
        self.ffmpeg_path.is_some()
    }

    pub fn ffmpeg_path(&self) -> Option<&Path> {
        self.ffmpeg_path.as_deref()
    }

    pub fn ffprobe_path(&self) -> Option<&Path> {
        self.ffprobe_path.as_deref()
    }

    /// 探测视频总时长（秒）；失败或时长过短返回 `None`。
    pub fn probe_duration(&self, video_path: &Path, cancel: &AtomicBool) -> Option<f64> {
        let probe = self.ffprobe_path.as_ref()?;
        let args = [
            "-v".to_string(),
            "error".to_string(),
            "-show_entries".to_string(),
            "format=duration".to_string(),
            "-of".to_string(),
            "default=noprint_wrappers=1:nokey=1".to_string(),
            video_path.to_string_lossy().into_owned(),
        ];
        let stdout = run_process(probe, &args, Duration::from_secs(20), cancel)?;
        let secs: f64 = stdout.trim().parse().ok()?;
        if secs.is_finite() && secs > 1.0 {
            Some(secs)
        } else {
            None
        }
    }

    /// 抽取单帧封面并原子替换写入 `output_jpg`。
    ///
    /// `variant = 0` 使用默认比例（如 33%）与回退时间点；
    /// `variant > 0` 按黄金分割比在时间轴上跳跃，保证重复刷新能够切换画面。
    pub fn extract_cover(
        &self,
        video_path: &Path,
        output_jpg: &Path,
        width: u32,
        ratio: f64,
        variant: u32,
        cancel: &AtomicBool,
    ) -> bool {
        let Some(ref ffmpeg) = self.ffmpeg_path else {
            return false;
        };

        let full_output = clean_absolute_path(output_jpg);
        let output_path = PathBuf::from(&full_output);
        if let Some(parent) = output_path.parent() {
            if fs::create_dir_all(parent).is_err() {
                return false;
            }
        }

        let file_lock = lock_for_path(&full_output);
        let _guard = file_lock.lock().unwrap_or_else(|e| e.into_inner());
        if cancel.load(Ordering::Relaxed) {
            return false;
        }

        let duration = self.probe_duration(video_path, cancel);
        let candidates = build_candidate_timestamps(duration, ratio, variant);
        let width = width.max(120);

        for ts in candidates {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let tmp = PathBuf::from(format!("{full_output}.{}-{seq}.tmp.jpg", std::process::id()));
            let ok = try_extract_at(ffmpeg, video_path, &tmp, ts, width, cancel)
                && fs::metadata(&tmp).map(|m| m.len() > 1024).unwrap_or(false);

            if ok {
                if replace_file(&tmp, &output_path).is_ok() {
                    return true;
                }
            }
            let _ = fs::remove_file(&tmp);
        }

        false
    }
}

/// 生成待尝试的抽帧时间点（秒）。
pub fn build_candidate_timestamps(duration: Option<f64>, ratio: f64, variant: u32) -> Vec<f64> {
    let mut raw = Vec::with_capacity(4);
    match duration {
        Some(dur) if dur.is_finite() && dur > 1.0 => {
            if variant == 0 {
                let clamped = ratio.clamp(0.05, 0.90);
                raw.push((dur * clamped).max(1.0));
                raw.push((dur * 0.15).max(1.0));
                raw.push((dur * 0.50).max(0.5));
                raw.push(3.0);
            } else {
                let offset = ((variant as f64) * 0.381_966_011_25) % 0.8;
                let max_ts = (dur - 0.5).max(0.5);
                for k in 0..4 {
                    let frac = 0.1 + ((offset + (k as f64) * 0.25) % 0.8);
                    raw.push((dur * frac).clamp(0.5, max_ts));
                }
            }
        }
        _ => {
            if variant == 0 {
                raw.push(5.0);
                raw.push(1.0);
            } else {
                let base = 5.0 + ((variant % 10) as f64) * 12.0;
                raw.push(base);
                raw.push(5.0);
                raw.push(1.0);
            }
        }
    }

    let mut deduped: Vec<f64> = Vec::with_capacity(raw.len());
    for ts in raw {
        if !deduped.iter().any(|&prev| (prev - ts).abs() < 0.05) {
            deduped.push(ts);
        }
    }
    deduped
}

fn try_extract_at(
    ffmpeg: &Path,
    video_path: &Path,
    output_path: &Path,
    seconds: f64,
    width: u32,
    cancel: &AtomicBool,
) -> bool {
    let args = [
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-nostdin".to_string(),
        "-ss".to_string(),
        format!("{seconds:.3}"),
        "-i".to_string(),
        video_path.to_string_lossy().into_owned(),
        "-frames:v".to_string(),
        "1".to_string(),
        "-vf".to_string(),
        format!("scale={width}:-2"),
        "-q:v".to_string(),
        "4".to_string(),
        "-y".to_string(),
        output_path.to_string_lossy().into_owned(),
    ];
    run_process(ffmpeg, &args, Duration::from_secs(45), cancel).is_some() && output_path.is_file()
}

fn run_process(
    exe: &Path,
    args: &[String],
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<String> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().ok()?;
    let stdout_pipe = child.stdout.take();
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let started = Instant::now();
    let status = loop {
        if cancel.load(Ordering::Relaxed) || started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return None;
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => thread::sleep(Duration::from_millis(25)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    };

    let bytes = reader.join().unwrap_or_default();
    if !status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

pub(crate) fn replace_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            if dst.exists() {
                let _ = fs::remove_file(dst);
                fs::rename(src, dst).or(Err(first_err))
            } else {
                Err(first_err)
            }
        }
    }
}

/// 按「用户指定路径 → PATH 环境变量 → 常见安装目录」顺序查找可执行文件。
pub fn locate_executable(configured: Option<&str>, exe_name: &str) -> Option<PathBuf> {
    if let Some(raw) = configured {
        let trimmed = raw.trim().trim_matches('"');
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
            if p.is_dir() {
                let candidate = p.join(exe_name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    for dir in common_ffmpeg_dirs() {
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}

fn common_ffmpeg_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = env::current_exe() {
        if let Some(base) = exe.parent() {
            dirs.push(base.to_path_buf());
            dirs.push(base.join("ffmpeg"));
        }
    }
    if cfg!(windows) {
        dirs.push(PathBuf::from(r"D:\Tools\ffmpeg"));
        dirs.push(PathBuf::from(r"C:\ffmpeg\bin"));
        dirs.push(PathBuf::from(r"D:\ffmpeg\bin"));
        dirs.push(PathBuf::from(r"C:\Program Files\ffmpeg\bin"));
        if let Some(local) = env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join("ffmpeg"));
        }
    }
    dirs
}
