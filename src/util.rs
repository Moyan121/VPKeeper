//! Small helpers: time formatting, sizes, BBCode cleanup, file moves, shell actions.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn now_rfc3339() -> String {
    rfc3339_from_unix(now_unix())
}

pub fn rfc3339_from_unix(ts: i64) -> String {
    match OffsetDateTime::from_unix_timestamp(ts) {
        Ok(dt) => dt.format(&Rfc3339).unwrap_or_else(|_| ts.to_string()),
        Err(_) => ts.to_string(),
    }
}

pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    OffsetDateTime::parse(s, &Rfc3339).ok().map(|dt| dt.unix_timestamp())
}

/// Human readable timestamp for the UI, local time.
pub fn pretty_time(ts: i64) -> String {
    match OffsetDateTime::from_unix_timestamp(ts) {
        Ok(dt) => {
            let dt = dt.to_offset(local_offset());
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                dt.year(),
                dt.month() as u8,
                dt.day(),
                dt.hour(),
                dt.minute()
            )
        }
        Err(_) => String::new(),
    }
}

fn local_offset() -> time::UtcOffset {
    let now = OffsetDateTime::now_utc();
    // Try the OS local offset; fall back to UTC.
    time::UtcOffset::current_local_offset().unwrap_or(now.offset())
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0usize;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{} B", bytes)
    } else {
        format!("{:.1} {}", v, UNITS[i])
    }
}

/// Convert Steam BBCode-ish descriptions (and HTML entities) into readable plain text.
pub fn strip_bbcode(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < n {
        if chars[i] == '[' {
            // find closing bracket
            if let Some(rel) = chars[i + 1..].iter().position(|&c| c == ']') {
                let close = i + 1 + rel;
                let tag: String = chars[i + 1..close].iter().collect();
                let lower = tag.to_ascii_lowercase();
                if lower == "img" {
                    // skip until [/img]
                    let rest: String = chars[close + 1..].iter().collect();
                    if let Some(end) = rest.to_ascii_lowercase().find("[/img]") {
                        i = close + 1 + end + "[/img]".len();
                        continue;
                    }
                }
                if lower == "*" {
                    out.push_str("• ");
                } else if lower == "/list" || lower == "list" || lower == "spoiler" || lower == "/spoiler" {
                    // drop list / spoiler tags, keep their contents
                } else if !lower.starts_with("url") && !lower.starts_with("/url") {
                    // drop other formatting tags
                }
                // skip tag; for [url=...] we just remove the opening tag
                i = close + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    let out = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");
    // Collapse excessive blank lines
    let mut cleaned = String::with_capacity(out.len());
    let mut blank_run = 0usize;
    for line in out.replace('\r', "").lines() {
        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run > 2 {
                continue;
            }
        } else {
            blank_run = 0;
        }
        cleaned.push_str(line.trim_end());
        cleaned.push('\n');
    }
    cleaned.trim().to_string()
}

/// Move a file, falling back to copy+delete across volumes.
pub fn move_file(src: &Path, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {}", e))?;
    }
    if std::fs::rename(src, dest).is_ok() {
        return Ok(());
    }
    std::fs::copy(src, dest).map_err(|e| format!("复制失败: {}", e))?;
    std::fs::remove_file(src).map_err(|e| format!("删除源文件失败: {}", e))?;
    Ok(())
}

/// Atomic-ish text write: write temp file in the same dir, then rename over target.
pub fn write_text_atomic(path: &Path, content: &str) -> Result<(), String> {
    let parent = path.parent().ok_or("无效路径")?;
    std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {}", e))?;
    let file_name = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = parent.join(format!(".{}.tmp{}", file_name, std::process::id()));
    std::fs::write(&tmp, content.as_bytes()).map_err(|e| format!("写入失败: {}", e))?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        // Windows rename fails if destination exists on some setups; retry after remove.
        let _ = std::fs::remove_file(path);
        if let Err(e2) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("写入失败: {} / {}", e, e2));
        }
    }
    Ok(())
}

/// Open a folder in File Explorer. If `select` is a file, try to select it.
pub fn open_folder(path: &Path, select: Option<&Path>) {
    let _ = std::fs::create_dir_all(path);
    #[cfg(windows)]
    {
        if let Some(sel) = select {
            let arg = format!("/select,\"{}\"", sel.display());
            let _ = Command::new("explorer").arg(arg).spawn();
            return;
        }
        let _ = Command::new("explorer").arg(path).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = select;
        let _ = Command::new("xdg-open").arg(path).spawn();
    }
}

/// Open an http(s) URL in the default browser.
pub fn open_url(url: &str) {
    #[cfg(windows)]
    {
        let _ = Command::new("cmd").args(["/C", "start", "", url]).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("xdg-open").arg(url).spawn();
    }
}

pub fn workshop_url(id: &str) -> String {
    format!("https://steamcommunity.com/sharedfiles/filedetails/?id={}", id)
}

/// Preview image extensions we recognize next to a VPK.
pub const PREVIEW_EXTS: [&str; 5] = ["jpg", "jpeg", "png", "gif", "bmp"];

/// Find the sibling preview image for a VPK (`<stem>.jpg` etc.).
pub fn preview_path_for(vpk: &Path) -> Option<PathBuf> {
    let stem = vpk.file_stem()?;
    let dir = vpk.parent()?;
    for ext in PREVIEW_EXTS {
        let cand = dir.join(format!("{}.{}", stem.to_string_lossy(), ext));
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Strip the "(TrueType)" / "(OpenType)" suffix Windows appends to registry font names.
fn clean_font_name(raw: &str) -> String {
    let mut s = raw.trim();
    for suf in [" (Truetype)", " (Opentype)", " (Truetype Collection)", " (All Res)"] {
        if s.len() >= suf.len() && s[s.len() - suf.len()..].eq_ignore_ascii_case(suf) {
            s = s[..s.len() - suf.len()].trim_end();
            break;
        }
    }
    s.trim().to_string()
}

/// Resolve a registry font file name ("msyh.ttc" or a full path) to an existing file.
fn resolve_font_file(file: &str) -> Option<PathBuf> {
    let p = Path::new(file);
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(ext.as_str(), "ttf" | "otf" | "ttc") {
        return None;
    }
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    let windir = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:////Windows"));
    let cand = windir.join("Fonts").join(file);
    if cand.is_file() {
        return Some(cand);
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let cand = PathBuf::from(local).join("Microsoft").join("Windows").join("Fonts").join(file);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

#[cfg(windows)]
fn read_font_registry() -> Vec<(String, String)> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
        KEY_READ, KEY_WOW64_64KEY, REG_SZ,
    };

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe { RegCloseKey(self.0) };
        }
    }

    let sub: Vec<u16> = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Fonts"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut entries: Vec<(String, String)> = Vec::new();
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let mut hk: HKEY = 0;
        let rc = unsafe {
            RegOpenKeyExW(root, sub.as_ptr(), 0, KEY_READ | KEY_WOW64_64KEY, &mut hk)
        };
        if rc != 0 {
            continue;
        }
        let key = Key(hk);
        let mut index = 0u32;
        loop {
            let mut name = [0u16; 512];
            let mut name_len = name.len() as u32;
            let mut data = [0u8; 4096];
            let mut data_len = data.len() as u32;
            let mut ty = 0u32;
            let rc = unsafe {
                RegEnumValueW(
                    key.0,
                    index,
                    name.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null(),
                    &mut ty,
                    data.as_mut_ptr(),
                    &mut data_len,
                )
            };
            if rc != 0 {
                break;
            }
            index += 1;
            if ty != REG_SZ {
                continue;
            }
            let raw_name = String::from_utf16_lossy(&name[..(name_len as usize).min(name.len())]);
            let raw_file = String::from_utf16_lossy(
                &data[..(data_len as usize).min(data.len())]
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect::<Vec<u16>>(),
            );
            let n = clean_font_name(raw_name.trim_matches('\0'));
            let f = raw_file.trim_matches('\0').trim().to_string();
            if !n.is_empty() && !f.is_empty() {
                entries.push((n, f));
            }
        }
    }
    entries
}

#[cfg(not(windows))]
fn read_font_registry() -> Vec<(String, String)> {
    Vec::new()
}

/// Installed system fonts as `(display name, font file)`, sorted by name and de-duplicated by path.
pub fn system_fonts() -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (name, file) in read_font_registry() {
        let Some(path) = resolve_font_file(&file) else { continue };
        let key = path.to_string_lossy().to_ascii_lowercase();
        if seen.iter().any(|k| *k == key) {
            continue;
        }
        seen.push(key);
        out.push((name, path));
    }
    out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bbcode_cleanup() {
        let s = "[h1]标题[/h1]\r\n\r\n[h2][b][url=https://x.y]链接[/url][/b][/h2]\n[img]https://img/x.jpg[/img]\n[*]一\n[*]二\n[spoiler]隐藏[/spoiler] &amp; more";
        let out = strip_bbcode(s);
        assert!(out.contains("标题"));
        assert!(out.contains("链接"));
        assert!(out.contains("• 一"));
        assert!(!out.contains("img"));
        assert!(!out.contains("https://img"));
        assert!(out.contains("隐藏 & more"));
    }

    #[test]
    fn rfc3339_roundtrip() {
        let s = rfc3339_from_unix(1_776_352_548);
        assert_eq!(parse_rfc3339(&s), Some(1_776_352_548));
        assert_eq!(parse_rfc3339(""), None);
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1024), "1.0 KB");
        assert_eq!(human_size(65_567_453), "62.5 MB");
    }

    #[test]
    fn font_name_cleanup() {
        assert_eq!(clean_font_name("Arial (TrueType)"), "Arial");
        assert_eq!(clean_font_name("Microsoft YaHei & Microsoft YaHei UI (TrueType)"), "Microsoft YaHei & Microsoft YaHei UI");
        assert_eq!(clean_font_name("DengXian (OpenType)"), "DengXian");
        assert_eq!(clean_font_name("SimSun (TrueType Collection)"), "SimSun");
        assert_eq!(clean_font_name("  Some Font  "), "Some Font");
    }

    #[test]
    fn font_file_resolution_filters_extensions() {
        assert!(resolve_font_file("does-not-exist-xyz.ttf").is_none());
        assert!(resolve_font_file("vgaoem.fon").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn system_fonts_lists_installed_files() {
        let fonts = system_fonts();
        assert!(!fonts.is_empty(), "expected at least one installed system font");
        assert!(fonts.iter().all(|(name, p)| !name.is_empty() && p.is_file()));
        // Sorted by display name.
        let mut sorted = fonts.clone();
        sorted.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
        assert_eq!(sorted, fonts);
    }
}
