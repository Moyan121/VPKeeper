//! Steam CDN IP optimization, ported from lytvpk (`internal/network/ip_selector.go`,
//! `ip_speed.go`, `download_worker.go`):
//!
//! 1. Fetch the community IP pool (`lytvpk-get-ips`, backup `lytvpk-backup`), fall back to
//!    the built-in Steam CDN IPs when both fail.
//! 2. Put IPs tagged with the user's ISP (电信/移动/联通) first; rank the rest by TCP :80
//!    latency (top 3 when there are ISP picks, top 5 otherwise).
//! 3. Speed-test the candidates (3 workers, 64 KB warm-up + 512 KB timed Range GET) and keep
//!    the fastest IP; the result is cached in-process until settings change or a retest.
//! 4. Downloads dial that IP while keeping the original Host header and TLS SNI (via a
//!    custom ureq resolver), so certificate checks still pass.

use std::io::{self, Read};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const CDN_HOST: &str = "cdn.steamusercontent.com";
const POOL_PRIMARY: &str = "https://lytvpk-get-ips.laoyutang.cn/?domain=cdn.steamusercontent.com&format=entries";
const POOL_BACKUP: &str = "https://lytvpk-backup.laoyutang.cn/ips?domain=cdn.steamusercontent.com&format=entries";
const SPEED_TEST_URL: &str = "https://cdn.steamusercontent.com/ugc/1852675168601248369/F20C8BCDE3535FB6415810D1B0A3BD7B404E4346/";
const BUILTIN_IPS: [&str; 6] = [
    "23.59.72.59",
    "23.59.72.42",
    "23.206.175.162",
    "23.206.175.170",
    "23.55.51.221",
    "23.67.75.74",
];
pub const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
const MANUAL_TAG: &str = "手动";
const UNCATEGORIZED: &str = "未分类";
const BUILTIN_CATEGORY: &str = "内置";
const CUSTOM_CATEGORY: &str = "自定义";
const FIXED_CATEGORY: &str = "固定";
const IP_WARMUP_SIZE: u64 = 64 * 1024;
const IP_SAMPLE_SIZE: u64 = 512 * 1024;
const IP_SPEED_WORKERS: usize = 3;
const TCP_PING_TIMEOUT: Duration = Duration::from_millis(1500);
const LATENCY_DEADLINE: Duration = Duration::from_secs(2);
const SPEED_TEST_TIMEOUT: Duration = Duration::from_secs(20);

pub const OPERATORS: [&str; 3] = ["电信", "移动", "联通"];

#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
pub struct IPOption {
    #[serde(default)]
    pub ip: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub recommend: String,
}

impl IPOption {
    pub fn has_recommend_tag(&self, tag: &str) -> bool {
        if tag.is_empty() {
            return false;
        }
        self.recommend.split(',').any(|name| name.trim() == tag)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Selection {
    pub ip: String,
    pub category: String,
    /// Measured speed in MB/s (0 for a fixed IP).
    pub speed_mbps: f64,
}

fn builtin_options() -> Vec<IPOption> {
    BUILTIN_IPS
        .iter()
        .map(|ip| IPOption {
            ip: ip.to_string(),
            category: BUILTIN_CATEGORY.to_string(),
            recommend: String::new(),
        })
        .collect()
}

/// Trim, validate and merge duplicate IPs (their `recommend` tags are combined).
pub fn normalize_options(options: Vec<IPOption>) -> Vec<IPOption> {
    let mut out: Vec<IPOption> = Vec::with_capacity(options.len());
    for mut opt in options {
        let trimmed = opt.ip.trim();
        let Ok(addr) = trimmed.parse::<IpAddr>() else { continue };
        let ip = match addr {
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => v4.to_string(),
                None => v6.to_string(),
            },
            IpAddr::V4(v4) => v4.to_string(),
        };
        opt.recommend = opt.recommend.trim().to_string();
        if let Some(prev) = out.iter_mut().find(|p| p.ip == ip) {
            if !opt.recommend.is_empty() {
                let combined = format!("{},{}", prev.recommend, opt.recommend);
                prev.recommend = combined.trim_matches(',').to_string();
            }
            continue;
        }
        opt.ip = ip;
        opt.category = opt.category.trim().to_string();
        if opt.category.is_empty() {
            opt.category = UNCATEGORIZED.to_string();
        }
        out.push(opt);
    }
    out
}

pub fn parse_options(text: &str) -> Result<Vec<IPOption>, String> {
    let raw: Vec<IPOption> = serde_json::from_str(text).map_err(|e| format!("IP 池响应无法解析: {}", e))?;
    Ok(normalize_options(raw))
}

/// Split pool entries into ISP-recommended IPs and ordinary ones (manual-only IPs are skipped).
pub fn partition_candidates(options: &[IPOption], operator: &str) -> (Vec<String>, Vec<String>) {
    let mut recommended = Vec::new();
    let mut ordinary = Vec::new();
    for opt in normalize_options(options.to_vec()) {
        if opt.has_recommend_tag(MANUAL_TAG) {
            continue;
        }
        if opt.has_recommend_tag(operator) {
            recommended.push(opt.ip);
        } else {
            ordinary.push(opt.ip);
        }
    }
    (recommended, ordinary)
}

pub fn valid_fixed_ip(text: &str) -> Option<String> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    t.parse::<IpAddr>().ok().map(|a| match a {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(|v4| v4.to_string()).unwrap_or_else(|| v6.to_string()),
        IpAddr::V4(v4) => v4.to_string(),
    })
}

pub fn normalize_operator(text: &str) -> String {
    let t = text.trim();
    if OPERATORS.contains(&t) {
        t.to_string()
    } else {
        String::new()
    }
}

/// Host portion of an `https://` URL (lower-cased), or `None` for other schemes.
pub fn host_from_url(url: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit('@').next()?;
    let host = if let Some(stripped) = hostport.strip_prefix('[') {
        stripped.split(']').next()?
    } else {
        hostport.split(':').next()?
    };
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

pub fn is_steam_cdn_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    h == "steamusercontent.com"
        || h.ends_with(".steamusercontent.com")
        || h == "steamcontent.com"
        || h.ends_with(".steamcontent.com")
}

/// ureq resolver that sends connections for `host` to a fixed IP, port unchanged.
struct OverrideResolver {
    host: String,
    ip: IpAddr,
}

impl ureq::Resolver for OverrideResolver {
    fn resolve(&self, netloc: &str) -> io::Result<Vec<SocketAddr>> {
        if let Some((host, port)) = split_netloc(netloc) {
            if host.eq_ignore_ascii_case(&self.host) {
                return Ok(vec![SocketAddr::new(self.ip, port)]);
            }
        }
        netloc.to_socket_addrs().map(|it| it.collect())
    }
}

fn split_netloc(netloc: &str) -> Option<(&str, u16)> {
    let (host, port) = netloc.rsplit_once(':')?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        return None;
    }
    Some((host, port.parse().ok()?))
}

fn tls_connector() -> Option<Arc<ureq::native_tls::TlsConnector>> {
    ureq::native_tls::TlsConnector::builder().build().ok().map(Arc::new)
}

/// Agent used for workshop downloads: browser headers, connection pool for parallel blocks
/// and an optional resolver override pointing the CDN host at the selected IP.
pub fn download_agent(host: Option<&str>, ip: Option<&str>) -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(30))
        .redirects(3)
        .max_idle_connections(32)
        .max_idle_connections_per_host(16)
        .user_agent(BROWSER_UA);
    if let (Some(host), Some(ip)) = (host, ip) {
        if let Ok(addr) = ip.trim().parse::<IpAddr>() {
            builder = builder.resolver(OverrideResolver {
                host: host.to_string(),
                ip: addr,
            });
        }
    }
    if let Some(tls) = tls_connector() {
        builder = builder.tls_connector(tls);
    }
    builder.build()
}

fn pool_agent(read_timeout: Duration) -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(read_timeout)
        .redirects(0)
        .user_agent(BROWSER_UA);
    if let Some(tls) = tls_connector() {
        builder = builder.tls_connector(tls);
    }
    builder.build()
}

fn fetch_pool_text(url: &str, read_timeout: Duration) -> Result<String, String> {
    let ag = pool_agent(read_timeout);
    let resp = ag
        .get(url)
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => format!("HTTP {}", code),
            other => format!("{}", other),
        })?;
    if resp.status() != 200 {
        return Err(format!("HTTP {}", resp.status()));
    }
    resp.into_string().map_err(|e| format!("读取失败: {}", e))
}

fn fetch_pool(refresh: bool) -> (Vec<IPOption>, Option<String>) {
    if !refresh {
        let guard = state().lock().unwrap();
        if let Some(opts) = &guard.options {
            return (opts.clone(), guard.pool_error.clone());
        }
    }
    let mut err_msg: Option<String> = None;
    let mut options: Vec<IPOption> = Vec::new();
    match fetch_pool_text(POOL_PRIMARY, Duration::from_secs(6)).and_then(|t| parse_options(&t)) {
        Ok(opts) if !opts.is_empty() => options = opts,
        Ok(_) => err_msg = Some("主线路返回了空的 IP 池".to_string()),
        Err(e) => {
            let primary_err = e;
            match fetch_pool_text(POOL_BACKUP, Duration::from_secs(12)).and_then(|t| parse_options(&t)) {
                Ok(opts) if !opts.is_empty() => {
                    options = opts;
                    err_msg = Some(format!("主线路不可用（{}），已使用备用线路", primary_err));
                }
                Ok(_) => {
                    options = builtin_options();
                    err_msg = Some(format!("主线路不可用（{}），备用线路返回空结果，已使用内置 IP", primary_err));
                }
                Err(e2) => {
                    options = builtin_options();
                    err_msg = Some(format!(
                        "主线路不可用（{}），备用线路不可用（{}），已使用内置 IP",
                        primary_err, e2
                    ));
                }
            }
        }
    }
    let mut guard = state().lock().unwrap();
    guard.options = Some(options.clone());
    guard.pool_error = err_msg.clone();
    (options, err_msg)
}

#[derive(Default)]
struct State {
    options: Option<Vec<IPOption>>,
    pool_error: Option<String>,
    selection: Option<Selection>,
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State::default()))
}

/// Forget the cached best IP and cached pool (used when settings change or after a failure).
pub fn invalidate() {
    let mut guard = state().lock().unwrap();
    guard.selection = None;
    guard.options = None;
    guard.pool_error = None;
}

/// Forget only the cached best IP (keeps the downloaded pool).
pub fn invalidate_selection() {
    let mut guard = state().lock().unwrap();
    guard.selection = None;
}

pub fn cached() -> Option<Selection> {
    state().lock().unwrap().selection.clone()
}

/// Last pool error (when the built-in IPs had to be used), if any.
pub fn pool_error() -> Option<String> {
    state().lock().unwrap().pool_error.clone()
}

/// Return the IP to use for a download: `None` when optimization is off or nothing could be
/// selected (the caller then falls back to system DNS).
pub fn best_ip(enabled: bool, fixed: &str, operator: &str) -> Option<Selection> {
    if !enabled {
        return None;
    }
    if let Some(ip) = valid_fixed_ip(fixed) {
        return Some(Selection {
            ip,
            category: FIXED_CATEGORY.to_string(),
            speed_mbps: 0.0,
        });
    }
    if let Some(sel) = cached() {
        return Some(sel);
    }
    let operator = normalize_operator(operator);
    match run_selection(&operator, false) {
        Ok(sel) => Some(sel),
        Err(_) => None,
    }
}

/// Refresh the IP pool and re-run latency + speed tests even if a result is cached.
pub fn retest(operator: &str) -> Result<Selection, String> {
    let operator = normalize_operator(operator);
    invalidate();
    run_selection(&operator, true)
}

fn run_selection(operator: &str, refresh_pool: bool) -> Result<Selection, String> {
    let (options, _pool_err) = fetch_pool(refresh_pool);
    let (ip, speed) = select_best(&options, operator);
    if ip.is_empty() {
        return Err("所有候选节点测速均失败，请检查网络后重试".to_string());
    }
    let category = options
        .iter()
        .find(|o| o.ip == ip)
        .map(|o| o.category.clone())
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| {
            if BUILTIN_IPS.contains(&ip.as_str()) {
                BUILTIN_CATEGORY.to_string()
            } else {
                CUSTOM_CATEGORY.to_string()
            }
        });
    let sel = Selection {
        ip,
        category,
        speed_mbps: speed,
    };
    let mut guard = state().lock().unwrap();
    guard.selection = Some(sel.clone());
    Ok(sel)
}

/// lytvpk's `selectBestIP`: ISP-tagged IPs first, then latency-ranked ordinary IPs, then the
/// fastest of those by a small Range speed test. Empty IP when every candidate failed.
pub fn select_best(options: &[IPOption], operator: &str) -> (String, f64) {
    let (recommended, ordinary) = partition_candidates(options, operator);
    let rank_count = if recommended.is_empty() { 5 } else { 3 };
    let mut candidates = recommended;
    candidates.extend(fastest_by_latency(&ordinary, rank_count));
    fastest_by_download(&candidates)
}

fn tcp_ping(ip: &str) -> Option<Duration> {
    let addr: IpAddr = ip.parse().ok()?;
    let start = Instant::now();
    TcpStream::connect_timeout(&SocketAddr::new(addr, 80), TCP_PING_TIMEOUT).ok()?;
    Some(start.elapsed())
}

fn fastest_by_latency(ips: &[String], limit: usize) -> Vec<String> {
    if ips.is_empty() || limit == 0 {
        return Vec::new();
    }
    let (tx, rx) = mpsc::channel::<(String, Option<Duration>)>();
    for ip in ips {
        let tx = tx.clone();
        let ip = ip.clone();
        std::thread::spawn(move || {
            let _ = tx.send((ip.clone(), tcp_ping(&ip)));
        });
    }
    drop(tx);
    let deadline = Instant::now() + LATENCY_DEADLINE;
    let mut ranked: Vec<(Duration, String)> = Vec::new();
    let mut pending = ips.len();
    while pending > 0 {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match rx.recv_timeout(left) {
            Ok((ip, Some(lat))) => {
                pending -= 1;
                ranked.push((lat, ip));
            }
            Ok((_, None)) => pending -= 1,
            Err(_) => break,
        }
    }
    ranked.sort();
    ranked.into_iter().take(limit).map(|(_, ip)| ip).collect()
}

fn read_sample(agent: &ureq::Agent, url: &str, offset: u64, size: u64) -> Result<(u64, Duration), String> {
    let range = format!("bytes={}-{}", offset, offset + size - 1);
    let resp = agent
        .get(url)
        .set("Range", &range)
        .set("User-Agent", BROWSER_UA)
        .set("Referer", "https://steamcommunity.com/")
        .set("Accept-Encoding", "identity")
        .call()
        .map_err(|e| format!("{}", e))?;
    let status = resp.status();
    if status != 200 && status != 206 {
        return Err(format!("HTTP {}", status));
    }
    let mut reader = resp.into_reader().take(size);
    let start = Instant::now();
    let mut buf = vec![0u8; 64 * 1024];
    let mut written = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("{}", e))?;
        if n == 0 {
            break;
        }
        written += n as u64;
    }
    Ok((written, start.elapsed()))
}

fn measure_ip_download(ip: &str) -> Result<f64, String> {
    let agent = {
        let mut b = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout_read(Duration::from_secs(10))
            .redirects(0)
            .user_agent(BROWSER_UA);
        if let Ok(addr) = ip.parse::<IpAddr>() {
            b = b.resolver(OverrideResolver {
                host: CDN_HOST.to_string(),
                ip: addr,
            });
        }
        if let Some(tls) = tls_connector() {
            b = b.tls_connector(tls);
        }
        b.build()
    };
    read_sample(&agent, SPEED_TEST_URL, 0, IP_WARMUP_SIZE)?;
    let (written, dur) = read_sample(&agent, SPEED_TEST_URL, IP_WARMUP_SIZE, IP_SAMPLE_SIZE)?;
    if written == 0 {
        return Err("测速未返回数据".to_string());
    }
    let secs = dur.as_secs_f64().max(1e-9);
    Ok(written as f64 / (1024.0 * 1024.0) / secs)
}

fn fastest_by_download(ips: &[String]) -> (String, f64) {
    if ips.is_empty() {
        return (String::new(), 0.0);
    }
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<(usize, f64)>> = Mutex::new(Vec::new());
    let workers = IP_SPEED_WORKERS.min(ips.len());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let idx = next.fetch_add(1, Ordering::Relaxed);
                if idx >= ips.len() {
                    break;
                }
                if let Ok(speed) = measure_ip_download(&ips[idx]) {
                    if speed > 0.0 {
                        results.lock().unwrap().push((idx, speed));
                    }
                }
            });
        }
    });
    let mut best_ip = String::new();
    let mut best_speed = 0.0_f64;
    for (idx, speed) in results.into_inner().unwrap() {
        if speed > best_speed {
            best_speed = speed;
            best_ip = ips[idx].clone();
        }
    }
    let _ = SPEED_TEST_TIMEOUT;
    (best_ip, best_speed)
}

/// lytvpk's `CalculateThreadCount`: 5 MB chunks, at most `max_threads` workers.
pub fn calculate_thread_count(file_size: u64, max_threads: usize, block_size: u64) -> usize {
    let max_threads = if max_threads == 0 { 8 } else { max_threads };
    if block_size == 0 || file_size < block_size {
        return 1;
    }
    let blocks = ((file_size + block_size - 1) / block_size) as usize;
    blocks.min(max_threads)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_normalizes_ip_pool_entries() {
        let text = r#"[
            {"ip":"2.17.106.6","category":"steam官方-新加坡","recommend":"电信"},
            {"ip":" 2.17.106.6 ","category":"dup","recommend":"移动"},
            {"ip":"::ffff:23.59.72.59","category":""},
            {"ip":"23.59.72.42"},
            {"ip":"not-an-ip","category":"x"},
            {"ip":"23.55.51.221","category":"  ","recommend":" 手动 "}
        ]"#;
        let opts = parse_options(text).unwrap();
        assert_eq!(opts.len(), 4);
        assert_eq!(opts[0].ip, "2.17.106.6");
        assert_eq!(opts[0].category, "steam官方-新加坡");
        assert_eq!(opts[0].recommend, "电信,移动");
        assert_eq!(opts[1].ip, "23.59.72.59");
        assert_eq!(opts[1].category, UNCATEGORIZED);
        assert_eq!(opts[2].ip, "23.59.72.42");
        assert_eq!(opts[3].recommend, "手动");
        assert!(parse_options("oops").is_err());
        assert!(parse_options("[]").unwrap().is_empty());
    }

    #[test]
    fn partitions_candidates_by_operator_and_skips_manual_only() {
        let opts = vec![
            IPOption { ip: "1.1.1.1".into(), category: "a".into(), recommend: "电信,移动".into() },
            IPOption { ip: "2.2.2.2".into(), category: "b".into(), recommend: "联通".into() },
            IPOption { ip: "3.3.3.3".into(), category: "c".into(), recommend: "手动".into() },
            IPOption { ip: "4.4.4.4".into(), category: "d".into(), recommend: "".into() },
        ];
        let (rec, ord) = partition_candidates(&opts, "电信");
        assert_eq!(rec, vec!["1.1.1.1"]);
        assert_eq!(ord, vec!["2.2.2.2", "4.4.4.4"]);
        let (rec, ord) = partition_candidates(&opts, "");
        assert!(rec.is_empty());
        assert_eq!(ord, vec!["1.1.1.1", "2.2.2.2", "4.4.4.4"]);
        let (rec, _) = partition_candidates(&opts, "移动");
        assert_eq!(rec, vec!["1.1.1.1"]);
    }

    #[test]
    fn validates_fixed_ip_and_operator_and_hosts() {
        assert_eq!(valid_fixed_ip(" 2.17.106.6 "), Some("2.17.106.6".into()));
        assert_eq!(valid_fixed_ip("::ffff:2.17.106.6"), Some("2.17.106.6".into()));
        assert_eq!(valid_fixed_ip("cdn.example.com"), None);
        assert_eq!(valid_fixed_ip(""), None);
        assert_eq!(normalize_operator(" 电信 "), "电信");
        assert_eq!(normalize_operator("广电"), "");
        assert_eq!(host_from_url("https://cdn.steamusercontent.com/ugc/1/A/"), Some("cdn.steamusercontent.com".into()));
        assert_eq!(host_from_url("https://cdn.steamusercontent.com:443/x?y=1"), Some("cdn.steamusercontent.com".into()));
        assert_eq!(host_from_url("http://cdn.steamusercontent.com/x"), None);
        assert!(is_steam_cdn_host("cdn.steamusercontent.com"));
        assert!(is_steam_cdn_host("steamcontent.com"));
        assert!(!is_steam_cdn_host("evilsteamcontent.com"));
        assert!(!is_steam_cdn_host("example.com"));
    }

    #[test]
    fn calculates_thread_count_like_lytvpk() {
        const MB: u64 = 1024 * 1024;
        assert_eq!(calculate_thread_count(100 * 1024, 8, 5 * MB), 1);
        assert_eq!(calculate_thread_count(5 * MB, 8, 5 * MB), 1);
        assert_eq!(calculate_thread_count(5 * MB + 1, 8, 5 * MB), 2);
        assert_eq!(calculate_thread_count(41 * MB, 8, 5 * MB), 8);
        assert_eq!(calculate_thread_count(200 * MB, 8, 5 * MB), 8);
        assert_eq!(calculate_thread_count(100 * MB, 0, 5 * MB), 8);
    }

    #[test]
    fn override_resolver_maps_only_the_target_host() {
        let resolver = OverrideResolver {
            host: "cdn.steamusercontent.com".into(),
            ip: "2.17.106.6".parse().unwrap(),
        };
        let addrs = ureq::Resolver::resolve(&resolver, "cdn.steamusercontent.com:443").unwrap();
        assert_eq!(addrs, vec!["2.17.106.6:443".parse::<SocketAddr>().unwrap()]);
        let addrs = ureq::Resolver::resolve(&resolver, "cdn.steamusercontent.com:80").unwrap();
        assert_eq!(addrs, vec!["2.17.106.6:80".parse::<SocketAddr>().unwrap()]);
        // Other hosts fall through to the system resolver; localhost always resolves.
        let addrs = ureq::Resolver::resolve(&resolver, "localhost:80").unwrap();
        assert!(!addrs.is_empty());
    }
}
