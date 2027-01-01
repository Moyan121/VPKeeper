//! App configuration + Steam library / L4D2 addons folder auto-detection.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::category::Category;
use crate::kv::{self, Kv};
use crate::util::write_text_atomic;

pub const DEFAULT_UI_SCALE: f32 = 1.0;
pub const DEFAULT_FONT_SIZE: f32 = 12.5;
pub const MIN_UI_SCALE: f32 = 0.7;
pub const MAX_UI_SCALE: f32 = 2.0;
pub const MIN_FONT_SIZE: f32 = 9.0;
pub const MAX_FONT_SIZE: f32 = 24.0;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub addons_dir: Option<String>,
    /// Custom font file (.ttf/.otf/.ttc) used for UI text; `None` = system CJK font.
    #[serde(default)]
    pub font_path: Option<String>,
    /// Overall UI zoom factor (1.0 = 100%).
    #[serde(default)]
    pub ui_scale: Option<f32>,
    /// Base text size in points (default 12.5).
    #[serde(default)]
    pub font_size: Option<f32>,
    /// Workshop download acceleration: prefer the fastest Steam CDN IP (default on).
    #[serde(default)]
    pub ip_optimize: Option<bool>,
    /// Fixed CDN IP; empty = automatic selection.
    #[serde(default)]
    pub ip_fixed: Option<String>,
    /// ISP hint used to rank pool entries: "" / "电信" / "移动" / "联通".
    #[serde(default)]
    pub ip_operator: Option<String>,
    /// Left panel presentation: "list" (default) or "grid".
    #[serde(default)]
    pub view_mode: Option<String>,
    /// Legacy colour theme key: "default" (stock) or "custom" (accent buttons). Kept so old
    /// configs still select the same style; new saves use `theme_style` + `theme_mode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// Light/dark preference: "system" (default, follow OS), "light" or "dark".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_mode: Option<String>,
    /// Visual style: "default" (stock egui) or "custom" (accent buttons, larger rounding).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_style: Option<String>,
    /// Manual category overrides keyed by addon file name (e.g. `"123.vpk": "weapon"`).
    /// Addons without an entry use the auto-detected category.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub category_overrides: BTreeMap<String, String>,
    /// Mod library folder managed by this app (VPKs live here, not in the game's addons).
    #[serde(default)]
    pub library_dir: Option<String>,
    /// Push enabled addons into the game's addons folder automatically after enable/disable
    /// (default off = manual push; only the「推送到游戏」button / Ctrl+P pushes).
    #[serde(default)]
    pub auto_push: Option<bool>,
    /// How many Workshop downloads may run at the same time (1–8, default 3). Extra items wait
    /// in the queue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_downloads: Option<u8>,
    /// Global conflict-detection ignore rules (FireAxe syntax: `*`, `?`, `**/`, trailing `/`
    /// for a whole folder; `#` comments). Additional `*.txt` files in `conflict_ignore_rules/`
    /// are merged in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_ignore_rules: Vec<String>,
    /// Addon file names (keys) excluded from conflict detection entirely.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub conflict_ignored_addons: BTreeSet<String>,
    /// Check for a new VPKeeper release on startup (default on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_check_update: Option<bool>,
    /// Per-addon ignored internal paths: addon file name -> list of VPK paths.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub conflict_ignored_files: BTreeMap<String, Vec<String>>,
}

impl Config {
    pub fn auto_push(&self) -> bool {
        self.auto_push.unwrap_or(false)
    }

    /// Automatically check for a VPKeeper update on startup (default on).
    pub fn auto_check_update(&self) -> bool {
        self.auto_check_update.unwrap_or(true)
    }

    /// Worker count for the Workshop download queue (clamped to 1..=8, default 3).
    pub fn max_concurrent_downloads(&self) -> usize {
        self.max_concurrent_downloads
            .unwrap_or(DEFAULT_CONCURRENT_DOWNLOADS)
            .clamp(MIN_CONCURRENT_DOWNLOADS, MAX_CONCURRENT_DOWNLOADS) as usize
    }

    pub fn ip_optimize(&self) -> bool {
        self.ip_optimize.unwrap_or(true)
    }

    pub fn ip_fixed(&self) -> String {
        self.ip_fixed
            .as_deref()
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }

    pub fn ip_operator(&self) -> String {
        self.ip_operator
            .as_deref()
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }
    pub fn ui_scale(&self) -> f32 {
        self.ui_scale
            .filter(|v| v.is_finite())
            .unwrap_or(DEFAULT_UI_SCALE)
            .clamp(MIN_UI_SCALE, MAX_UI_SCALE)
    }

    pub fn font_size(&self) -> f32 {
        self.font_size
            .filter(|v| v.is_finite())
            .unwrap_or(DEFAULT_FONT_SIZE)
            .clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
    }

    /// Lighting preference: "system" (default, follow OS), "light" or "dark".
    pub fn theme_mode(&self) -> &str {
        match self.theme_mode.as_deref().map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("light") => "light",
            Some(v) if v.eq_ignore_ascii_case("dark") => "dark",
            _ => "system",
        }
    }

    /// Visual style id: "default" (stock egui), "custom", "nord", "oled", "dracula",
    /// "paper", "material" or "fluent". Falls back to the legacy `theme` key when
    /// `theme_style` is absent, so previously saved configs keep their chosen style.
    pub fn theme_style(&self) -> &str {
        let pick = |v: &str| match v {
            s if s.eq_ignore_ascii_case("custom") => Some("custom"),
            s if s.eq_ignore_ascii_case("default") => Some("default"),
            s if s.eq_ignore_ascii_case("nord") => Some("nord"),
            s if s.eq_ignore_ascii_case("oled") => Some("oled"),
            s if s.eq_ignore_ascii_case("dracula") => Some("dracula"),
            s if s.eq_ignore_ascii_case("paper") => Some("paper"),
            s if s.eq_ignore_ascii_case("material") => Some("material"),
            s if s.eq_ignore_ascii_case("fluent") => Some("fluent"),
            _ => None,
        };
        if let Some(style) = self.theme_style.as_deref().map(str::trim).and_then(pick) {
            return style;
        }
        self.theme
            .as_deref()
            .map(str::trim)
            .and_then(pick)
            .unwrap_or("default")
    }

    /// Legacy accessor for the style id (same as [`Self::theme_style`]).
    pub fn theme(&self) -> &str {
        self.theme_style()
    }

    /// Manual category override for an addon key, if set and valid.
    pub fn category_override(&self, key: &str) -> Option<Category> {
        self.category_overrides.get(key).and_then(|s| Category::from_id(s))
    }

    /// Detection settings for `conflict::analyze`: merged ignore rules (config list plus
    /// `conflict_ignore_rules/*.txt`), normalised per-addon ignores and lowercase keys.
    pub fn conflict_config(&self) -> crate::conflict::ConflictConfig {
        let mut rules: Vec<String> = self.conflict_ignore_rules.clone();
        rules.extend(crate::conflict::load_rule_files(&conflict_rules_dir()));
        let mut ignored_files = std::collections::HashMap::new();
        for (key, list) in &self.conflict_ignored_files {
            let set: std::collections::HashSet<String> = list
                .iter()
                .map(|p| crate::conflict::path_text(p).to_ascii_lowercase())
                .filter(|p| !p.is_empty())
                .collect();
            if !set.is_empty() {
                ignored_files.insert(key.to_ascii_lowercase(), set);
            }
        }
        crate::conflict::ConflictConfig {
            rules: crate::conflict::IgnoreRules::new(rules),
            ignored_addons: self
                .conflict_ignored_addons
                .iter()
                .map(|k| k.to_ascii_lowercase())
                .collect(),
            ignored_files,
        }
    }
}

/// Folder holding extra conflict ignore rule files (`*.txt`, one rule per line).
pub fn conflict_rules_dir() -> PathBuf {
    config_dir().join("conflict_ignore_rules")
}

/// Range and default for the Workshop download queue concurrency (`同时下载任务数`).
pub const MIN_CONCURRENT_DOWNLOADS: u8 = 1;
pub const MAX_CONCURRENT_DOWNLOADS: u8 = 8;
pub const DEFAULT_CONCURRENT_DOWNLOADS: u8 = 3;

pub fn config_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            let base = PathBuf::from(appdata);
            let new_dir = base.join("vpkeeper");
            let legacy_dir = base.join("l4d2-mod-manager");
            migrate_legacy_config_dir(&legacy_dir, &new_dir);
            return new_dir;
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// One-time migration after the rename to VPKeeper: when `<appdata>\vpkeeper` has no
/// `config.json` yet, copy the legacy `l4d2-mod-manager` folder (config, thumbnail cache,
/// ignore rules) over. The legacy folder is left in place as a backup.
fn migrate_legacy_config_dir(legacy: &Path, new_dir: &Path) {
    if new_dir.join("config.json").exists() || !legacy.is_dir() {
        return;
    }
    let _ = copy_dir_all(legacy, new_dir);
}

fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_all(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

/// Cache folder for workshop preview thumbnails (`<id>.img`).
pub fn thumbs_dir() -> PathBuf {
    config_dir().join("thumbs")
}

pub fn load_config() -> Config {
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Config>(s.trim_start_matches('\u{feff}')).ok())
        .unwrap_or_default()
}

pub fn save_config(cfg: &Config) -> Result<(), String> {
    let text = serde_json::to_string_pretty(cfg).map_err(|e| format!("序列化配置失败: {}", e))?;
    write_text_atomic(&config_path(), &format!("{}\n", text))
}

/// Extract library paths from a `libraryfolders.vdf` text.
/// Supports both the modern `"0" { "path" "D:\\SteamLibrary" }` layout and the
/// old `"1"  "E:\\OldLibrary"` layout.
fn library_paths_from_text(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, v) in kv::parse(text) {
        let Kv::Block(children) = v else { continue };
        for (k, child) in children {
            match child {
                Kv::Block(inner) => {
                    if let Some(p) = inner
                        .iter()
                        .find(|(ik, _)| ik.eq_ignore_ascii_case("path"))
                        .and_then(|(_, iv)| iv.as_str())
                    {
                        if !p.trim().is_empty() && !out.iter().any(|x| x == p) {
                            out.push(p.to_string());
                        }
                    }
                }
                Kv::Str(s) => {
                    if k.chars().all(|c| c.is_ascii_digit()) && !s.trim().is_empty() && !out.iter().any(|x| x == s.as_str()) {
                        out.push(s.clone());
                    }
                }
            }
        }
    }
    out
}

/// Steam libraries listed in `steamapps/libraryfolders.vdf` under common Steam roots.
fn steam_library_paths() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(pf86) = std::env::var("ProgramFiles(x86)") {
        roots.push(PathBuf::from(pf86).join("Steam"));
    }
    if let Ok(pf) = std::env::var("ProgramFiles") {
        roots.push(PathBuf::from(pf).join("Steam"));
    }
    roots.push(PathBuf::from("C:/Program Files (x86)/Steam"));
    roots.push(PathBuf::from("C:/Program Files/Steam"));

    let mut libs: Vec<PathBuf> = Vec::new();
    for root in roots {
        let vdf = root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(text) = std::fs::read_to_string(&vdf) {
            for s in library_paths_from_text(&text) {
                let p = PathBuf::from(s);
                if !libs.contains(&p) {
                    libs.push(p);
                }
            }
        }
        // The Steam root itself is a library too (libraryfolders.vdf usually lists it, but be safe).
        let p = root;
        if std::fs::read_to_string(p.join("steamapps").join("libraryfolders.vdf")).is_ok() && !libs.contains(&p) {
            libs.push(p);
        }
    }
    libs
}

fn addons_for_library(lib: &Path) -> PathBuf {
    lib.join("steamapps")
        .join("common")
        .join("Left 4 Dead 2")
        .join("left4dead2")
        .join("addons")
}

/// Best-effort auto-detection of `.../Left 4 Dead 2/left4dead2/addons`.
pub fn detect_addons_dir() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for lib in steam_library_paths() {
        candidates.push(addons_for_library(&lib));
    }
    for drive in ["C", "D", "E", "F", "G", "H"] {
        for sub in ["SteamLibrary", "Steam", "Games/SteamLibrary", "Games/Steam"] {
            candidates.push(addons_for_library(&PathBuf::from(format!("{}:/{}", drive, sub))));
        }
    }
    candidates.into_iter().find(|p| p.is_dir())
}

/// Default mod library folder (`<Documents>\L4D2-Mods`), created on demand.
pub fn default_library_dir() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        if !profile.trim().is_empty() {
            let docs = PathBuf::from(&profile).join("Documents");
            let base = if docs.is_dir() { docs } else { PathBuf::from(profile) };
            return base.join("L4D2-Mods");
        }
    }
    config_dir().join("library")
}

/// Accept a selection of the game root, `left4dead2`, or the `addons` folder itself.
pub fn normalize_addons_dir(selected: &Path) -> PathBuf {
    let direct = selected.join("left4dead2").join("addons");
    if direct.is_dir() {
        return direct;
    }
    let sub = selected.join("addons");
    if sub.is_dir() {
        return sub;
    }
    selected.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_variants() {
        let base = std::env::temp_dir().join(format!("cfg_test_{}", std::process::id()));
        let l4d2 = base.join("Left 4 Dead 2");
        let addons = l4d2.join("left4dead2").join("addons");
        std::fs::create_dir_all(&addons).unwrap();
        assert_eq!(normalize_addons_dir(&l4d2), addons);
        assert_eq!(normalize_addons_dir(&l4d2.join("left4dead2")), addons);
        assert_eq!(normalize_addons_dir(&addons), addons);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn settings_roundtrip_and_clamping() {
        let cfg: Config = serde_json::from_str(
            r#"{"addons_dir":"D:/x","font_path":"C:/f.ttf","ui_scale":1.25,"font_size":15.0}"#,
        )
        .unwrap();
        assert_eq!(cfg.ui_scale(), 1.25);
        assert_eq!(cfg.font_size(), 15.0);
        assert_eq!(cfg.font_path.as_deref(), Some("C:/f.ttf"));
        let json = serde_json::to_string(&cfg).unwrap();
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.ui_scale(), 1.25);
        assert_eq!(back.font_size(), 15.0);
        assert_eq!(back.theme(), "default");

        // Defaults: follow system, stock style.
        assert_eq!(cfg.theme_mode(), "system");
        assert_eq!(cfg.theme_style(), "default");

        // Legacy `theme` key still selects the style; lighting falls back to "system".
        let themed: Config = serde_json::from_str(r#"{"theme":" custom "}"#).unwrap();
        assert_eq!(themed.theme(), "custom");
        assert_eq!(themed.theme_mode(), "system");
        let bogus: Config = serde_json::from_str(r#"{"theme":"solarized"}"#).unwrap();
        assert_eq!(bogus.theme(), "default");

        // New keys win over the legacy one and are normalised.
        let mixed: Config = serde_json::from_str(
            r#"{"theme":"custom","theme_style":"default","theme_mode":" Light "}"#,
        )
        .unwrap();
        assert_eq!(mixed.theme_style(), "default");
        assert_eq!(mixed.theme_mode(), "light");
        // New style ids are recognised case-insensitively; unknown ones fall back.
        for id in ["nord", "oled", "dracula", "paper", "material", "fluent"] {
            let c: Config =
                serde_json::from_str(&format!(r#"{{"theme_style":" {} "}}"#, id.to_uppercase()))
                    .unwrap();
            assert_eq!(c.theme_style(), id);
        }
        let bogus_style: Config = serde_json::from_str(r#"{"theme_style":"winamp"}"#).unwrap();
        assert_eq!(bogus_style.theme_style(), "default");
        let bogus_mode: Config = serde_json::from_str(r#"{"theme_mode":"sepia"}"#).unwrap();
        assert_eq!(bogus_mode.theme_mode(), "system");
        let roundtrip: Config = serde_json::from_str(
            &serde_json::to_string(&Config {
                theme_mode: Some("dark".to_string()),
                theme_style: Some("custom".to_string()),
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(roundtrip.theme_mode(), "dark");
        assert_eq!(roundtrip.theme_style(), "custom");

        // Old config without the new fields still parses and falls back to defaults.
        let old: Config = serde_json::from_str(r#"{"addons_dir":null}"#).unwrap();
        assert_eq!(old.ui_scale(), DEFAULT_UI_SCALE);
        assert_eq!(old.font_size(), DEFAULT_FONT_SIZE);
        assert!(old.font_path.is_none());

        // Out-of-range / non-finite values are clamped.
        let wild: Config = serde_json::from_str(r#"{"ui_scale":9.0,"font_size":0.5}"#).unwrap();
        assert_eq!(wild.ui_scale(), MAX_UI_SCALE);
        assert_eq!(wild.font_size(), MIN_FONT_SIZE);
        let mut nan = Config::default();
        nan.ui_scale = Some(f32::NAN);
        assert_eq!(nan.ui_scale(), DEFAULT_UI_SCALE);

        // Self-update check defaults on; can be turned off.
        assert!(old.auto_check_update());
        let no_upd: Config = serde_json::from_str(r#"{"auto_check_update":false}"#).unwrap();
        assert!(!no_upd.auto_check_update());

        // IP acceleration defaults: on, automatic, no operator hint.
        assert!(old.ip_optimize());
        assert_eq!(old.ip_fixed(), "");
        assert_eq!(old.ip_operator(), "");
        let ip: Config = serde_json::from_str(
            r#"{"ip_optimize":false,"ip_fixed":" 2.17.106.6 ","ip_operator":"电信"}"#,
        )
        .unwrap();
        assert!(!ip.ip_optimize());
        assert_eq!(ip.ip_fixed(), "2.17.106.6");
        assert_eq!(ip.ip_operator(), "电信");

        // View mode: absent defaults to None (list), explicit values round-trip.
        assert!(old.view_mode.is_none());
        let vm: Config = serde_json::from_str(r#"{"view_mode":"grid"}"#).unwrap();
        assert_eq!(vm.view_mode.as_deref(), Some("grid"));

        // Category overrides: absent by default, parsed per key, unknown ids ignored.
        assert!(old.category_overrides.is_empty());
        let cats: Config = serde_json::from_str(
            r#"{"category_overrides":{"111.vpk":"weapon","222.vpk":"bogus"}}"#,
        )
        .unwrap();
        assert_eq!(cats.category_override("111.vpk"), Some(crate::category::Category::Weapon));
        assert_eq!(cats.category_override("222.vpk"), None);
        assert_eq!(cats.category_override("333.vpk"), None);
        let round = serde_json::to_string(&cats).unwrap();
        assert!(round.contains("category_overrides"));
        let plain = serde_json::to_string(&Config::default()).unwrap();
        assert!(!plain.contains("category_overrides"));

        // Library / push settings: manual push by default; 3 concurrent downloads by default.
        assert!(!old.auto_push());
        assert_eq!(old.max_concurrent_downloads(), 3);
        assert!(old.library_dir.is_none());
        let lib: Config = serde_json::from_str(
            r#"{"library_dir":"D:/L4D2-Mods","auto_push":true,"max_concurrent_downloads":99}"#,
        )
        .unwrap();
        assert_eq!(lib.library_dir.as_deref(), Some("D:/L4D2-Mods"));
        assert!(lib.auto_push());
        assert_eq!(lib.max_concurrent_downloads(), 8, "clamped to the upper bound");
        let low: Config = serde_json::from_str(r#"{"max_concurrent_downloads":0}"#).unwrap();
        assert_eq!(low.max_concurrent_downloads(), 1, "clamped to the lower bound");
        let mid: Config = serde_json::from_str(r#"{"max_concurrent_downloads":5}"#).unwrap();
        assert_eq!(mid.max_concurrent_downloads(), 5);
        assert!(default_library_dir().to_string_lossy().to_lowercase().contains("l4d2-mods"));
    }

    #[test]
    fn conflict_settings_parse_and_normalise() {
        let old: Config = serde_json::from_str("{}").unwrap();
        assert!(old.conflict_ignore_rules.is_empty());
        assert!(old.conflict_ignored_addons.is_empty());
        assert!(old.conflict_ignored_files.is_empty());
        let cfg: Config = serde_json::from_str(
            r#"{
                "conflict_ignore_rules":["scripts/talker/","*.bik"],
                "conflict_ignored_addons":["111.vpk"],
                "conflict_ignored_files":{"111.vpk":[" Materials\\Hud.vtf ",""]}
            }"#,
        )
        .unwrap();
        let rules = crate::conflict::IgnoreRules::new(cfg.conflict_ignore_rules.clone());
        assert!(rules.should_ignore("scripts/talker/a/b.txt"));
        assert!(rules.should_ignore("media/intro.bik"));
        assert!(!rules.should_ignore("materials/hud.vtf"));
        let cc = cfg.conflict_config();
        assert!(cc.ignored_addons.contains("111.vpk"));
        assert!(cc
            .ignored_files
            .get("111.vpk")
            .unwrap()
            .contains("materials/hud.vtf"));
        // Defaults are omitted from the serialized config.
        let plain = serde_json::to_string(&Config::default()).unwrap();
        assert!(!plain.contains("conflict_"));
    }

    #[test]
    fn libraryfolders_parsing_handles_both_formats() {
        let text = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
	}
	"1"
	{
		"path"		"D:\\SteamLibrary"
	}
	"2"		"E:\\OldLibrary"
}
"#;
        let paths = library_paths_from_text(text);
        assert_eq!(
            paths,
            vec![
                "C:\\Program Files (x86)\\Steam".to_string(),
                "D:\\SteamLibrary".to_string(),
                "E:\\OldLibrary".to_string()
            ]
        );
    }

    #[test]
    fn legacy_config_folder_is_copied_once_into_renamed_folder() {
        let root = std::env::temp_dir().join(format!("l4d2mm_cfgmig_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let legacy = root.join("l4d2-mod-manager");
        let new_dir = root.join("vpkeeper");
        std::fs::create_dir_all(legacy.join("thumbs")).unwrap();
        std::fs::write(legacy.join("config.json"), "{\"font_size\":14.0}").unwrap();
        std::fs::write(legacy.join("thumbs").join("1.img"), b"img").unwrap();

        migrate_legacy_config_dir(&legacy, &new_dir);
        assert_eq!(std::fs::read_to_string(new_dir.join("config.json")).unwrap(), "{\"font_size\":14.0}");
        assert!(new_dir.join("thumbs").join("1.img").is_file());
        assert!(legacy.join("config.json").is_file(), "legacy folder stays as a backup");

        // Once the new config exists, nothing is overwritten.
        std::fs::write(new_dir.join("config.json"), "{\"font_size\":16.0}").unwrap();
        std::fs::write(legacy.join("config.json"), "{\"font_size\":9.0}").unwrap();
        migrate_legacy_config_dir(&legacy, &new_dir);
        assert_eq!(std::fs::read_to_string(new_dir.join("config.json")).unwrap(), "{\"font_size\":16.0}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
