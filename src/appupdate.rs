//! In-app update check: fetch `latest.json` from the GitHub release assets, compare the published
//! version with the running build, and hand the user over to the download link in their
//! browser when a new version is available.

use std::time::Duration;

use serde::Deserialize;

/// Fixed manifest URL: the `latest.json` asset attached to the newest GitHub Release.
pub const MANIFEST_URL: &str =
    "https://github.com/Moyan121/VPKeeper/releases/latest/download/latest.json";

/// Manifest URL, overridable with `VPKEEPER_UPDATE_URL` (used by tests / local mirrors).
pub fn manifest_url() -> String {
    match std::env::var("VPKEEPER_UPDATE_URL") {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => MANIFEST_URL.to_string(),
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub notes: String,
}

#[derive(Debug, Clone)]
pub struct CheckOutcome {
    pub current: String,
    pub manifest: Manifest,
    pub newer: bool,
}

/// Parse `"1.2.3"` / `"v1.2.3"` / `"1.2"` into a comparable triple; pre-release suffixes are
/// ignored (`0.3.0-beta` sorts as `0.3.0`).
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let s = text.trim().trim_start_matches(['v', 'V']);
    let core = s.split(['-', '+']).next().unwrap_or(s);
    let mut parts = core.split('.');
    let major = parts.next()?.trim().parse::<u64>().ok()?;
    let minor = match parts.next() {
        Some(p) if !p.trim().is_empty() => p.trim().parse::<u64>().ok()?,
        _ => 0,
    };
    let patch = match parts.next() {
        Some(p) if !p.trim().is_empty() => p.trim().parse::<u64>().ok()?,
        _ => 0,
    };
    Some((major, minor, patch))
}

/// True when `latest` is strictly newer than `current`. Unparseable versions never win.
pub fn version_is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

fn agent() -> ureq::Agent {
    let builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(30))
        .user_agent(&format!("VPKeeper/{}", env!("CARGO_PKG_VERSION")));
    match ureq::native_tls::TlsConnector::builder().build() {
        Ok(tls) => builder.tls_connector(std::sync::Arc::new(tls)).build(),
        Err(_) => builder.build(),
    }
}

/// Fetch and parse the manifest, comparing it against the running version.
pub fn check(url: &str) -> Result<CheckOutcome, String> {
    let resp = agent().get(url).call().map_err(|e| match e {
        ureq::Error::Status(404, _) => "更新清单不存在（HTTP 404）".to_string(),
        ureq::Error::Status(code, _) => format!("更新服务器返回 HTTP {}", code),
        other => format!("无法连接更新服务器: {}", other),
    })?;
    let text = resp
        .into_string()
        .map_err(|e| format!("读取更新清单失败: {}", e))?;
    let manifest: Manifest = serde_json::from_str(text.trim().trim_start_matches('\u{feff}'))
        .map_err(|e| format!("更新清单格式错误: {}", e))?;
    if manifest.version.trim().is_empty() {
        return Err("更新清单缺少 version 字段".to_string());
    }
    if manifest.url.trim().is_empty() {
        return Err("更新清单缺少 url 字段".to_string());
    }
    let current = env!("CARGO_PKG_VERSION").to_string();
    let newer = version_is_newer(&manifest.version, &current);
    Ok(CheckOutcome {
        current,
        manifest,
        newer,
    })
}

/// Open `url` in the user's default browser (the download link for the new exe).
#[cfg(windows)]
pub fn open_url(url: &str) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide = |s: &str| -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    };
    let verb = wide("open");
    let file = wide(url);
    let h = unsafe {
        ShellExecuteW(
            0,
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if h as isize > 32 {
        return Ok(());
    }
    // Fallback for shells where ShellExecuteW is unavailable.
    std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("无法打开下载链接: {}", e))
}

#[cfg(not(windows))]
pub fn open_url(url: &str) -> Result<(), String> {
    std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("无法打开下载链接: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison() {
        assert!(version_is_newer("0.3.0", "0.2.0"));
        assert!(version_is_newer("v0.3.0", "0.2.9"));
        assert!(version_is_newer("1.0", "0.9.9"));
        assert!(version_is_newer("0.2.1", "0.2.0"));
        assert!(version_is_newer("0.10.0", "0.9.0"));
        assert!(!version_is_newer("0.2.0", "0.2.0"));
        assert!(!version_is_newer("0.1.9", "0.2.0"));
        assert!(!version_is_newer("bogus", "0.2.0"));
        assert!(!version_is_newer("0.2.0", "bogus"));
        assert_eq!(parse_version(" v0.3.0-beta.1 "), Some((0, 3, 0)));
        assert_eq!(parse_version("2"), Some((2, 0, 0)));
        assert_eq!(parse_version(""), None);
    }

    /// Hits the real GitHub release manifest; run manually with
    /// `cargo test github_manifest_reachable -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn github_manifest_reachable() {
        let outcome = check(MANIFEST_URL).expect("fetch GitHub latest.json");
        println!(
            "current={} manifest={} newer={}",
            outcome.current, outcome.manifest.version, outcome.newer
        );
        assert!(parse_version(&outcome.manifest.version).is_some());
        assert!(outcome.manifest.url.starts_with("https://github.com/"));
    }

    #[test]
    fn manifest_parses_with_optional_fields() {
        let m: Manifest = serde_json::from_str(
            r#"{"version":"0.3.0","url":"https://example.com/VPKeeper.exe","sha256":"abc","size":123,"notes":"修复若干问题"}"#,
        )
        .unwrap();
        assert_eq!(m.version, "0.3.0");
        assert_eq!(m.url, "https://example.com/VPKeeper.exe");
        assert_eq!(m.sha256, "abc");
        assert_eq!(m.size, 123);
        assert_eq!(m.notes, "修复若干问题");
        let minimal: Manifest = serde_json::from_str(r#"{"version":"0.3.0","url":"u"}"#).unwrap();
        assert_eq!(minimal.sha256, "");
        assert_eq!(minimal.size, 0);
        assert_eq!(minimal.notes, "");
    }
}
