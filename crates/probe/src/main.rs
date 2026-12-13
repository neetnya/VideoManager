//! 命令行诊断工具：用于验证目录扫描、文件名解析、繁简转换与封面抽帧。

use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use videomanager_core::cover::CoverService;
use videomanager_core::models::LibraryRoot;
use videomanager_core::{chinese, hash, parser, scanner};

fn print_usage() {
    eprintln!("用法:");
    eprintln!("  videomanager-probe scan <目录> [目录...]");
    eprintln!("  videomanager-probe parse <文件名> [文件名...]");
    eprintln!("  videomanager-probe conv <文本> [文本...]");
    eprintln!("  videomanager-probe cover <视频路径> [输出前缀]");
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() < 2 {
        print_usage();
        return;
    }

    let cancel = AtomicBool::new(false);
    match args[0].as_str() {
        "conv" => {
            for item in &args[1..] {
                println!("{item} -> {}", chinese::to_simplified(item));
            }
        }
        "parse" => {
            for item in &args[1..] {
                let p = parser::parse_file_name(item);
                println!(
                    "{item}\n  show={:?} | ep={:?} | s={:?} | ep_title={:?} | sp={}/{:?} | group={:?} | conf={:.2}",
                    p.show_title,
                    p.episode,
                    p.season,
                    p.episode_title,
                    p.is_special,
                    p.special_number,
                    p.release_group,
                    p.confidence
                );
            }
        }
        "cover" => {
            let svc = CoverService::new(None);
            println!(
                "ffmpeg={:?} ffprobe={:?}",
                svc.ffmpeg_path(),
                svc.ffprobe_path()
            );
            let video = PathBuf::from(&args[1]);
            let prefix = if args.len() > 2 {
                PathBuf::from(&args[2])
            } else {
                env::temp_dir().join("vm-cover-test")
            };
            println!("duration={:?}", svc.probe_duration(&video, &cancel));
            for variant in 0..4 {
                let target = PathBuf::from(format!("{}-v{variant}.jpg", prefix.to_string_lossy()));
                let t0 = Instant::now();
                let ok = svc.extract_cover(&video, &target, 480, 0.33, variant, &cancel);
                let data = fs::read(&target).unwrap_or_default();
                let digest = if data.is_empty() {
                    "-".to_string()
                } else {
                    hash::short_hex(&data, 12)
                };
                println!(
                    "  variant={variant} ok={ok} {} bytes sha256={digest} ({} ms)",
                    data.len(),
                    t0.elapsed().as_millis()
                );
            }
        }
        "scan" => {
            for dir in &args[1..] {
                let path = PathBuf::from(dir);
                if !path.is_dir() {
                    println!("目录不存在：{dir}");
                    continue;
                }
                let root = LibraryRoot::new(&path);
                let result = scanner::scan_roots(&[root], &cancel, |_| {});
                println!(
                    "\n===== {dir} ===== 文件 {}，作品 {}，跳过 {}，耗时 {:.2}s",
                    result.file_count,
                    result.series.len(),
                    result.skipped,
                    result.elapsed.as_secs_f64()
                );
                let mut list = result.series;
                list.sort_by(|a, b| b.files.len().cmp(&a.files.len()));
                for s in list {
                    println!(
                        "  [{:3}] {} ({})  目录={}",
                        s.files.len(),
                        s.title,
                        s.season_label,
                        s.folder_path
                    );
                    if let Some(first) = s.first_file() {
                        println!(
                            "        首集：{} -> {} {}",
                            first.file_name,
                            first.episode_label(),
                            first.display_name()
                        );
                    }
                }
            }
        }
        _ => print_usage(),
    }
}
