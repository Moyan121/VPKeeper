//! Workshop metadata stored next to a VPK as `<stem>.meta` (JSON).
//! Field names are compatible with lytvpk's `WorkshopMeta`; unknown fields are preserved.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::util::write_text_atomic;

fn de_string<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let v = Option::<Value>::deserialize(d)?;
    Ok(match v {
        Some(Value::String(s)) => s,
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    })
}

fn de_opt_string<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let v = Option::<Value>::deserialize(d)?;
    Ok(match v {
        Some(Value::String(s)) => Some(s),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    })
}

fn de_bool<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    let v = Option::<Value>::deserialize(d)?;
    Ok(match v {
        Some(Value::Bool(b)) => b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => s == "1" || s.eq_ignore_ascii_case("true"),
        _ => false,
    })
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkshopMeta {
    #[serde(default, deserialize_with = "de_string")]
    pub workshop_id: String,
    #[serde(default, deserialize_with = "de_string")]
    pub title: String,
    #[serde(default, deserialize_with = "de_string")]
    pub author: String,
    #[serde(default, deserialize_with = "de_string")]
    pub description: String,
    #[serde(default, deserialize_with = "de_string")]
    pub preview_url: String,
    #[serde(default, deserialize_with = "de_string")]
    pub file_url: String,
    #[serde(default, deserialize_with = "de_string")]
    pub downloaded_at: String,
    /// Remote "last updated" timestamp (RFC3339), as last seen by an update check.
    #[serde(default, deserialize_with = "de_string")]
    pub time_updated: String,
    /// Workshop version confirmed as installed locally (RFC3339).
    #[serde(default, deserialize_with = "de_opt_string", skip_serializing_if = "Option::is_none")]
    pub installed_time_updated: Option<String>,
    /// Only for manually bound workshop items with unknown installed version (RFC3339).
    #[serde(default, deserialize_with = "de_opt_string", skip_serializing_if = "Option::is_none")]
    pub tracking_started_at: Option<String>,
    #[serde(default, deserialize_with = "de_bool", skip_serializing_if = "std::ops::Not::not")]
    pub unavailable: bool,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl WorkshopMeta {
    pub fn clean_title(&self) -> String {
        self.title.trim().to_string()
    }
}

pub fn meta_path_for(vpk: &Path) -> PathBuf {
    let mut p = vpk.to_path_buf();
    p.set_extension("meta");
    p
}

pub fn load_meta_at(path: &Path) -> Option<WorkshopMeta> {
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let text = text.trim_start_matches('\u{feff}');
    serde_json::from_str::<WorkshopMeta>(text).ok()
}

pub fn load_meta(vpk: &Path) -> Option<WorkshopMeta> {
    load_meta_at(&meta_path_for(vpk))
}

pub fn save_meta_at(path: &Path, meta: &WorkshopMeta) -> Result<(), String> {
    let text = serde_json::to_string_pretty(meta).map_err(|e| format!("序列化 meta 失败: {}", e))?;
    write_text_atomic(path, &format!("{}\n", text))
}

pub fn save_meta(vpk: &Path, meta: &WorkshopMeta) -> Result<(), String> {
    save_meta_at(&meta_path_for(vpk), meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lytvpk_meta_and_preserves_extra_fields() {
        let text = r#"{
  "workshop_id": "3702454630",
  "title": "BO4 Rampart 17[ADS] (SCAR)\n",
  "author": "",
  "description": "desc",
  "preview_url": "https://img/1",
  "file_url": "https://cdn/1",
  "downloaded_at": "2026-12-28T19:23:54+08:00",
  "time_updated": "",
  "lytvpk_manual": {"title": true}
}"#;
        let m: WorkshopMeta = serde_json::from_str(text).unwrap();
        assert_eq!(m.workshop_id, "3702454630");
        assert_eq!(m.clean_title(), "BO4 Rampart 17[ADS] (SCAR)");
        assert_eq!(m.installed_time_updated, None);
        assert!(!m.unavailable);
        assert!(m.extra.contains_key("lytvpk_manual"));
        assert_eq!(m.extra["lytvpk_manual"]["title"], Value::Bool(true));
    }

    #[test]
    fn tolerates_null_and_numeric_fields() {
        let text = r#"{"workshop_id":123,"title":null,"time_updated":null,"installed_time_updated":null,"unavailable":0}"#;
        let m: WorkshopMeta = serde_json::from_str(text).unwrap();
        assert_eq!(m.workshop_id, "123");
        assert_eq!(m.title, "");
        assert_eq!(m.time_updated, "");
        assert!(!m.unavailable);
    }

    #[test]
    fn save_and_load_roundtrip_keeps_extra() {
        let dir = std::env::temp_dir().join(format!("meta_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let vpk = dir.join("123.vpk");
        let mut m = WorkshopMeta::default();
        m.workshop_id = "123".into();
        m.title = "t".into();
        m.time_updated = "2026-01-01T00:00:00Z".into();
        m.installed_time_updated = Some("2026-01-01T00:00:00Z".into());
        m.extra.insert("lytvpk_manual".into(), serde_json::json!({"title": true}));
        save_meta(&vpk, &m).unwrap();
        let loaded = load_meta(&vpk).unwrap();
        assert_eq!(loaded.workshop_id, "123");
        assert_eq!(loaded.installed_time_updated.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert!(loaded.extra.contains_key("lytvpk_manual"));
        assert!(meta_path_for(&vpk).ends_with("123.meta"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
