//! Steam Workshop public API access (details, updates metadata) + file download.

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::ipselect;

pub const L4D2_APP_ID: u64 = 550;
const DETAILS_URL: &str = "https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/";
const COLLECTION_URL: &str = "https://api.steampowered.com/ISteamRemoteStorage/GetCollectionDetails/v1/";
const USER_AGENT: &str = "VPKeeper/0.2";
const BATCH_SIZE: usize = 100;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RemoteDetail {
    pub id: String,
    /// 1 = OK, 9 = not found, etc.
    pub result: i64,
    pub consumer_app_id: u64,
    pub title: String,
    pub description: String,
    pub creator: String,
    pub file_size: u64,
    pub filename: String,
    pub time_created: i64,
    pub time_updated: i64,
    pub file_url: String,
    pub preview_url: String,
    pub tags: Vec<String>,
    pub banned: bool,
}

impl RemoteDetail {
    pub fn is_ok(&self) -> bool {
        self.result == 1
    }
}

fn agent_with_timeouts(connect_secs: u64, read_secs: u64) -> ureq::Agent {
    let builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(connect_secs))
        .timeout_read(Duration::from_secs(read_secs))
        .user_agent(USER_AGENT);
    // ureq's native-tls feature is not enabled implicitly: the connector must be supplied.
    match ureq::native_tls::TlsConnector::builder().build() {
        Ok(tls) => builder.tls_connector(std::sync::Arc::new(tls)).build(),
        Err(_) => builder.build(),
    }
}

fn agent() -> ureq::Agent {
    agent_with_timeouts(10, 30)
}

fn json_str(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn json_i64(v: &Value, key: &str) -> i64 {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_i64().unwrap_or_else(|| n.as_f64().map(|f| f as i64).unwrap_or(0)),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

fn json_u64(v: &Value, key: &str) -> u64 {
    json_i64(v, key).max(0) as u64
}

pub fn parse_details_response(text: &str) -> Result<Vec<RemoteDetail>, String> {
    let root: Value = serde_json::from_str(text).map_err(|e| format!("Steam 接口返回了无法解析的内容: {}", e))?;
    let resp = root.get("response").ok_or("Steam 接口响应缺少 response 字段")?;
    let arr = resp
        .get("publishedfiledetails")
        .and_then(|v| v.as_array())
        .ok_or("Steam 接口响应缺少 publishedfiledetails")?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let tags = item
            .get("tags")
            .and_then(|t| t.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|t| {
                        let s = t.get("tag").and_then(|x| x.as_str()).or_else(|| t.as_str()).unwrap_or("");
                        if s.trim().is_empty() {
                            None
                        } else {
                            Some(s.trim().to_string())
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        out.push(RemoteDetail {
            id: json_str(item, "publishedfileid"),
            result: json_i64(item, "result"),
            consumer_app_id: json_u64(item, "consumer_app_id"),
            title: json_str(item, "title"),
            description: json_str(item, "description"),
            creator: json_str(item, "creator"),
            file_size: json_u64(item, "file_size"),
            filename: json_str(item, "filename"),
            time_created: json_i64(item, "time_created"),
            time_updated: json_i64(item, "time_updated"),
            file_url: json_str(item, "file_url"),
            preview_url: json_str(item, "preview_url"),
            tags,
            banned: json_bool(item, "banned"),
        });
    }
    Ok(out)
}

fn json_bool(v: &Value, key: &str) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => s == "1" || s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// POST a form to a Steam endpoint with retry/backoff on transient failures.
fn post_form_text(url: &str, form: &[(String, String)]) -> Result<String, String> {
    let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let ag = agent();
    let mut last_err = String::new();
    for attempt in 0..4u32 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(1200 * attempt as u64));
        }
        match ag.post(url).send_form(&pairs) {
            Ok(resp) => match resp.into_string() {
                Ok(t) => return Ok(t),
                Err(e) => last_err = format!("读取 Steam 响应失败: {}", e),
            },
            Err(ureq::Error::Status(code, _)) => {
                last_err = format!("Steam 接口返回 HTTP {}", code);
                // Retry only transient errors; give up on client errors like 400/403/404.
                if !(code == 408 || code == 429 || code >= 500) {
                    break;
                }
            }
            Err(e) => last_err = format!("网络错误: {}", e),
        }
    }
    Err(last_err)
}

/// Fetch details for up to 100 IDs (single request) with retry/backoff.
pub fn fetch_details_batch(ids: &[String]) -> Result<Vec<RemoteDetail>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut form: Vec<(String, String)> = Vec::with_capacity(ids.len() + 1);
    form.push(("itemcount".to_string(), ids.len().to_string()));
    for (i, id) in ids.iter().enumerate() {
        form.push((format!("publishedfileids[{}]", i), id.clone()));
    }
    let text = post_form_text(DETAILS_URL, &form)?;
    parse_details_response(&text)
}

/// Parse `GetCollectionDetails` response into sorted child IDs (`Ok(vec![])` if not a collection).
pub fn parse_collection_response(text: &str) -> Result<Vec<String>, String> {
    let root: Value = serde_json::from_str(text).map_err(|e| format!("Steam 接口返回了无法解析的内容: {}", e))?;
    let arr = root
        .get("response")
        .and_then(|r| r.get("collectiondetails"))
        .and_then(|v| v.as_array())
        .ok_or("Steam 接口响应缺少 collectiondetails")?;
    let Some(first) = arr.first() else {
        return Ok(Vec::new());
    };
    if json_i64(first, "result") != 1 {
        return Ok(Vec::new());
    }
    let mut kids: Vec<(i64, String)> = first
        .get("children")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|c| {
                    let id = json_str(c, "publishedfileid");
                    if id.is_empty() || !id.chars().all(|ch| ch.is_ascii_digit()) {
                        return None;
                    }
                    Some((json_i64(c, "sortorder"), id))
                })
                .collect()
        })
        .unwrap_or_default();
    kids.sort_by_key(|(order, _)| *order);
    let mut out: Vec<String> = Vec::new();
    for (_, id) in kids {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    Ok(out)
}

/// Children of a workshop collection (`Ok(vec![])` when `id` is an ordinary item or unavailable).
pub fn fetch_collection_children(id: &str) -> Result<Vec<String>, String> {
    let form = vec![
        ("collectioncount".to_string(), "1".to_string()),
        ("publishedfileids[0]".to_string(), id.to_string()),
    ];
    let text = post_form_text(COLLECTION_URL, &form)?;
    parse_collection_response(&text)
}

/// One entry of a workshop item's "Required items" (必需物品) block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequiredRef {
    pub id: String,
    pub title: String,
}

fn html_unescape_basic(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        rest = &rest[pos..];
        let decoded = rest.find(';').and_then(|semi| {
            let ent = &rest[1..semi];
            let ch = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" => Some('\''),
                "nbsp" => Some(' '),
                _ => {
                    let code = ent
                        .strip_prefix("#x")
                        .or_else(|| ent.strip_prefix("#X"))
                        .and_then(|h| u32::from_str_radix(h, 16).ok())
                        .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse::<u32>().ok()));
                    code.and_then(char::from_u32)
                }
            };
            ch.map(|c| (c, semi))
        });
        match decoded {
            Some((c, semi)) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn html_tag_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let lower = tag.to_ascii_lowercase();
    let key = format!("{}=\"", name);
    let pos = lower.find(&key)?;
    let start = pos + key.len();
    let end = tag[start..].find('"')? + start;
    Some(&tag[start..end])
}

/// Parse the "Required items" block of a classic server-rendered workshop page.
/// `Some(vec![])` means a classic page that lists no required items; `None` means
/// the page was not the classic layout (e.g. the JS shell) so nothing could be read.
pub fn parse_required_page(html: &str) -> Option<Vec<RequiredRef>> {
    let start_pos = match html.find("requiredItemsContainer").or_else(|| html.find("id=\"RequiredItems\"")) {
        Some(p) => p,
        None => {
            let classic = html.contains("id=\"rightContents\"") || html.contains("id=\"sharedfiles_content_ctn\"");
            return if classic { Some(Vec::new()) } else { None };
        }
    };
    let open_end = html[start_pos..].find('>')? + start_pos + 1;
    let rest = &html[open_end..];
    let mut out: Vec<RequiredRef> = Vec::new();
    let mut i = 0usize;
    loop {
        let tail = &rest[i..];
        let trimmed = tail.trim_start();
        let skipped = tail.len() - trimmed.len();
        if trimmed.is_empty() || trimmed.starts_with("</") {
            break;
        }
        let Some(after_a) = trimmed.strip_prefix("<a ").or_else(|| trimmed.strip_prefix("<a\n")) else {
            break;
        };
        let _ = after_a;
        let Some(close) = trimmed.find("</a>") else {
            break;
        };
        let chunk = &trimmed[..close];
        let tag_end = chunk.find('>').unwrap_or(chunk.len());
        let tag = &chunk[..tag_end];
        if let Some(href) = html_tag_attr(tag, "href") {
            let href_decoded = html_unescape_basic(href);
            if let Some(id) = extract_id_from_token(&href_decoded) {
                let title = chunk
                    .find("requiredItem")
                    .and_then(|p| {
                        let after = &chunk[p..];
                        let gt = after.find('>')? + 1;
                        let inner = &after[gt..];
                        let end = inner.find("</div>")?;
                        let text = html_unescape_basic(&inner[..end]);
                        let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
                        if joined.is_empty() {
                            None
                        } else {
                            Some(joined)
                        }
                    })
                    .unwrap_or_default();
                if !out.iter().any(|r| r.id == id) {
                    out.push(RequiredRef { id, title });
                }
            }
        }
        i += skipped + close + "</a>".len();
    }
    Some(out)
}

/// Scrape a workshop item page for its "Required items" list (`Ok(vec![])` if none).
pub fn fetch_required_items(id: &str) -> Result<Vec<RequiredRef>, String> {
    let id = id.trim();
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return Err("工坊 ID 无效".to_string());
    }
    let urls = [
        format!("https://steamcommunity.com/workshop/filedetails/?id={}", id),
        format!("https://steamcommunity.com/sharedfiles/filedetails/?id={}", id),
    ];
    let ag = agent_with_timeouts(10, 20);
    let mut last_err = String::new();
    for attempt in 0..3u32 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(700 * attempt as u64));
        }
        let url = &urls[(attempt as usize) % urls.len()];
        let resp = match ag.get(url).call() {
            Ok(r) => r,
            Err(ureq::Error::Status(code, _)) => {
                last_err = format!("Steam 社区页返回 HTTP {}", code);
                continue;
            }
            Err(e) => {
                last_err = format!("网络错误: {}", e);
                continue;
            }
        };
        let mut buf = Vec::new();
        if resp.into_reader().take(4 * 1024 * 1024).read_to_end(&mut buf).is_err() {
            last_err = "读取 Steam 社区页失败".to_string();
            continue;
        }
        let html = String::from_utf8_lossy(&buf);
        if let Some(reqs) = parse_required_page(&html) {
            return Ok(reqs);
        }
        last_err = "Steam 社区页未返回经典页面结构".to_string();
    }
    Err(last_err)
}

/// Extract workshop IDs from free-form user input: Steam links and/or numeric IDs,
/// separated by whitespace, commas or semicolons. Order preserved, duplicates removed.
pub fn parse_workshop_input(input: &str) -> Result<Vec<String>, String> {
    let mut ids: Vec<String> = Vec::new();
    for raw in input.split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | ';' | '；' | '、' | '|')) {
        let tok = raw.trim().trim_matches(|c| matches!(c, '"' | '\'' | '<' | '>' | '(' | ')' | '（' | '）'));
        if tok.is_empty() {
            continue;
        }
        let id = extract_id_from_token(tok)
            .ok_or_else(|| format!("无法识别的工坊链接或 ID: {}", tok))?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    if ids.is_empty() {
        return Err("请输入创意工坊链接或 ID".to_string());
    }
    Ok(ids)
}

fn normalize_workshop_id(digits: &str) -> Option<String> {
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n = digits.parse::<u64>().ok()?;
    if n == 0 {
        return None;
    }
    Some(n.to_string())
}

fn extract_id_from_token(tok: &str) -> Option<String> {
    if let Some(id) = normalize_workshop_id(tok) {
        return Some(id);
    }
    let lower = tok.to_ascii_lowercase();
    let is_steam = lower.contains("steamcommunity.com") || lower.starts_with("steam://");
    if !is_steam {
        return None;
    }
    // Query parameter: ?id=123 / &id=123 / &publishedfileid=123
    for marker in ["?id=", "&id=", "?publishedfileid=", "&publishedfileid="] {
        if let Some(pos) = lower.find(marker) {
            let rest = &tok[pos + marker.len()..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Some(id) = normalize_workshop_id(&digits) {
                return Some(id);
            }
        }
    }
    // steam://url/CommunityFilePage/123 or any steam://.../<digits>
    if let Some(pos) = lower.rfind('/') {
        let rest = &tok[pos + 1..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        return normalize_workshop_id(&digits);
    }
    None
}

/// Steam's `filename` field may include a folder path or legacy prefixes; keep the base name.
pub fn clean_workshop_filename(filename: &str) -> String {
    let unified = filename.replace('\\', "/");
    let base = unified.rsplit('/').next().unwrap_or("").trim().to_string();
    let lower = base.to_ascii_lowercase();
    for prefix in ["my l4d2addons", "myl4d2addons"] {
        if lower.starts_with(prefix) {
            return base[prefix.len()..]
                .trim_start_matches(|c| c == ' ' || c == '_' || c == '-')
                .to_string();
        }
    }
    base
}

/// Fetch details for an arbitrary number of IDs, 100 per request.
pub fn fetch_details(ids: &[String]) -> Result<Vec<RemoteDetail>, String> {
    let mut clean: Vec<String> = Vec::new();
    for id in ids {
        let id = id.trim();
        if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) && !clean.iter().any(|x| x == id) {
            clean.push(id.to_string());
        }
    }
    let mut out = Vec::new();
    for chunk in clean.chunks(BATCH_SIZE) {
        let mut part = fetch_details_batch(chunk)?;
        out.append(&mut part);
    }
    Ok(out)
}

const BLOCK_SIZE: u64 = 5 * 1024 * 1024;
const MAX_DOWNLOAD_THREADS: usize = 8;
const REFERER: &str = "https://steamcommunity.com/";

/// Why a download attempt stopped. `RangeUnsupported` is internal to `download_once`.
enum AttemptError {
    Canceled,
    RangeUnsupported,
    Failed(String),
}

/// `CalculateThreadCount` from lytvpk: 5 MB blocks, capped by the block count and `max_threads`.
pub fn calculate_thread_count(file_size: u64, max_threads: usize) -> usize {
    ipselect::calculate_thread_count(file_size, max_threads.max(1), BLOCK_SIZE)
}

fn is_identity_or_empty(enc: &str) -> bool {
    let e = enc.trim();
    e.is_empty() || e.eq_ignore_ascii_case("identity")
}

/// Parse `Content-Range: bytes <start>-<end>/<total>` (a `*` total is treated as invalid).
pub fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let v = value.trim();
    let (unit, rest) = v.split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range, total) = rest.trim().split_once('/')?;
    let (a, b) = range.split_once('-')?;
    let start: u64 = a.trim().parse().ok()?;
    let end: u64 = b.trim().parse().ok()?;
    let total: u64 = total.trim().parse().ok()?;
    if end < start || total == 0 || end >= total {
        return None;
    }
    Some((start, end, total))
}

/// Strong ETag value, or `None` for missing / weak (`W/"..."`) validators.
pub fn strong_etag(header: Option<&str>) -> Option<String> {
    let v = header?.trim();
    if v.is_empty() || v.len() >= 2 && v[..2].eq_ignore_ascii_case("W/") {
        return None;
    }
    if !v.starts_with('"') || !v.ends_with('"') || v.len() < 2 {
        return None;
    }
    Some(v.to_string())
}

#[cfg(windows)]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_write(buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write whole buffer",
            ));
        }
        offset += n as u64;
        buf = &buf[n..];
    }
    Ok(())
}

#[cfg(unix)]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    while !buf.is_empty() {
        let n = file.write_at(buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write whole buffer",
            ));
        }
        offset += n as u64;
        buf = &buf[n..];
    }
    Ok(())
}

/// Probe `Range: bytes=0-0`: returns `(total_size, strong_etag)` when byte ranges with a strong
/// validator are usable, `RangeUnsupported` otherwise (lytvpk falls back to one connection then).
fn probe_range(agent: &ureq::Agent, url: &str, expected_total: u64) -> Result<(u64, String), AttemptError> {
    let resp = agent
        .get(url)
        .set("Range", "bytes=0-0")
        .set("User-Agent", ipselect::BROWSER_UA)
        .set("Referer", REFERER)
        .set("Accept-Encoding", "identity")
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => AttemptError::Failed(format!("下载失败: HTTP {}", code)),
            other => AttemptError::Failed(format!("下载失败: {}", other)),
        })?;
    let status = resp.status();
    if status == 200 {
        return Err(AttemptError::RangeUnsupported);
    }
    if status != 206 {
        return Err(AttemptError::Failed(format!("下载失败: HTTP {}", status)));
    }
    if let Some(enc) = resp.header("Content-Encoding") {
        if !is_identity_or_empty(enc) {
            return Err(AttemptError::RangeUnsupported);
        }
    }
    let Some((start, end, total)) = resp.header("Content-Range").and_then(parse_content_range) else {
        return Err(AttemptError::RangeUnsupported);
    };
    if start != 0 || end != 0 || total == 0 {
        return Err(AttemptError::RangeUnsupported);
    }
    if expected_total > 0 && total != expected_total {
        return Err(AttemptError::RangeUnsupported);
    }
    if let Some(cl) = resp.header("Content-Length") {
        if cl.trim() != "1" {
            return Err(AttemptError::RangeUnsupported);
        }
    }
    let Some(etag) = strong_etag(resp.header("ETag")) else {
        return Err(AttemptError::RangeUnsupported);
    };
    // Drain the single body byte so the connection can be reused.
    let mut reader = resp.into_reader();
    let mut one = [0u8; 1];
    let _ = reader.read(&mut one);
    Ok((total, etag))
}

enum BlockErr {
    Stopped,
    RangeUnsupported,
    Failed(String),
}

#[allow(clippy::too_many_arguments)]
fn download_block(
    agent: &ureq::Agent,
    url: &str,
    start: u64,
    end: u64,
    total: u64,
    etag: &str,
    file: &File,
    done: &std::sync::atomic::AtomicU64,
    stop: &AtomicBool,
    cancel: &AtomicBool,
) -> Result<(), BlockErr> {
    let range = format!("bytes={}-{}", start, end);
    let resp = agent
        .get(url)
        .set("Range", &range)
        .set("If-Range", etag)
        .set("User-Agent", ipselect::BROWSER_UA)
        .set("Referer", REFERER)
        .set("Accept", "*/*")
        .set("Accept-Encoding", "identity")
        .call();
    let resp = match resp {
        Ok(r) => r,
        Err(ureq::Error::Status(code, _)) => return Err(BlockErr::Failed(format!("HTTP {}", code))),
        Err(e) => {
            if stop.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) {
                return Err(BlockErr::Stopped);
            }
            return Err(BlockErr::Failed(format!("网络错误: {}", e)));
        }
    };
    let status = resp.status();
    if status == 200 {
        return Err(BlockErr::RangeUnsupported);
    }
    if status != 206 {
        return Err(BlockErr::Failed(format!("HTTP {}", status)));
    }
    if let Some(enc) = resp.header("Content-Encoding") {
        if !is_identity_or_empty(enc) {
            return Err(BlockErr::Failed(format!("不支持的传输编码: {}", enc)));
        }
    }
    let expected_len = end - start + 1;
    let cr = resp.header("Content-Range").and_then(parse_content_range);
    match cr {
        Some((rs, re, rt)) if rs == start && re == end && rt == total => {}
        _ => {
            return Err(BlockErr::Failed(format!(
                "分块 {} 的 Content-Range 与请求不一致",
                start / BLOCK_SIZE + 1
            )));
        }
    }
    if let Some(cl) = resp
        .header("Content-Length")
        .and_then(|v| v.trim().parse::<u64>().ok())
    {
        if cl != expected_len {
            return Err(BlockErr::Failed("响应长度与请求的分块不一致".to_string()));
        }
    }
    if strong_etag(resp.header("ETag")).as_deref() != Some(etag) {
        return Err(BlockErr::Failed("文件版本已变化（ETag 不一致）".to_string()));
    }

    let mut reader = resp.into_reader();
    let mut buf = vec![0u8; 256 * 1024];
    let mut offset = start;
    let mut result: Result<(), BlockErr> = Ok(());
    loop {
        if stop.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) {
            result = Err(BlockErr::Stopped);
            break;
        }
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                result = Err(BlockErr::Failed(format!("读取失败: {}", e)));
                break;
            }
        };
        if offset + n as u64 > end + 1 {
            result = Err(BlockErr::Failed("响应超出了请求的分块范围".to_string()));
            break;
        }
        if let Err(e) = write_all_at(file, &buf[..n], offset) {
            result = Err(BlockErr::Failed(format!("写入临时文件失败: {}", e)));
            break;
        }
        offset += n as u64;
        done.fetch_add(n as u64, Ordering::Relaxed);
    }
    match result {
        Ok(()) => {
            if offset - start != expected_len {
                done.fetch_sub(offset - start, Ordering::Relaxed);
                Err(BlockErr::Failed(format!(
                    "分块数据不完整（{}/{} 字节）",
                    offset - start,
                    expected_len
                )))
            } else {
                Ok(())
            }
        }
        Err(e) => {
            done.fetch_sub(offset - start, Ordering::Relaxed);
            Err(e)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn chunk_worker(
    agent: &ureq::Agent,
    url: &str,
    file: &File,
    total: u64,
    etag: &str,
    nblocks: usize,
    next: &std::sync::atomic::AtomicUsize,
    done: &std::sync::atomic::AtomicU64,
    stop: &AtomicBool,
    first_err: &std::sync::Mutex<Option<AttemptError>>,
    cancel: &AtomicBool,
) {
    loop {
        if stop.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) {
            return;
        }
        let idx = next.fetch_add(1, Ordering::Relaxed);
        if idx >= nblocks {
            return;
        }
        let start = idx as u64 * BLOCK_SIZE;
        let end = (start + BLOCK_SIZE).min(total) - 1;
        let mut last_err = String::new();
        let mut range_unsupported = false;
        let mut ok = false;
        for attempt in 0..3u32 {
            if attempt > 0 {
                // Back off `attempt` seconds, staying responsive to cancel/stop.
                let mut waited = 0u32;
                while waited < attempt * 1000 {
                    if stop.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                    waited += 100;
                }
            }
            match download_block(agent, url, start, end, total, etag, file, done, stop, cancel) {
                Ok(()) => {
                    ok = true;
                    break;
                }
                Err(BlockErr::Stopped) => return,
                Err(BlockErr::RangeUnsupported) => {
                    range_unsupported = true;
                    break;
                }
                Err(BlockErr::Failed(e)) => last_err = e,
            }
        }
        if !ok {
            let err = if range_unsupported {
                AttemptError::RangeUnsupported
            } else {
                AttemptError::Failed(format!("分块 {} 下载失败: {}", idx + 1, last_err))
            };
            let mut guard = first_err.lock().unwrap();
            let replace = match (&*guard, &err) {
                (None, _) => true,
                (Some(AttemptError::Failed(_)), AttemptError::RangeUnsupported) => true,
                _ => false,
            };
            if replace {
                *guard = Some(err);
            }
            stop.store(true, Ordering::Relaxed);
            return;
        }
    }
}

/// Parallel byte-range download: 5 MB blocks, `threads` workers, strong-ETag validation,
/// per-block retries and preallocated output (lytvpk's `processChunkedDownload`).
#[allow(clippy::too_many_arguments)]
fn download_chunked<F: FnMut(u64, u64)>(
    agent: &ureq::Agent,
    url: &str,
    dest: &Path,
    total: u64,
    etag: &str,
    threads: usize,
    cancel: &AtomicBool,
    progress: &mut F,
) -> Result<u64, AttemptError> {
    let file = File::create(dest).map_err(|e| AttemptError::Failed(format!("创建临时文件失败: {}", e)))?;
    file.set_len(total)
        .map_err(|e| AttemptError::Failed(format!("预分配临时文件失败: {}", e)))?;
    let nblocks = ((total + BLOCK_SIZE - 1) / BLOCK_SIZE) as usize;
    let workers = threads.min(nblocks).max(1);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::atomic::AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    let left = std::sync::atomic::AtomicUsize::new(workers);
    let first_err: std::sync::Mutex<Option<AttemptError>> = std::sync::Mutex::new(None);

    progress(0, total);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                chunk_worker(
                    agent, url, &file, total, etag, nblocks, &next, &done, &stop, &first_err, cancel,
                );
                left.fetch_sub(1, Ordering::Relaxed);
            });
        }
        let mut last_reported = 0u64;
        let mut last_time = Instant::now();
        loop {
            if left.load(Ordering::Relaxed) == 0 {
                break;
            }
            if cancel.load(Ordering::Relaxed) {
                stop.store(true, Ordering::Relaxed);
            }
            let d = done.load(Ordering::Relaxed).min(total);
            if d != last_reported
                && (d - last_reported >= 256 * 1024 || last_time.elapsed() >= Duration::from_millis(150))
            {
                last_reported = d;
                last_time = Instant::now();
                progress(d, total);
            }
            std::thread::sleep(Duration::from_millis(60));
        }
        let d = done.load(Ordering::Relaxed).min(total);
        if d > last_reported {
            progress(d, total);
        }
    });

    if cancel.load(Ordering::Relaxed) {
        return Err(AttemptError::Canceled);
    }
    let err = first_err.into_inner().unwrap();
    if let Some(e) = err {
        return Err(e);
    }
    if done.load(Ordering::Relaxed) != total {
        return Err(AttemptError::Failed("分块下载未完整完成".to_string()));
    }
    let _ = file.sync_all();
    match file.metadata() {
        Ok(m) if m.len() == total => Ok(total),
        _ => Err(AttemptError::Failed("下载文件大小与预期不一致".to_string())),
    }
}

/// Single-connection streaming download with up to 3 attempts.
fn download_single<F: FnMut(u64, u64)>(
    agent: &ureq::Agent,
    url: &str,
    dest: &Path,
    expected_size: u64,
    cancel: &AtomicBool,
    progress: &mut F,
) -> Result<u64, AttemptError> {
    let mut last_err = String::new();
    for attempt in 0..3u32 {
        if attempt > 0 {
            for _ in 0..(attempt * 20) {
                if cancel.load(Ordering::Relaxed) {
                    return Err(AttemptError::Canceled);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(AttemptError::Canceled);
        }
        let resp = match agent
            .get(url)
            .set("User-Agent", ipselect::BROWSER_UA)
            .set("Referer", REFERER)
            .set("Accept", "*/*")
            .set("Accept-Encoding", "identity")
            .call()
        {
            Ok(r) => r,
            Err(ureq::Error::Status(code, _)) => {
                last_err = format!("下载失败: HTTP {}", code);
                if code == 404 || code == 403 {
                    break;
                }
                continue;
            }
            Err(e) => {
                last_err = format!("下载失败: {}", e);
                continue;
            }
        };
        if let Some(enc) = resp.header("Content-Encoding") {
            if !is_identity_or_empty(enc) {
                return Err(AttemptError::Failed(format!("不支持的传输编码: {}", enc)));
            }
        }
        let ctype = resp
            .header("Content-Type")
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if ctype == "text/html" || ctype == "application/json" {
            return Err(AttemptError::Failed(format!(
                "下载地址返回了 {} 而不是文件",
                ctype
            )));
        }
        let total = resp
            .header("Content-Length")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(expected_size);
        let mut reader = resp.into_reader();
        let file = File::create(dest).map_err(|e| AttemptError::Failed(format!("创建临时文件失败: {}", e)))?;
        let mut writer = BufWriter::with_capacity(256 * 1024, file);
        let mut buf = vec![0u8; 64 * 1024];
        let mut done = 0u64;
        let mut last_reported = 0u64;
        progress(0, total);
        let mut net_err: Option<String> = None;
        let mut local_err: Option<String> = None;
        loop {
            if cancel.load(Ordering::Relaxed) {
                drop(writer);
                let _ = std::fs::remove_file(dest);
                return Err(AttemptError::Canceled);
            }
            let n = match reader.read(&mut buf) {
                Ok(n) => n,
                Err(e) => {
                    net_err = Some(format!("下载中断: {}", e));
                    break;
                }
            };
            if n == 0 {
                break;
            }
            if let Err(e) = writer.write_all(&buf[..n]) {
                local_err = Some(format!("写入临时文件失败: {}", e));
                break;
            }
            done += n as u64;
            if done - last_reported >= 256 * 1024 || (total > 0 && done >= total) {
                last_reported = done;
                if total > 0 {
                    progress(done.min(total), total);
                } else {
                    progress(done, done);
                }
            }
        }
        if let Some(e) = local_err {
            drop(writer);
            let _ = std::fs::remove_file(dest);
            return Err(AttemptError::Failed(e));
        }
        if let Some(e) = net_err {
            drop(writer);
            let _ = std::fs::remove_file(dest);
            last_err = e;
            continue;
        }
        if let Err(e) = writer.flush() {
            drop(writer);
            let _ = std::fs::remove_file(dest);
            return Err(AttemptError::Failed(format!("写入临时文件失败: {}", e)));
        }
        drop(writer);
        progress(done, if total > 0 { total } else { done });
        if expected_size > 0 && done != expected_size {
            let _ = std::fs::remove_file(dest);
            last_err = format!(
                "文件大小校验失败: 期望 {} 字节，实际 {} 字节",
                expected_size, done
            );
            continue;
        }
        if done == 0 {
            let _ = std::fs::remove_file(dest);
            last_err = "下载到的文件为空".to_string();
            continue;
        }
        return Ok(done);
    }
    if last_err.is_empty() {
        last_err = "下载失败".to_string();
    }
    Err(AttemptError::Failed(last_err))
}

/// One download attempt with a specific agent (which may be pinned to a selected IP).
fn download_once<F: FnMut(u64, u64)>(
    agent: &ureq::Agent,
    url: &str,
    dest: &Path,
    expected_size: u64,
    cancel: &AtomicBool,
    progress: &mut F,
) -> Result<u64, AttemptError> {
    let mut total = expected_size;
    let mut probed: Option<(u64, String)> = None;
    if total > 0 && calculate_thread_count(total, MAX_DOWNLOAD_THREADS) > 1 {
        match probe_range(agent, url, total) {
            Ok((t, etag)) => probed = Some((t, etag)),
            // Ranges unusable or the probe failed: a single stream retries on its own.
            Err(AttemptError::RangeUnsupported) | Err(AttemptError::Failed(_)) => {
                return download_single(agent, url, dest, expected_size, cancel, progress);
            }
            Err(e) => return Err(e),
        }
    }
    if let Some((t, etag)) = probed {
        total = t;
        let threads = calculate_thread_count(total, MAX_DOWNLOAD_THREADS);
        if threads > 1 {
            match download_chunked(agent, url, dest, total, &etag, threads, cancel, progress) {
                Ok(n) => return Ok(n),
                Err(AttemptError::RangeUnsupported) => {
                    let _ = std::fs::remove_file(dest);
                    // Ranges turned out to be unusable: restart with a single connection.
                }
                Err(e) => return Err(e),
            }
        }
    } else if total == 0 {
        // Unknown size: ask for one byte to learn the total and ETag (also warms the connection).
        match probe_range(agent, url, 0) {
            Ok((t, etag)) => {
                if calculate_thread_count(t, MAX_DOWNLOAD_THREADS) > 1 {
                    match download_chunked(agent, url, dest, t, &etag, calculate_thread_count(t, MAX_DOWNLOAD_THREADS), cancel, progress) {
                        Ok(n) => return Ok(n),
                        Err(AttemptError::RangeUnsupported) => {
                            let _ = std::fs::remove_file(dest);
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
            Err(AttemptError::RangeUnsupported) | Err(AttemptError::Failed(_)) => {}
            Err(AttemptError::Canceled) => return Err(AttemptError::Canceled),
        }
    }
    download_single(agent, url, dest, expected_size, cancel, progress)
}

/// Download `url` into `dest` (which is removed on error/cancel), verifying the size.
///
/// Files over 5 MB are fetched as 5 MB blocks over up to 8 parallel connections with
/// `If-Range` / ETag validation; when the CDN cannot serve ranges or lacks a strong ETag the
/// transfer falls back to a single connection. When IP acceleration is enabled the connection
/// is pinned to the fastest CDN IP selected by `ipselect` (system DNS otherwise), and a failed
/// auto-selected IP triggers one fresh selection before giving up.
pub fn download_file<F: FnMut(u64, u64)>(
    url: &str,
    dest: &Path,
    expected_size: u64,
    cancel: &AtomicBool,
    mut progress: F,
) -> Result<u64, String> {
    if url.trim().is_empty() {
        return Err("下载地址为空".to_string());
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建临时目录失败: {}", e))?;
    }
    let cfg = crate::config::load_config();
    let cdn_host = ipselect::host_from_url(url).filter(|h| ipselect::is_steam_cdn_host(h));
    let ip_enabled = cfg.ip_optimize();
    let fixed_ip = cfg.ip_fixed();
    let operator = cfg.ip_operator();
    let auto_ip = ip_enabled && cdn_host.is_some() && fixed_ip.is_empty();
    let mut reselected = false;

    loop {
        let selection = if ip_enabled && cdn_host.is_some() {
            ipselect::best_ip(true, &fixed_ip, &operator)
        } else {
            None
        };
        let ip = selection.as_ref().map(|s| s.ip.as_str());
        let agent = ipselect::download_agent(cdn_host.as_deref(), ip);
        match download_once(&agent, url, dest, expected_size, cancel, &mut progress) {
            Ok(n) => return Ok(n),
            Err(AttemptError::Canceled) => {
                let _ = std::fs::remove_file(dest);
                return Err("已取消".to_string());
            }
            Err(AttemptError::RangeUnsupported) => {
                // download_once handles the fallback itself; treat as failure if it leaks out.
                let _ = std::fs::remove_file(dest);
                return Err("分块下载不可用".to_string());
            }
            Err(AttemptError::Failed(e)) => {
                let _ = std::fs::remove_file(dest);
                if cancel.load(Ordering::Relaxed) {
                    return Err("已取消".to_string());
                }
                // Client errors say nothing about the chosen IP, so don't reselect for them.
                let ip_related = !(e.contains("HTTP 403") || e.contains("HTTP 404"));
                if auto_ip && selection.is_some() && !reselected && ip_related {
                    // The chosen IP may be dead: drop the cache, select again and retry once.
                    reselected = true;
                    ipselect::invalidate_selection();
                    continue;
                }
                return Err(e);
            }
        }
    }
}

/// Small GET used for preview images (capped size).
pub fn http_get_bytes(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    if url.trim().is_empty() {
        return Err("地址为空".to_string());
    }
    let ag = agent_with_timeouts(10, 20);
    let resp = ag
        .get(url)
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => format!("HTTP {}", code),
            other => format!("{}", other),
        })?;
    let mut buf = Vec::new();
    resp.into_reader()
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("读取失败: {}", e))?;
    if buf.len() > max_bytes {
        return Err("图片过大".to_string());
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "response": {
        "result": 1,
        "resultcount": 2,
        "publishedfiledetails": [
          {
            "publishedfileid": "3659983306",
            "result": 1,
            "creator": "76561198000000000",
            "creator_app_id": 550,
            "consumer_app_id": 550,
            "filename": "",
            "file_size": "19542809",
            "file_url": "https://cdn.steamusercontent.com/ugc/1/ABC/",
            "preview_url": "https://images.steamusercontent.com/ugc/2/DEF/",
            "title": "EFT MP153",
            "description": "desc",
            "time_created": 1770227881,
            "time_updated": 1770227900,
            "visibility": 0,
            "banned": 0,
            "tags": [{"tag": "UI"}, {"tag": "Weapons"}]
          },
          {
            "publishedfileid": "2748125283",
            "result": 9
          }
        ]
      }
    }"#;

    #[test]
    fn parses_details_response_leniently() {
        let v = parse_details_response(SAMPLE).unwrap();
        assert_eq!(v.len(), 2);
        let a = &v[0];
        assert_eq!(a.id, "3659983306");
        assert!(a.is_ok());
        assert_eq!(a.consumer_app_id, 550);
        assert_eq!(a.file_size, 19_542_809);
        assert_eq!(a.time_updated, 1_770_227_900);
        assert_eq!(a.file_url, "https://cdn.steamusercontent.com/ugc/1/ABC/");
        assert_eq!(a.preview_url, "https://images.steamusercontent.com/ugc/2/DEF/");
        assert_eq!(a.tags, vec!["UI".to_string(), "Weapons".to_string()]);
        let b = &v[1];
        assert_eq!(b.result, 9);
        assert!(!b.is_ok());
        assert_eq!(b.file_size, 0);
    }

    #[test]
    fn rejects_garbage_response() {
        assert!(parse_details_response("<html>504</html>").is_err());
        assert!(parse_details_response("{}").is_err());
        assert!(parse_details_response("{\"response\":{}}").is_err());
    }

    #[test]
    fn parses_workshop_input_links_and_ids() {
        let ids = parse_workshop_input(
            "https://steamcommunity.com/sharedfiles/filedetails/?id=3696847335 \
             https://steamcommunity.com/workshop/filedetails/?id=3628109373&searchtext=x\n\
             3696847335， 2748125283; https://steamcommunity.com/sharedfiles/filedetails/?id=3696847335",
        )
        .unwrap();
        assert_eq!(ids, vec!["3696847335", "3628109373", "2748125283"]);
        assert_eq!(parse_workshop_input("steam://url/CommunityFilePage/1234567").unwrap(), vec!["1234567"]);
        assert!(parse_workshop_input("   ").is_err());
        assert!(parse_workshop_input("https://example.com/?id=123").is_err());
        assert!(parse_workshop_input("0").is_err());
        assert!(parse_workshop_input("https://steamcommunity.com/sharedfiles/filedetails/?id=abc").is_err());
    }

    #[test]
    fn parses_collection_response_and_orders_children() {
        let text = r#"{"response":{"collectiondetails":[{"publishedfileid":"100","result":1,"children":[
            {"publishedfileid":"300","sortorder":2,"filetype":0},
            {"publishedfileid":"100","sortorder":0,"filetype":0},
            {"publishedfileid":"200","sortorder":1,"filetype":0},
            {"publishedfileid":"200","sortorder":1,"filetype":0}
        ]}]}}"#;
        assert_eq!(parse_collection_response(text).unwrap(), vec!["100", "200", "300"]);
        let not_collection = r#"{"response":{"collectiondetails":[{"publishedfileid":"1","result":9}]}}"#;
        assert!(parse_collection_response(not_collection).unwrap().is_empty());
        assert!(parse_collection_response("oops").is_err());
    }

    #[test]
    fn parses_required_items_block_from_classic_page() {
        let html = r#"<div id="sharedfiles_content_ctn"><div class="requiredItemsContainer" id="RequiredItems">
            <a href="https://steamcommunity.com/workshop/filedetails/?id=1380516683" target="_blank" data-subscribed="0">
                <div class="requiredItem">
                    The Particles Manifest
                </div>
            </a>
            <a href="https://steamcommunity.com/sharedfiles/filedetails/?id=111">
                <div class="requiredItem">Foo &amp; Bar&#39;s
                    Mod</div>
            </a>
        </div></div>"#;
        let reqs = parse_required_page(html).unwrap();
        assert_eq!(
            reqs,
            vec![
                RequiredRef { id: "1380516683".into(), title: "The Particles Manifest".into() },
                RequiredRef { id: "111".into(), title: "Foo & Bar's Mod".into() },
            ]
        );

        // Classic page without the block: known to have no required items.
        assert_eq!(parse_required_page(r#"<div id="rightContents"></div>"#), Some(vec![]));
        // JS shell / other layouts: unknown, so callers keep the "not checked" state.
        assert_eq!(parse_required_page(r#"<script id="valve-ssr-data">{}</script>"#), None);
    }

    #[test]
    fn cleans_workshop_filenames() {
        assert_eq!(clean_workshop_filename("pak01_dir.vpk"), "pak01_dir.vpk");
        assert_eq!(clean_workshop_filename("myl4d2addons/My Mod.vpk"), "My Mod.vpk");
        assert_eq!(clean_workshop_filename("My L4D2Addons\\sub\\demo.vpk"), "demo.vpk");
        assert_eq!(clean_workshop_filename("myl4d2addons_-_foo.vpk"), "foo.vpk");
        assert_eq!(clean_workshop_filename("  "), "");
    }

    #[test]
    fn parses_content_range_and_strong_etags() {
        assert_eq!(parse_content_range("bytes 0-0/12345"), Some((0, 0, 12345)));
        assert_eq!(parse_content_range("bytes 5242880-9999999/12000000"), Some((5242880, 9999999, 12000000)));
        assert_eq!(parse_content_range("bytes 0-0/*"), None);
        assert_eq!(parse_content_range("bytes 5-4/10"), None);
        assert_eq!(parse_content_range("items 0-0/10"), None);
        assert_eq!(parse_content_range("garbage"), None);

        assert_eq!(strong_etag(Some("\"abc123\"")), Some("\"abc123\"".to_string()));
        assert_eq!(strong_etag(Some("W/\"abc123\"")), None);
        assert_eq!(strong_etag(Some("  w/\"abc123\" ")), None);
        assert_eq!(strong_etag(Some("abc123")), None);
        assert_eq!(strong_etag(Some("")), None);
        assert_eq!(strong_etag(None), None);
    }

    #[test]
    fn computes_thread_count_for_five_megabyte_blocks() {
        const MB: u64 = 1024 * 1024;
        assert_eq!(calculate_thread_count(4 * MB, 8), 1);
        assert_eq!(calculate_thread_count(5 * MB, 8), 1);
        assert_eq!(calculate_thread_count(8 * MB, 8), 2);
        assert_eq!(calculate_thread_count(10 * MB, 8), 2);
        assert_eq!(calculate_thread_count(25 * MB, 8), 5);
        assert_eq!(calculate_thread_count(41 * MB, 8), 8);
        assert_eq!(calculate_thread_count(500 * MB, 8), 8);
    }
}
