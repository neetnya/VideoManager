//! 与界面解耦的媒体库核心逻辑。
//!
//! 负责文件名解析、目录扫描与归组、繁简字形统一、自然排序、
//! 基于 ffmpeg/ffprobe 的封面抽帧以及便携式 JSON 配置/缓存读写。

pub mod chinese;
pub mod cover;
pub mod hash;
pub mod models;
pub mod natural;
pub mod parser;
pub mod scanner;
pub mod storage;
