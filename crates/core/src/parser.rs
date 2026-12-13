//! 从文件名与目录名解析作品名、季号、集号、集标题、特别篇标记与发布组。
//!
//! 兼容常见命名格式：`S01EP10_TV-标题`、`S02E59`、`[组名][标题][001][1080P]`、
//! `标题 - 01`、`27 标题`、`01.mp4`、`第3话`、`【组】标题[36][分集标题]` 等。

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;

use crate::models::file_stem_str;

/// 文件名解析结果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedName {
    pub show_title: Option<String>,
    pub episode_title: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub special_number: Option<u32>,
    pub is_special: bool,
    pub release_group: Option<String>,
    pub confidence: f32,
}

impl ParsedName {
    pub fn has_episode(&self) -> bool {
        matches!(self.episode, Some(e) if e > 0)
    }
}

#[derive(Debug, Clone)]
struct BracketInfo {
    text: String,
    is_tag: bool,
    is_number: bool,
    number: Option<u32>,
    byte_index: usize,
}

fn bracket_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[([^\[\]]*)\]").unwrap())
}

fn paren_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\(([^()]*)\)").unwrap())
}

fn season_episode_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[^A-Za-z0-9])(?P<tag>(?:S|Season\s*)(?P<s>\d{1,2})[\s._\-]*(?:EP|E|Episode\s*)[\s._\-]*(?P<e>\d{1,4})(?:v\d)?)").unwrap()
    })
}

fn cn_season_episode_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"第\s*(?P<s>\d{1,2})\s*季[\s._\-]*(?:第\s*)?(?P<e>\d{1,4})\s*[集话話期]")
            .unwrap()
    })
}

fn cn_episode_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"第\s*(?P<e>\d{1,4})\s*[集话話期]").unwrap())
}

fn dash_episode_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)[\s._]*[-–—~～][\s._]*(?P<e>\d{1,4})(?:[\s._]*v\d)?\s*$").unwrap()
    })
}

fn trailing_episode_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)[\s\]](?P<tag>(?P<e>\d{1,4})(?:[\s._]*v\d)?\s*)$").unwrap()
    })
}

fn leading_episode_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?P<e>\d{1,4})(?P<sep>\s*[.、,·]?\s+)").unwrap())
}

fn special_marker_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[\s._\-\[\(])(?:SP\s*(?P<n>\d{1,2})|SP|特別篇|特别篇|特别编|OVA|OAD|劇場版|剧场版|Movie|映画)(?:$|[\s._\-\]\)])").unwrap()
    })
}

fn season_folder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:S|Season\s*|第\s*)(?P<s>\d{1,2})\s*(?:季|st|nd|rd|th)?$").unwrap()
    })
}

fn version_suffix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)v\d+$").unwrap())
}

fn separator_run_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\s._·•]+").unwrap())
}

fn edge_junk_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^[\s\-–—_.,、:：/\\|~～]+|[\s\-–—_.,、:：/\\|~～]+$").unwrap()
    })
}

fn cjk_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[\u{3040}-\u{30ff}\u{3400}-\u{4dbf}\u{4e00}-\u{9fff}\u{ac00}-\u{d7af}\u{ff01}-\u{ff60}]").unwrap()
    })
}

fn resolution_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^\d{3,4}[pi]$").unwrap())
}

fn audio_channel_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d\.\d$").unwrap())
}

fn version_only_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^v\d+$").unwrap())
}

fn type_marker_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:TV|SP\d*|S\d+|EP?\d+|剧场版|劇場版)[\s._\-–—:：]+").unwrap()
    })
}

fn residual_bracket_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s*[\[\(（【][^\]\)）】]*[\]\)）】]").unwrap())
}

fn residual_resolution_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\s*\b\d{3,4}[pi]\b").unwrap())
}

fn residual_codec_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\s*\b(?:x26[45]|h26[45]|hevc|avc|aac|web-?dl|webrip|bluray|bdrip|flac|opus|ma10p|hi10p)\b",
        )
        .unwrap()
    })
}

fn tag_tokens() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "web", "webdl", "webrip", "web-dl", "bluray", "blu-ray", "bdrip", "bd", "dvdrip",
            "dvd", "tvrip", "hdtv", "remux", "hevc", "avc", "av1", "vp9", "x264", "x265", "h264",
            "h265", "10bit", "8bit", "hi10p", "ma10p", "aac", "ac3", "eac3", "dts", "flac", "opus",
            "mp3", "truehd", "atmos", "ass", "srt", "sub", "subs", "chs", "cht", "gb", "big5",
            "jpn", "eng", "chi", "jpsc", "jpsc&chs", "sc", "tc", "baha", "cr", "uncensored",
            "uncencored", "censored", "hdr", "hdr10", "dv", "mkv", "mp4", "hdtc", "cam", "menu",
            "sp", "ova", "oad", "pv", "cm", "nced", "ncop", "end", "op", "ed", "v2", "v3", "v4",
            "fin", "complete", "batch", "简", "繁", "简体", "繁体", "简繁", "字幕", "内嵌",
            "外挂", "双语", "中日双语", "简日双语", "繁体中文",
        ]
        .into_iter()
        .collect()
    })
}

/// 识别「季」目录名称（如 `S2`、`Season 3`、`第二季`）。
pub fn parse_season_folder(folder_name: &str) -> Option<u32> {
    let norm = normalize(folder_name);
    let caps = season_folder_re().captures(norm.trim())?;
    let s: u32 = caps.name("s")?.as_str().parse().ok()?;
    if (1..100).contains(&s) {
        Some(s)
    } else {
        None
    }
}

fn is_valid_episode(v: u32) -> bool {
    (1..=9999).contains(&v) && !(1900..=2100).contains(&v)
}

fn parse_episode_str(s: &str) -> Option<u32> {
    let v: u32 = s.parse().ok()?;
    if is_valid_episode(v) {
        Some(v)
    } else {
        None
    }
}

/// 解析视频文件名（可含扩展名）。
pub fn parse_file_name(file_name: &str) -> ParsedName {
    let just_name = file_name
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(file_name);
    let raw = file_stem_str(just_name);
    if raw.trim().is_empty() {
        return ParsedName::default();
    }

    let norm = normalize(raw);
    let mut brackets = Vec::new();
    let mut work_bytes = norm.as_bytes().to_vec();

    // 1) 提取并抹除方括号内容
    for caps in bracket_re().captures_iter(&norm) {
        let full = caps.get(0).unwrap();
        let inner = caps.get(1).unwrap().as_str().trim();
        brackets.push(classify_bracket(inner, full.start()));
        for b in &mut work_bytes[full.start()..full.end()] {
            *b = b' ';
        }
    }

    // 圆括号仅提取标签型或纯数字型，其余保留作为标题候选
    for caps in paren_re().captures_iter(&norm) {
        let full = caps.get(0).unwrap();
        if work_bytes[full.start()] != b'(' {
            continue;
        }
        let inner = caps.get(1).unwrap().as_str().trim();
        let info = classify_bracket(inner, full.start());
        if !(info.is_tag || info.is_number) {
            continue;
        }
        brackets.push(info);
        for b in &mut work_bytes[full.start()..full.end()] {
            *b = b' ';
        }
    }

    brackets.sort_by_key(|b| b.byte_index);

    let work_raw = String::from_utf8(work_bytes).unwrap_or_else(|_| norm.clone());
    let work_text = collapse_separators(&work_raw);

    // 2) 位于最开头的首个非数字、非标签方括号视为发布组
    let release_group = brackets.first().and_then(|first| {
        let len = first.text.chars().count();
        if first.byte_index == 0 && !first.is_number && !first.is_tag && (1..=32).contains(&len) {
            let cleaned = clean_title(&first.text);
            if cleaned.is_empty() {
                None
            } else {
                Some(cleaned)
            }
        } else {
            None
        }
    });

    let mut season: Option<u32> = None;
    let mut episode: Option<u32> = None;
    let mut show_title: Option<String> = None;
    let mut episode_title: Option<String> = None;
    let mut residual: Option<String> = None;

    // 3) 优先从主串匹配 SxxExx / 第x季第x集 / 第x集
    if let Some(caps) = season_episode_re().captures(&work_text) {
        let tag = caps.name("tag").unwrap();
        season = caps.name("s").and_then(|m| m.as_str().parse().ok());
        episode = caps.name("e").and_then(|m| m.as_str().parse().ok());
        let before = &work_text[..tag.start()];
        let after = &work_text[tag.end()..];
        split_show_episode(before, after, &mut show_title, &mut episode_title);
        residual = Some(before.to_string());
    } else if let Some(caps) = cn_season_episode_re().captures(&work_text) {
        let full = caps.get(0).unwrap();
        season = caps.name("s").and_then(|m| m.as_str().parse().ok());
        episode = caps.name("e").and_then(|m| m.as_str().parse().ok());
        let before = &work_text[..full.start()];
        let after = &work_text[full.end()..];
        split_show_episode(before, after, &mut show_title, &mut episode_title);
        residual = Some(before.to_string());
    } else if let Some(caps) = cn_episode_re().captures(&work_text) {
        let full = caps.get(0).unwrap();
        episode = caps.name("e").and_then(|m| m.as_str().parse().ok());
        let before = &work_text[..full.start()];
        let after = &work_text[full.end()..];
        split_show_episode(before, after, &mut show_title, &mut episode_title);
        residual = Some(before.to_string());
    }

    // 4) 从方括号中匹配纯数字集号
    if episode.is_none() {
        if let Some(num_bracket) = brackets
            .iter()
            .find(|b| b.is_number && b.number.map_or(false, is_valid_episode))
        {
            episode = num_bracket.number;

            if let Some(after_title) = brackets
                .iter()
                .filter(|b| b.byte_index > num_bracket.byte_index && !b.is_number && !b.is_tag)
                .map(|b| clean_title(&b.text))
                .find(|t| !t.is_empty())
            {
                episode_title = Some(after_title);
            }

            let before_titles: Vec<String> = brackets
                .iter()
                .filter(|b| b.byte_index < num_bracket.byte_index && !b.is_number && !b.is_tag)
                .map(|b| clean_title(&b.text))
                .filter(|t| {
                    !t.is_empty()
                        && release_group
                            .as_deref()
                            .map_or(true, |rg| !t.eq_ignore_ascii_case(rg))
                })
                .collect();

            if work_text.chars().count() >= 2 {
                show_title = Some(clean_title(&work_text));
                residual = Some(work_text.clone());
            } else {
                show_title = before_titles.last().cloned();
                residual = Some(before_titles.join(" "));
            }
        }
    }

    // 5) 破折号结尾、空格结尾或开头的集号
    if episode.is_none() {
        if let Some(caps) = dash_episode_re().captures(&work_text) {
            if let Some(ep) = parse_episode_str(caps.name("e").unwrap().as_str()) {
                let full = caps.get(0).unwrap();
                episode = Some(ep);
                split_show_episode(
                    &work_text[..full.start()],
                    &work_text[full.end()..],
                    &mut show_title,
                    &mut episode_title,
                );
            }
        }
    }

    if episode.is_none() {
        if let Some(caps) = trailing_episode_re().captures(&work_text) {
            if let Some(ep) = parse_episode_str(caps.name("e").unwrap().as_str()) {
                let tag = caps.name("tag").unwrap();
                episode = Some(ep);
                split_show_episode(
                    &work_text[..tag.start()],
                    &work_text[tag.end()..],
                    &mut show_title,
                    &mut episode_title,
                );
            }
        }
    }

    if episode.is_none() {
        if let Some(caps) = leading_episode_re().captures(&work_text) {
            let sep = caps.name("sep").unwrap().as_str();
            let ep_str = caps.name("e").unwrap().as_str();
            let full = caps.get(0).unwrap();
            let is_decimal = sep.starts_with('.')
                && work_text[full.start() + ep_str.len() + 1..]
                    .starts_with(|c: char| c.is_ascii_digit());
            if !is_decimal {
                if let Some(ep) = parse_episode_str(ep_str) {
                    episode = Some(ep);
                    episode_title = Some(clean_title(&work_text[full.end()..]));
                }
            }
        }
    }

    // 6) 纯数字文件名
    if episode.is_none() {
        if let Some(whole) = parse_episode_str(work_text.trim()) {
            episode = Some(whole);
        }
    }

    // 7) 特别篇识别
    let mut is_special = false;
    let mut special_number = None;
    if let Some(caps) = special_marker_re().captures(&norm) {
        is_special = true;
        if let Some(n_match) = caps.name("n") {
            special_number = n_match.as_str().parse().ok();
        }
    }
    if !is_special
        && brackets.iter().any(|b| {
            matches!(
                b.text.as_str(),
                "特别篇" | "特別篇" | "SP" | "OVA" | "OAD"
            )
        })
    {
        is_special = true;
    }

    // 8) 兜底作品名
    if show_title.is_none() {
        let fallback = residual.as_deref().unwrap_or(&work_text);
        let stripped = if episode.is_some() {
            strip_number_runs(fallback)
        } else {
            fallback.trim().to_string()
        };
        if stripped.chars().count() >= 2 {
            let cleaned = clean_title(&stripped);
            if !cleaned.is_empty() {
                show_title = Some(cleaned);
            }
        }
    }

    show_title = strip_type_marker(show_title.as_deref());
    episode_title = strip_type_marker(episode_title.as_deref());

    let mut confidence = 0.4f32;
    if episode.is_some() {
        confidence += 0.35;
    }
    if season.is_some() {
        confidence += 0.1;
    }
    if show_title.is_some() {
        confidence += 0.1;
    }
    if release_group.is_some() {
        confidence += 0.05;
    }

    ParsedName {
        show_title,
        episode_title,
        season,
        episode,
        special_number,
        is_special,
        release_group,
        confidence: confidence.min(1.0),
    }
}

fn split_show_episode(
    before: &str,
    after: &str,
    show_title: &mut Option<String>,
    episode_title: &mut Option<String>,
) {
    let b = clean_title(before);
    let a = clean_title(after);
    if !a.is_empty() {
        *episode_title = Some(a);
        if b.chars().count() >= 2 {
            *show_title = Some(b);
        }
    } else if b.chars().count() >= 2 {
        *show_title = Some(b);
    }
}

fn classify_bracket(text: &str, byte_index: usize) -> BracketInfo {
    let t = text.trim();
    if t.is_empty() {
        return BracketInfo {
            text: String::new(),
            is_tag: true,
            is_number: false,
            number: None,
            byte_index,
        };
    }

    if version_only_re().is_match(t) && t.len() <= 4 {
        return BracketInfo {
            text: t.to_string(),
            is_tag: true,
            is_number: false,
            number: None,
            byte_index,
        };
    }

    let without_ver = version_suffix_re().replace(t, "");
    if let Some(n) = parse_episode_str(without_ver.as_ref()) {
        if without_ver.as_ref() == t || version_suffix_re().is_match(t) {
            return BracketInfo {
                text: t.to_string(),
                is_tag: false,
                is_number: true,
                number: Some(n),
                byte_index,
            };
        }
    }

    BracketInfo {
        text: t.to_string(),
        is_tag: is_tag_text(t),
        is_number: false,
        number: None,
        byte_index,
    }
}

/// 判断括号内文本是否属于编码、字幕或来源标签。
pub fn is_tag_text(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || resolution_re().is_match(t) || audio_channel_re().is_match(t) {
        return true;
    }

    let tokens: Vec<&str> = t
        .split([' ', '&', '+', '-', ',', '/', '\\', '|', '~', '_', '.', '·'])
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.is_empty() {
        return true;
    }

    let set = tag_tokens();
    let tag_count = tokens
        .iter()
        .filter(|tok| {
            let lower = tok.trim().to_lowercase();
            set.contains(lower.as_str())
                || resolution_re().is_match(&lower)
                || version_only_re().is_match(&lower)
                || audio_channel_re().is_match(&lower)
        })
        .count();

    let threshold = ((tokens.len() as f64) * 0.6).ceil() as usize;
    tag_count >= threshold.max(1)
}

fn strip_type_marker(input: Option<&str>) -> Option<String> {
    let s = input?.trim();
    if s.is_empty() {
        return None;
    }
    let step1 = type_marker_prefix_re().replace(s, "");
    let step2 = edge_junk_re().replace(step1.as_ref(), "");
    let trimmed = step2.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 清理残留标签词与多余分隔符。
pub fn clean_title(input: &str) -> String {
    let t = input.trim();
    if t.is_empty() {
        return String::new();
    }

    let s1 = residual_bracket_re().replace_all(t, " ");
    let s2 = residual_resolution_re().replace_all(s1.as_ref(), " ");
    let s3 = residual_codec_re().replace_all(s2.as_ref(), " ");
    let s4 = separator_run_re().replace_all(s3.as_ref(), " ");
    let s5 = edge_junk_re().replace_all(s4.as_ref(), "");
    let result = s5.trim();

    if result.is_empty() || !result.chars().any(char::is_alphanumeric) {
        return String::new();
    }
    result.to_string()
}

/// 将全角 ASCII 字符与中文括号归一化，便于统一匹配。
pub fn normalize(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let mapped = match ch {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(ch as u32 - 0xFEE0).unwrap_or(ch),
            '\u{3000}' => ' ',
            '【' => '[',
            '】' => ']',
            other => other,
        };
        out.push(mapped);
    }
    out
}

fn collapse_separators(input: &str) -> String {
    separator_run_re().replace_all(input, " ").trim().to_string()
}

fn strip_number_runs(input: &str) -> String {
    let kept: Vec<&str> = input
        .split_whitespace()
        .filter(|tok| !is_standalone_ep_token(tok))
        .collect();
    kept.join(" ")
}

fn is_standalone_ep_token(tok: &str) -> bool {
    let bytes = tok.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i > 4 {
        return false;
    }
    if i == bytes.len() {
        return true;
    }
    if matches!(bytes[i], b'v' | b'V') && i + 1 < bytes.len() {
        return bytes[i + 1..].iter().all(u8::is_ascii_digit);
    }
    false
}

/// 判断文本是否包含中日韩字符。
pub fn contains_cjk(input: &str) -> bool {
    !input.is_empty() && cjk_re().is_match(input)
}
