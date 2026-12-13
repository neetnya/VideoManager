//! 后台工作线程调度：目录扫描、并发封面抽取、单卡重抓、缓存清理、
//! 回收站删除与封面磁盘异步预读。所有结果通过通道回传并触发 `WM_APP_EVENT`。

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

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
        panicked: bool,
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
        clear_gen: u64,
        variant: u32,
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

struct TaskGuard(Arc<AtomicUsize>);

impl TaskGuard {
    fn enter(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(counter))
    }
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct WorkerHub {
    hwnd: SendHwnd,
    tx: mpsc::Sender<WorkerEvent>,
    rx: mpsc::Receiver<WorkerEvent>,
    scan_gen: Arc<AtomicU64>,
    scan_cancel: Arc<AtomicBool>,
    cover_gen: Arc<AtomicU64>,
    cover_cancel: Arc<AtomicBool>,
    single_cover_gen: Arc<AtomicU64>,
    single_cover_cancel: Arc<AtomicBool>,
    active_cover_tasks: Arc<AtomicUsize>,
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
            single_cover_gen: Arc::new(AtomicU64::new(0)),
            single_cover_cancel: Arc::new(AtomicBool::new(false)),
            active_cover_tasks: Arc::new(AtomicUsize::new(0)),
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

    pub fn current_single_cover_gen(&self) -> u64 {
        self.single_cover_gen.load(Ordering::Relaxed)
    }

    pub fn cancel_covers(&mut self) {
        self.cover_gen.fetch_add(1, Ordering::Relaxed);
        self.cover_cancel.store(true, Ordering::Relaxed);
    }

    pub fn cancel_single_covers(&mut self) {
        self.single_cover_cancel.store(true, Ordering::Relaxed);
        self.single_cover_cancel = Arc::new(AtomicBool::new(false));
        self.single_cover_gen.fetch_add(1, Ordering::Relaxed);
    }

    pub fn cancel_all(&mut self) {
        self.scan_gen.fetch_add(1, Ordering::Relaxed);
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.cover_gen.fetch_add(1, Ordering::Relaxed);
        self.cover_cancel.store(true, Ordering::Relaxed);
        self.single_cover_gen.fetch_add(1, Ordering::Relaxed);
        self.single_cover_cancel.store(true, Ordering::Relaxed);
        self.io_shutdown.store(true, Ordering::Relaxed);
        let (lock, cv) = &*self.io_queue;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        drop(guard);
        cv.notify_all();

        // 给正在运行的封面抽帧线程短暂窗口，让其感知取消并 kill / wait ffmpeg 子进程
        let deadline = Instant::now() + Duration::from_millis(350);
        while self.active_cover_tasks.load(Ordering::Acquire) > 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(15));
        }
    }

    pub fn start_scan(&mut self, roots: Vec<LibraryRoot>, prune_after: bool) {
        self.scan_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.scan_cancel = Arc::clone(&cancel);
        let gen = self.scan_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let tx = self.tx.clone();
        let tx_err = self.tx.clone();
        let hwnd = self.hwnd;

        let spawn_res = thread::Builder::new()
            .name("library-scanner".to_string())
            .spawn(move || {
                let (result, panicked) = match catch_unwind(AssertUnwindSafe(|| {
                    scanner::scan_roots(&roots, &cancel, |p| {
                        let _ = tx.send(WorkerEvent::ScanProgress {
                            gen,
                            message: p.message,
                            done: p.done,
                            total: p.total,
                        });
                        hwnd.notify();
                    })
                })) {
                    Ok(res) => (res, false),
                    Err(_) => (empty_scan_result(), true),
                };
                let _ = tx.send(WorkerEvent::ScanFinished {
                    gen,
                    result,
                    prune_after,
                    panicked,
                });
                hwnd.notify();
            });
        if spawn_res.is_err() {
            let _ = tx_err.send(WorkerEvent::ScanFinished {
                gen,
                result: empty_scan_result(),
                prune_after,
                panicked: true,
            });
            hwnd.notify();
        }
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
            let task_guard = TaskGuard::enter(&self.active_cover_tasks);
            let remaining_err = Arc::clone(&remaining);
            let failed_err = Arc::clone(&failed);
            let cancel_err = Arc::clone(&cancel);
            let tx = self.tx.clone();
            let tx_err = self.tx.clone();
            let hwnd = self.hwnd;

            let spawn_res = thread::Builder::new()
                .name(format!("cover-worker-{idx}"))
                .spawn(move || {
                    let _task_guard = task_guard;
                    let run_res = catch_unwind(AssertUnwindSafe(|| {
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
                    }));
                    if run_res.is_err() {
                        failed.fetch_add(1, Ordering::Relaxed);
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
            if spawn_res.is_err()
                && remaining_err.fetch_sub(1, Ordering::AcqRel) == 1
                && !cancel_err.load(Ordering::Relaxed)
            {
                let _ = tx_err.send(WorkerEvent::CoverBatchFinished {
                    gen,
                    failed: failed_err.load(Ordering::Relaxed),
                });
                hwnd.notify();
            }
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
        let task_guard = TaskGuard::enter(&self.active_cover_tasks);
        let cancel = Arc::clone(&self.single_cover_cancel);
        let clear_gen = self.single_cover_gen.load(Ordering::Relaxed);
        let series_key_err = series_key.clone();
        let output_str = output_path.to_string_lossy().into_owned();
        let output_str_err = output_str.clone();
        let tx = self.tx.clone();
        let tx_err = self.tx.clone();
        let hwnd = self.hwnd;
        let spawn_res = thread::Builder::new()
            .name("cover-recapture".to_string())
            .spawn(move || {
                let _task_guard = task_guard;
                let ok = catch_unwind(AssertUnwindSafe(|| {
                    covers.extract_cover(&video_path, &output_path, width, ratio, variant, &cancel)
                }))
                .unwrap_or(false);
                let _ = tx.send(WorkerEvent::SingleCoverFinished {
                    series_key,
                    output_path: output_str,
                    clear_gen,
                    variant,
                    ok,
                });
                hwnd.notify();
            });
        if spawn_res.is_err() {
            let _ = tx_err.send(WorkerEvent::SingleCoverFinished {
                series_key: series_key_err,
                output_path: output_str_err,
                clear_gen,
                variant,
                ok: false,
            });
            hwnd.notify();
        }
    }

    pub fn clear_covers(&mut self, storage: Arc<AppStorage>) {
        self.cancel_covers();
        self.cancel_single_covers();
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

fn empty_scan_result() -> ScanResult {
    ScanResult {
        series: Vec::new(),
        file_count: 0,
        skipped: 0,
        skipped_links: 0,
        offline_roots: Vec::new(),
        elapsed: Duration::ZERO,
        cancelled: false,
    }
}
