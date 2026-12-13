# VideoManager

面向 Windows 10 / 11 的轻量级本地视频媒体库管理器，使用 **Rust + 原生 Win32 + Direct2D / DirectWrite / WIC** 重写（不兼容旧版配置与缓存格式）。

## 主要功能

- **多目录管理**：通过目录选择框或直接拖放文件夹/视频文件添加根目录，支持单独启用、停用、在资源管理器中打开或移除（移除不删除本地文件）。
- **自动扫描与归组**：递归识别常见视频格式（`mp4`、`mkv`、`avi`、`ts`、`m2ts`、`wmv`、`mov`、`flv`、`webm`、`m4v`、`rmvb`、`rm`、`mpg`、`mpeg`、`vob`、`ogv`、`3gp`、`divx`、`asf`、`f4v`），跳过符号链接与系统属性项，自动识别季目录并按「作品 → 季 → 集」聚合，内置 OpenCC 繁简映射（2,945 对）以合并同根目录下繁简标题差异。
- **卡片墙与虚拟化渲染**：支持小 / 中 / 大三种 16:9 卡片尺寸，按标题、集数或文件夹升降序排列，以及空格分词的即时模糊搜索（120ms 防抖）。卡片网格与详情分集列表均为视口虚拟化绘制，封面缩略图异步预读并通过有界 LRU 缓存管理。
- **封面抓取**：调用本机 `ffmpeg` / `ffprobe` 自动提取视频帧（默认 33% 位置、宽度 480px），支持单部重抓（使用黄金比例偏移避开重复画面）与整库清空重抓。
- **详情抽屉与播放记录**：滑出式面板展示分集列表；点击调用系统默认播放器并记录至「最近播放」（最多保留 60 条），播放不会自动勾选已看，已看状态由右侧圆圈手动切换。支持作品重命名、恢复默认名称，以及将整部作品或单集移至 Windows 回收站（对网络共享或可移动磁盘给出永久删除提醒）。
- **便携存储**：默认将 `config.json`、`library.json` 与 `covers/*.jpg` 保存在可执行文件同级目录；若目录只读则自动回退至 `%LOCALAPPDATA%\VideoManager`。

## 环境要求

- Windows 10 / 11（推荐 x64）
- Rust 工具链（`msvc` target，Edition 2021）
- 可选：`ffmpeg.exe` 与 `ffprobe.exe`（位于 `PATH`、程序同级目录或在应用「设置」页手动指定）

## 构建与运行

在项目根目录执行：

```powershell
# 构建发布版桌面应用（输出位于 target\release\VideoManager.exe）
cargo build --release

# 调试用命令行工具（扫描 / 文件名解析 / 繁简转换 / 单文件抽帧）
cargo run -p videomanager-probe -- scan "D:\Videos"
cargo run -p videomanager-probe -- parse "[Group] Title - 01 [1080p].mkv"
cargo run -p videomanager-probe -- conv "繁體標題"
cargo run -p videomanager-probe -- cover "D:\Videos\demo.mkv"
```

## 快捷键

| 快捷键 | 作用 |
| --- | --- |
| `F5` | 重新扫描已启用的媒体目录 |
| `Ctrl+F` | 聚焦并全选顶部搜索框 |
| `Esc` | 关闭详情抽屉；若抽屉未打开则清空搜索词 |

## 工作区结构

```text
VideoManager/
├── Cargo.toml           # Workspace 定义
├── assets/
│   ├── app.ico          # 多分辨率几何播放图标（16–256px）
│   └── app.manifest     # Per-Monitor DPI V2 与视觉样式清单
└── crates/
    ├── core/            # 扫描、解析、繁简映射、自然排序、SHA-256、封面抓取与存储
    ├── app/             # 原生 Win32 无边框窗口、Direct2D 渲染、模态框与异步任务调度
    └── probe/           # 命令行解析与扫描探测工具
```
