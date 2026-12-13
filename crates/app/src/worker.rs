//! 后台工作线程调度：目录扫描、并发封面抽取、单卡重抓、缓存清理、
//! 回收站删除与封面磁盘异步预读。所有结果通过通道回传并触发 `WM_APP_EVENT`。

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use videomanager_core::cover::CoverService;
use videomanager_core::models::{path_map_key, LibraryRoot};
use videomanager_core::scanner::{self, ScanResult};
use videomanager_core::storage::AppStorage;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::util;

pub const WM_APP_EVENT: u32 = WM_APP + 1;

#[derive(Clone, Copy)]
pub struct SendHwnd(pub isize);

impl SendHwnd {
    pub fn from_hwnd(hwnd: HWND) -> Self {
        Self(hwnd.0 as isize)
    }

    pub fn notify(self) {
        if self.0 == 0 {
            return;
        }
        unsafe {
            let _ = PostMessageW(
                HWND(self.0 as *mut core::ffi::c_void),
                WM_APP_EVENT,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// 单个待抽取封面任务。
pub struct CoverJob {
    pub series_key: String,
    pub video_path: PathBuf,
    pub output_path: PathBuf,
}

/// 删除请求类型。
#[derive(Debug, Clone)]
pub enum DeleteTarget {
    Episode { display_name: String },
    Series { title: String },
}

/// 后台线程回传至 UI 线程的事件。
pub enum WorkerEvent {
    ScanProgress {
        gen: u64,
        message: String,
        done: usize,
        total: usize,
    },
    ScanFinished {
        gen: u64,
        result: ScanResult,
        prune_after: bool,
    },
    CoverExtracted {
        gen: u64,
        series_key: String,
        output_path: String,
        ok: bool,
        done: usize,
        total: usize,
    },
    CoverBatchFinished {
        gen: u64,
        failed: usize,
    },
    SingleCoverFinished {
        series_key: String,
        output_path: String,
        ok: bool,
    },
    CoversCleared,
    CoversPruned {
        removed: usize,
    },
    CoverCacheStats {
        count: usize,
        bytes: u64,
    },
    CoverBytesReady {
        path: String,
        revision: u32,
        bytes: Option<Vec<u8>>,
    },
    PlayFinished {
        display_name: String,
        ok: bool,
    },
    DeleteFinished {
        target: DeleteTarget,
        requested: Vec<String>,
        recyclable: bool,
        error_code: i32,
    },
}

pub struct WorkerHub {
    hwnd: SendHwnd,
    tx: mpsc::Sender<WorkerEvent>,
    rx: mpsc::Receiver<WorkerEvent>,
    scan_gen: Arc<AtomicU64>,
    scan_cancel: Arc<AtomicBool>,
    cover_gen: Arc<AtomicU64>,
    cover_cancel: Arc<AtomicBool>,
    io_inflight: Arc<Mutex<HashSet<(String, u32)>>>,
    io_queue: Arc<(Mutex<VecDeque<(String, u32)>>, std::sync::Condvar)>,
    io_shutdown: Arc<AtomicBool>,
}

impl WorkerHub {
    pub fn new(hwnd: HWND) -> Self {
        let send_hwnd = SendHwnd::from_hwnd(hwnd);
        let (tx, rx) = mpsc::channel();
        let io_inflight = Arc::new(Mutex::new(HashSet::new()));
        let io_queue = Arc::new((Mutex::new(VecDeque::<(String, u32)>::new()), std::sync::Condvar::new()));
        let io_shutdown = Arc::new(AtomicBool::new(false));

        // 固定 3 个轻量磁盘预读线程，避免滚动卡片墙时瞬间派生过多线程
        for _ in 0..3 {
            let queue = Arc::clone(&io_queue);
            let inflight = Arc::clone(&io_inflight);
            let shutdown = Arc::clone(&io_shutdown);
            let tx_clone = tx.clone();
            let _ = thread::Builder::new()
                .name("cover-reader".to_string())
                .spawn(move || {
                    let (lock, cv) = &*queue;
                    loop {
                        let task = {
                            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                            while guard.is_empty() && !shutdown.load(Ordering::Relaxed) {
                                guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                            }
                            if shutdown.load(Ordering::Relaxed) {
                                return;
                            }
                            guard.pop_front()
                        };
                        let Some((path, revision)) = task else {
                            continue;
                        };
                        let bytes = fs::read(&path).ok().filter(|b| !b.is_empty());
                        {
                            let mut set = inflight.lock().unwrap_or_else(|e| e.into_inner());
                            set.remove(&(path_map_key(&path), revision));
                        }
                        let _ = tx_clone.send(WorkerEvent::CoverBytesReady {
                            path,
                            revision,
                            bytes,
                        });
                        send_hwnd.notify();
                    }
                });
        }

        Self {
            hwnd: send_hwnd,
            tx,
            rx,
            scan_gen: Arc::new(AtomicU64::new(0)),
            scan_cancel: Arc::new(AtomicBool::new(false)),
            cover_gen: Arc::new(AtomicU64::new(0)),
            cover_cancel: Arc::new(AtomicBool::new(false)),
            io_inflight,
            io_queue,
            io_shutdown,
        }
    }

    pub fn drain_events(&self) -> Vec<WorkerEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            out.push(ev);
        }
        out
    }

    pub fn current_scan_gen(&self) -> u64 {
        self.scan_gen.load(Ordering::Relaxed)
    }

    pub fn current_cover_gen(&self) -> u64 {
        self.cover_gen.load(Ordering::Relaxed)
    }

    pub fn cancel_covers(&mut self) {
        self.cover_gen.fetch_add(1, Ordering::Relaxed);
        self.cover_cancel.store(true, Ordering::Relaxed);
    }

    pub fn cancel_all(&mut self) {
        self.scan_gen.fetch_add(1, Ordering::Relaxed);
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.cover_gen.fetch_add(1, Ordering::Relaxed);
        self.cover_cancel.store(true, Ordering::Relaxed);
        self.io_shutdown.store(true, Ordering::Relaxed);
        let (lock, cv) = &*self.io_queue;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        drop(guard);
        cv.notify_all();
    }

    pub fn start_scan(&mut self, roots: Vec<LibraryRoot>, prune_after: bool) {
        self.scan_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.scan_cancel = Arc::clone(&cancel);
        let gen = self.scan_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let tx = self.tx.clone();
        let hwnd = self.hwnd;

        let _ = thread::Builder::new()
            .name("library-scanner".to_string())
            .spawn(move || {
                let result = scanner::scan_roots(&roots, &cancel, |p| {
                    let _ = tx.send(WorkerEvent::ScanProgress {
                        gen,
                        message: p.message,
                        done: p.done,
                        total: p.total,
                    });
                    hwnd.notify();
                });
                let _ = tx.send(WorkerEvent::ScanFinished {
                    gen,
                    result,
                    prune_after,
                });
                hwnd.notify();
            });
    }

    pub fn start_cover_batch(
        &mut self,
        covers: Arc<CoverService>,
        jobs: Vec<CoverJob>,
        width: u32,
        ratio: f64,
    ) {
        self.cancel_covers();
        if jobs.is_empty() || !covers.is_available() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.cover_cancel = Arc::clone(&cancel);
        let gen = self.cover_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let total = jobs.len();
        let queue = Arc::new(Mutex::new(VecDeque::from(jobs)));
        let done = Arc::new(AtomicUsize::new(0));
        let failed = Arc::new(AtomicUsize::new(0));

        let cpus = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let worker_count = (cpus / 2).clamp(2, 6).min(total);
        let remaining = Arc::new(AtomicUsize::new(worker_count));

        for idx in 0..worker_count {
            let covers = Arc::clone(&covers);
            let queue = Arc::clone(&queue);
            let cancel = Arc::clone(&cancel);
            let done = Arc::clone(&done);
            let failed = Arc::clone(&failed);
            let remaining = Arc::clone(&remaining);
            let tx = self.tx.clone();
            let hwnd = self.hwnd;

            let _ = thread::Builder::new()
                .name(format!("cover-worker-{idx}"))
                .spawn(move || {
                    loop {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let next = {
                            let mut guard = queue.lock().unwrap_or_else(|e| e.into_inner());
                            guard.pop_front()
                        };
                        let Some(job) = next else {
                            break;
                        };
                        let ok = job.output_path.is_file()
                            || covers.extract_cover(
                                &job.video_path,
                                &job.output_path,
                                width,
                                ratio,
                                0,
                                &cancel,
                            );
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        if !ok {
                            failed.fetch_add(1, Ordering::Relaxed);
                        }
                        let completed = done.fetch_add(1, Ordering::Relaxed) + 1;
                        let _ = tx.send(WorkerEvent::CoverExtracted {
                            gen,
                            series_key: job.series_key,
                            output_path: job.output_path.to_string_lossy().into_owned(),
                            ok,
                            done: completed,
                            total,
                        });
                        hwnd.notify();
                    }

                    if remaining.fetch_sub(1, Ordering::AcqRel) == 1
                        && !cancel.load(Ordering::Relaxed)
                    {
                        let _ = tx.send(WorkerEvent::CoverBatchFinished {
                            gen,
                            failed: failed.load(Ordering::Relaxed),
                        });
                        hwnd.notify();
                    }
                });
        }
    }

    pub fn recapture_single_cover(
        &self,
        covers: Arc<CoverService>,
        series_key: String,
        video_path: PathBuf,
        output_path: PathBuf,
        width: u32,
        ratio: f64,
        variant: u32,
    ) {
        let tx = self.tx.clone();
        let hwnd = self.hwnd;
        let _ = thread::Builder::new()
            .name("cover-recapture".to_string())
            .spawn(move || {
                let cancel = AtomicBool::new(false);
                let ok = covers.extract_cover(&video_path, &output_path, width, ratio, variant, &cancel);
                let _ = tx.send(WorkerEvent::SingleCoverFinished {
                    series_key,
                    output_path: output_path.to_string_lossy().into_owned(),
                    ok,
                });
                hwnd.notify();
            });
    }

    pub fn clear_covers(&mut self, storage: Arc<AppStorage>) {
        self.cancel_covers();
        let tx = self.tx.clone();
        let hwnd = self.hwnd;
        let _ = thread::spawn(move || {
            storage.clear_covers();
            let _ = tx.send(WorkerEvent::CoversCleared);
            hwnd.notify();
        });
    }

    pub fn prune_unused_covers(&self, storage: Arc<AppStorage>, keep: Vec<PathBuf>) {
        let tx = self.tx.clone();
        let hwnd = self.hwnd;
        let _ = thread::spawn(move || {
            let removed = storage.prune_unused_covers(&keep, Duration::from_secs(600));
            let _ = tx.send(WorkerEvent::CoversPruned { removed });
            hwnd.notify();
        });
    }

    pub fn refresh_cover_cache_stats(&self, storage: Arc<AppStorage>) {
        let tx = self.tx.clone();
        let hwnd = self.hwnd;
        let _ = thread::spawn(move || {
            let (count, bytes) = storage.cover_cache_stats();
            let _ = tx.send(WorkerEvent::CoverCacheStats { count, bytes });
            hwnd.notify();
        });
    }

    pub fn request_cover_bytes(&self, path: &str, revision: u32) {
        let key = (path_map_key(path), revision);
        {
            let mut set = self.io_inflight.lock().unwrap_or_else(|e| e.into_inner());
            if !set.insert(key) {
                return;
            }
        }
        let (lock, cv) = &*self.io_queue;
        let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
        // LIFO 风格优先加载最近滚动入视口的封面
        if queue.len() > 120 {
            if let Some(dropped) = queue.pop_back() {
                let mut set = self.io_inflight.lock().unwrap_or_else(|e| e.into_inner());
                set.remove(&(path_map_key(&dropped.0), dropped.1));
            }
        }
        queue.push_front((path.to_string(), revision));
        drop(queue);
        cv.notify_one();
    }

    pub fn launch_player(&self, full_path: String, display_name: String) {
        let tx = self.tx.clone();
        let hwnd = self.hwnd;
        let _ = thread::spawn(move || {
            let ok = util::open_with_default_player(&full_path);
            let _ = tx.send(WorkerEvent::PlayFinished { display_name, ok });
            hwnd.notify();
        });
    }

    pub fn delete_to_recycle_bin(
        &self,
        target: DeleteTarget,
        paths: Vec<String>,
        recyclable: bool,
    ) {
        let tx = self.tx.clone();
        let hwnd = self.hwnd;
        let _ = thread::spawn(move || {
            let res = util::move_to_recycle_bin(&paths);
            let _ = tx.send(WorkerEvent::DeleteFinished {
                target,
                requested: paths,
                recyclable,
                error_code: res.error_code,
            });
            hwnd.notify();
        });
    }
}
