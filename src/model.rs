//! Addon model, directory scanning, and file operations (enable/disable/import/trash).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::UNIX_EPOCH;

#[cfg(test)]
use crate::addonlist::AddonList;
use crate::category::{self, CategoryInfo};
use crate::kv::AddonInfo;
use crate::meta::{self, WorkshopMeta};
use crate::util::{self, PREVIEW_EXTS};
use crate::vpk::Vpk;

#[derive(Debug, Clone, PartialEq)]
pub struct UpdateInfo {
    pub remote_time_updated: i64,
    pub remote_size: u64,
    pub file_url: String,
    pub title: String,
    pub preview_url: String,
    pub description: String,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UpdateState {
    Unknown,
    UpToDate,
    Available(UpdateInfo),
    Unavailable,
    Error(String),
}

impl UpdateState {
    pub fn is_available(&self) -> bool {
        matches!(self, UpdateState::Available(_))
    }
}

#[derive(Debug, Clone)]
pub struct Addon {
    /// VPK file name incl. extension, e.g. `123456.vpk`; also the addonlist key.
    pub key: String,
    pub enabled: bool,
    /// Current VPK location (addons root or addons/disabled).
    pub path: PathBuf,
    pub size: u64,
    pub modified_ts: i64,
    pub info: AddonInfo,
    pub meta: Option<WorkshopMeta>,
    /// Workshop ID from `.meta`, or from a numeric-only file name.
    pub workshop_id: Option<String>,
    pub preview_path: Option<PathBuf>,
    // Resolved display fields
    pub title: String,
    pub author: String,
    pub version: String,
    pub description: String,
    pub tags: Vec<String>,
    pub update: UpdateState,
    pub error: Option<String>,
    /// Internal VPK file paths (lowercase, `/` separators, without `addoninfo.txt`), used for
    /// conflict detection between enabled addons.
    pub files: Vec<String>,
    /// Detected + effective category.
    pub category: CategoryInfo,
}

impl Addon {
    pub fn is_workshop(&self) -> bool {
        self.workshop_id.is_some()
    }

    /// Whether the workshop ID was inferred from the file name (no usable `.meta` id).
    pub fn workshop_id_from_filename(&self) -> bool {
        match (&self.workshop_id, &self.meta) {
            (Some(_), None) => true,
            (Some(_), Some(m)) => m.workshop_id.trim().is_empty(),
            _ => false,
        }
    }

    /// Recompute display fields from `meta` + `info` (after a meta change).
    pub fn refresh_display(&mut self) {
        let meta_title = self.meta.as_ref().map(|m| m.clean_title()).unwrap_or_default();
        self.title = if !meta_title.is_empty() {
            meta_title
        } else if !self.info.title.is_empty() {
            self.info.title.clone()
        } else {
            self.key.trim_end_matches(".vpk").to_string()
        };
        let meta_author = self.meta.as_ref().map(|m| m.author.trim().to_string()).unwrap_or_default();
        self.author = if !meta_author.is_empty() {
            meta_author
        } else {
            self.info.author.clone()
        };
        let meta_desc = self.meta.as_ref().map(|m| m.description.clone()).unwrap_or_default();
        self.description = if !meta_desc.trim().is_empty() { meta_desc } else { self.info.description.clone() };
        self.tags = self.info.tags();
    }
}

pub fn is_workshop_numeric_stem(stem: &str) -> bool {
    stem.len() >= 5 && stem.chars().all(|c| c.is_ascii_digit())
}

/// Build an `Addon` from a VPK path (read-only inspection: header/tree + addoninfo + sibling meta).
pub fn build_addon(vpk_path: &Path, enabled: bool) -> Addon {
    let key = vpk_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = vpk_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut size = 0u64;
    let mut modified_ts = 0i64;
    if let Ok(m) = std::fs::metadata(vpk_path) {
        size = m.len();
        if let Ok(t) = m.modified() {
            modified_ts = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        }
    }

    let mut error: Option<String> = None;
    let mut info = AddonInfo::default();
    let mut files: Vec<String> = Vec::new();
    let mut opened: Option<Vpk> = None;
    match Vpk::open(vpk_path) {
        Ok(vpk) => {
            files = collect_files(&vpk);
            if let Some(text) = vpk.read_addoninfo_text() {
                info = AddonInfo::from_text(&text);
            }
            opened = Some(vpk);
        }
        Err(e) => error = Some(e),
    }

    let wm = meta::load_meta(vpk_path);
    let mut workshop_id = wm
        .as_ref()
        .map(|m| m.workshop_id.trim().to_string())
        .filter(|s| !s.is_empty());
    if workshop_id.is_none() && is_workshop_numeric_stem(&stem) {
        workshop_id = Some(stem.clone());
    }

    let mut preview_path = util::preview_path_for(vpk_path);
    if preview_path.is_none() {
        if let Some(vpk) = &opened {
            preview_path = extract_embedded_preview(vpk, vpk_path);
        }
    }

    let mut addon = Addon {
        key,
        enabled,
        path: vpk_path.to_path_buf(),
        size,
        modified_ts,
        info,
        meta: wm,
        workshop_id,
        preview_path,
        title: String::new(),
        author: String::new(),
        version: String::new(),
        description: String::new(),
        tags: Vec::new(),
        update: UpdateState::Unknown,
        error,
        files,
        category: CategoryInfo::default(),
    };
    addon.version = addon.info.version.clone();
    addon.refresh_display();
    let inferred = category::infer(&addon.files, &addon.tags);
    addon.category = CategoryInfo {
        inferred,
        effective: inferred,
        manual: false,
    };
    addon
}

/// Root-level cover images packed inside addons (`addonimage.jpg` etc.).
const EMBEDDED_PREVIEW_EXTS: [&str; 5] = ["jpg", "jpeg", "png", "gif", "bmp"];
/// Guard against absurd payloads declared in the VPK directory tree.
const MAX_EMBEDDED_PREVIEW: u32 = 8 * 1024 * 1024;

/// Local addons carry their cover inside the archive (`addonimage.jpg|png|...`). Extract it once
/// as a sibling file so they show a thumbnail like Workshop downloads. Best effort: returns
/// `None` when there is no usable embedded image or the folder is not writable.
fn extract_embedded_preview(vpk: &Vpk, vpk_path: &Path) -> Option<PathBuf> {
    let entry = EMBEDDED_PREVIEW_EXTS.iter().find_map(|ext| vpk.find_root("addonimage", ext))?;
    if entry.length > MAX_EMBEDDED_PREVIEW {
        return None;
    }
    let bytes = vpk.read_entry(entry).ok()?;
    crate::update::save_preview(vpk_path, &bytes)
}

/// Internal paths of every VPK entry, lowercased and de-duplicated (`addoninfo.txt` excluded).
fn collect_files(vpk: &Vpk) -> Vec<String> {
    let mut out: Vec<String> = vpk
        .entries
        .iter()
        .map(|e| e.full_name().replace('\\', "/").to_ascii_lowercase())
        .filter(|p| p != "addoninfo.txt")
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Re-read the VPK directory listing after the file was replaced in place (update) and refresh
/// `files` + inferred category. A manual category override (`category.manual`) is preserved.
pub fn refresh_index(addon: &mut Addon) {
    match Vpk::open(&addon.path) {
        Ok(vpk) => {
            if addon.preview_path.is_none() {
                addon.preview_path = extract_embedded_preview(&vpk, &addon.path);
            }
            addon.files = collect_files(&vpk);
            if let Some(text) = vpk.read_addoninfo_text() {
                addon.info = AddonInfo::from_text(&text);
            }
            addon.refresh_display();
            addon.category.inferred = category::infer(&addon.files, &addon.tags);
        }
        Err(_) => {
            addon.files.clear();
            addon.category.inferred = crate::category::Category::Other;
        }
    }
    if !addon.category.manual {
        addon.category.effective = addon.category.inferred;
    }
}

/// VPK files in `dir` (optionally plus `dir/disabled/`, kept for plain-folder use).
/// Files managed by push (`l4d2mm_link_*.vpk`) are never listed as addons.
pub fn list_vpk_files(dir: &Path) -> Vec<(PathBuf, bool)> {
    let mut out = Vec::new();
    let mut push_dir = |dir: &Path, enabled: bool| {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                let name = ent.file_name().to_string_lossy().into_owned();
                if p.is_file()
                    && p.extension()
                        .map(|e| e.eq_ignore_ascii_case("vpk"))
                        .unwrap_or(false)
                    && !crate::library::is_managed_name(&name)
                {
                    out.push((p, enabled));
                }
            }
        }
    };
    push_dir(dir, true);
    push_dir(&dir.join("disabled"), false);
    out.sort_by(|a, b| {
        a.0.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
            .cmp(&b.0.file_name().unwrap_or_default().to_string_lossy().to_lowercase())
    });
    out
}

pub enum ScanEvent {
    Progress { done: usize, total: usize },
    Addon(Box<Addon>),
    Finished { total: usize, failed: usize },
}

/// Scan addons dir with a small worker pool; each addon is streamed via `cb`.
pub fn scan_addons<F: FnMut(ScanEvent)>(addons_dir: &Path, mut cb: F) {
    let files = list_vpk_files(addons_dir);
    let total = files.len();
    cb(ScanEvent::Progress { done: 0, total });
    if total == 0 {
        cb(ScanEvent::Finished { total: 0, failed: 0 });
        return;
    }
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8)
        .min(total);
    let next = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel::<(usize, Addon)>();
    let files_ref = &files;
    let failed = std::thread::scope(|scope| {
        for _ in 0..workers {
            let tx = tx.clone();
            let next = &next;
            scope.spawn(move || loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= files_ref.len() {
                    break;
                }
                let (path, enabled) = &files_ref[i];
                let addon = build_addon(path, *enabled);
                if tx.send((i, addon)).is_err() {
                    break;
                }
            });
        }
        drop(tx);
        let mut done = 0usize;
        let mut failed = 0usize;
        for (_i, addon) in rx {
            done += 1;
            if addon.error.is_some() {
                failed += 1;
            }
            cb(ScanEvent::Progress { done, total });
            cb(ScanEvent::Addon(Box::new(addon)));
        }
        failed
    });
    cb(ScanEvent::Finished { total, failed });
}

/// The game keeps `addonlist.txt` in `left4dead2/` (the parent of `addons/`).
pub fn addonlist_path(addons_dir: &Path) -> PathBuf {
    match addons_dir.parent() {
        Some(p) if p.is_dir() => p.join("addonlist.txt"),
        _ => addons_dir.join("addonlist.txt"),
    }
}

/// All existing files belonging to an addon: `<stem>.vpk`, `<stem>.meta`, preview images.
pub fn companion_files(vpk: &Path) -> Vec<PathBuf> {
    let mut out = vec![vpk.to_path_buf()];
    let (Some(dir), Some(stem)) = (vpk.parent(), vpk.file_stem()) else {
        return out;
    };
    let stem = stem.to_string_lossy();
    let m = dir.join(format!("{}.meta", stem));
    if m.is_file() {
        out.push(m);
    }
    for ext in PREVIEW_EXTS {
        let p = dir.join(format!("{}.{}", stem, ext));
        if p.is_file() {
            out.push(p);
        }
    }
    out
}

/// Move an addon (and companions) to the Windows Recycle Bin (SHFileOperation with FOF_ALLOWUNDO,
/// so the user can restore it from the system Recycle Bin). Non-Windows falls back to plain delete.
/// The caller is responsible for dropping its entry from the library state and re-pushing.
pub fn move_to_trash(_addons_dir: &Path, addon: &Addon) -> Result<(), String> {
    let files = companion_files(&addon.path);
    if files.is_empty() {
        return Err("没有可删除的文件".to_string());
    }
    #[cfg(windows)]
    {
        recycle_files(&files)
    }
    #[cfg(not(windows))]
    {
        for f in &files {
            std::fs::remove_file(f).map_err(|e| format!("删除失败 {}: {}", f.display(), e))?;
        }
        Ok(())
    }
}

/// Double-null-terminated UTF-16 path list for `SHFileOperationW` (full paths, no `\\?\` prefix).
#[cfg(windows)]
fn recycle_from_list(files: &[PathBuf]) -> Result<Vec<u16>, String> {
    let mut from: Vec<u16> = Vec::new();
    for f in files {
        let full = std::fs::canonicalize(f).map_err(|e| format!("无法定位文件 {}: {}", f.display(), e))?;
        let lossy = full.to_string_lossy().into_owned();
        let path = lossy.strip_prefix(r"\\?\").unwrap_or(&lossy);
        from.extend(path.encode_utf16());
        from.push(0);
    }
    from.push(0);
    Ok(from)
}

#[cfg(windows)]
fn recycle_files(files: &[PathBuf]) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, SHFILEOPSTRUCTW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI,
        FOF_SILENT, FO_DELETE,
    };
    let from = recycle_from_list(files)?;
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = from.as_ptr();
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT) as u16;
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc != 0 {
        return Err(format!("移到系统回收站失败（错误码 0x{:X}）", rc));
    }
    if op.fAnyOperationsAborted != 0 {
        return Err("移到回收站的操作被取消".to_string());
    }
    for f in files {
        if f.exists() {
            return Err(format!("文件未能移入回收站: {}", f.display()));
        }
    }
    Ok(())
}

/// Copy a VPK (plus sibling meta/preview) into the mod library folder.
/// The caller enables it in the library state and pushes it to the game.
pub fn import_vpk(addons_dir: &Path, src: &Path) -> Result<PathBuf, String> {
    if !src.is_file() {
        return Err("文件不存在".to_string());
    }
    let name = src.file_name().ok_or("非法文件名")?.to_os_string();
    let name_str = name.to_string_lossy().into_owned();
    if !name_str.to_lowercase().ends_with(".vpk") {
        return Err(format!("只支持 .vpk 文件: {}", name_str));
    }
    let dst = addons_dir.join(&name);
    if dst.exists() {
        return Err(format!("模组库中已存在同名文件: {}", name_str));
    }
    std::fs::create_dir_all(addons_dir).map_err(|e| format!("创建目录失败: {}", e))?;
    std::fs::copy(src, &dst).map_err(|e| format!("复制失败: {}", e))?;
    // Copy companions if they exist next to the source and are missing at the destination.
    for comp in companion_files(src).into_iter().skip(1) {
        if let Some(fname) = comp.file_name() {
            let target = addons_dir.join(fname);
            if !target.exists() {
                let _ = std::fs::copy(&comp, &target);
            }
        }
    }
    Ok(dst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vpk::build_test_vpk;

    fn setup_sandbox(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("l4d2mm_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let addons = dir.join("addons");
        std::fs::create_dir_all(addons.join("disabled")).unwrap();
        std::fs::write(
            dir.join("addonlist.txt"),
            "\"AddonList\"\n{\n\t\"local_mod.vpk\"\t\t\"1\"\n\t\"999999.vpk\"\t\t\"0\"\n}\n",
        )
        .unwrap();
        // local addon with addoninfo
        let info = "\"AddonInfo\" { addontitle \"本地测试MOD\" addonauthor \"作者甲\" addonversion \"1.2\" addonContent_Skin 1 }";
        std::fs::write(
            addons.join("local_mod.vpk"),
            build_test_vpk(&[(" ", "addoninfo", "txt", info.as_bytes()), ("materials/a", "b", "vmt", b"x")]),
        )
        .unwrap();
        std::fs::write(addons.join("local_mod.jpg"), b"fakejpg").unwrap();
        // workshop addon with meta, disabled
        std::fs::write(
            addons.join("disabled").join("999999.vpk"),
            build_test_vpk(&[(" ", "addoninfo", "txt", "\"AddonInfo\"{ addontitle \"VPK内标题\" }".as_bytes())]),
        )
        .unwrap();
        std::fs::write(
            addons.join("disabled").join("999999.meta"),
            r#"{"workshop_id":"999999","title":"工坊标题\n","author":"","description":"描述","time_updated":""}"#,
        )
        .unwrap();
        dir
    }

    fn scan_all(addons: &Path) -> Vec<Addon> {
        let mut v = Vec::new();
        scan_addons(addons, |ev| {
            if let ScanEvent::Addon(a) = ev {
                v.push(*a);
            }
        });
        v
    }

    #[test]
    fn scans_active_and_disabled_with_workshop_detection() {
        let dir = setup_sandbox("scan");
        let addons = dir.join("addons");
        let mut all = scan_all(&addons);
        all.sort_by(|a, b| a.key.cmp(&b.key));
        assert_eq!(all.len(), 2);

        let local = all.iter().find(|a| a.key == "local_mod.vpk").unwrap();
        assert!(local.enabled);
        assert_eq!(local.title, "本地测试MOD");
        assert_eq!(local.author, "作者甲");
        assert_eq!(local.version, "1.2");
        assert_eq!(local.tags, vec!["皮肤".to_string()]);
        assert!(!local.is_workshop());
        assert!(local.preview_path.is_some());
        assert!(local.error.is_none());
        // Internal file list feeds conflict detection; a plain material with the 皮肤 tag is 其他.
        assert_eq!(local.files, vec!["materials/a/b.vmt".to_string()]);
        assert_eq!(local.category.inferred, crate::category::Category::Other);
        assert_eq!(local.category.effective, crate::category::Category::Other);
        assert!(!local.category.manual);

        let ws = all.iter().find(|a| a.key == "999999.vpk").unwrap();
        assert!(!ws.enabled);
        assert_eq!(ws.title, "工坊标题");
        assert_eq!(ws.workshop_id.as_deref(), Some("999999"));
        assert!(ws.is_workshop());
        assert!(!ws.workshop_id_from_filename());
        assert_eq!(ws.description, "描述");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn numeric_stem_without_meta_is_detected_as_workshop() {
        let dir = setup_sandbox("numeric");
        let addons = dir.join("addons");
        std::fs::write(addons.join("3850919677.vpk"), build_test_vpk(&[(" ", "addoninfo", "txt", b"\"AddonInfo\"{ addontitle \"Numeric\" }")])).unwrap();
        let all = scan_all(&addons);
        let a = all.iter().find(|a| a.key == "3850919677.vpk").unwrap();
        assert_eq!(a.workshop_id.as_deref(), Some("3850919677"));
        assert!(a.workshop_id_from_filename());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trash_and_import_work_on_the_library_folder() {
        let dir = setup_sandbox("trash");
        let addons = dir.join("addons");
        let all = scan_all(&addons);
        let local = all.iter().find(|a| a.key == "local_mod.vpk").unwrap().clone();
        let files = companion_files(&local.path);
        assert_eq!(files.len(), 2);
        #[cfg(windows)]
        {
            // Actual deletion goes to the system Recycle Bin, which we do not want to touch
            // in unit tests; just check the SHFileOperationW path list format.
            let list = recycle_from_list(&files).unwrap();
            assert_eq!(list.last(), Some(&0));
            assert_eq!(list[list.len() - 2], 0);
            assert_eq!(list.iter().filter(|c| **c == 0).count(), files.len() + 1);
        }
        #[cfg(not(windows))]
        {
            move_to_trash(&addons, &local).unwrap();
            assert!(!addons.join("local_mod.vpk").exists());
            assert!(!addons.join("local_mod.jpg").exists());
        }

        // import from outside: copied into the library, no addonlist side effects
        let ext = dir.join("incoming");
        std::fs::create_dir_all(&ext).unwrap();
        let src = ext.join("new_mod.vpk");
        std::fs::write(&src, build_test_vpk(&[(" ", "addoninfo", "txt", b"\"AddonInfo\"{ addontitle \"New\" }")])).unwrap();
        std::fs::write(ext.join("new_mod.jpg"), b"img").unwrap();
        let dst = import_vpk(&addons, &src).unwrap();
        assert_eq!(dst, addons.join("new_mod.vpk"));
        assert!(addons.join("new_mod.jpg").is_file());
        assert_eq!(AddonList::load(&addonlist_path(&addons)).get("new_mod.vpk"), None);
        // duplicate import fails
        assert!(import_vpk(&addons, &src).is_err());
        // managed push links are never listed as addons
        std::fs::write(addons.join("l4d2mm_link_1.vpk"), b"link placeholder").unwrap();
        let names: Vec<String> = scan_all(&addons).into_iter().map(|a| a.key).collect();
        assert!(!names.iter().any(|n| n.starts_with("l4d2mm_link_")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_embedded_addonimage_as_preview() {
        let dir = setup_sandbox("embedded");
        let addons = dir.join("addons");
        // JPEG magic is enough for format sniffing; the payload is opaque bytes.
        let mut jpg: Vec<u8> = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        jpg.extend(std::iter::repeat(0x20u8).take(64));

        std::fs::write(
            addons.join("embedded_cover.vpk"),
            build_test_vpk(&[
                (" ", "addoninfo", "txt", b"\"AddonInfo\"{ addontitle \"Embedded\" }"),
                (" ", "addonimage", "jpg", &jpg),
            ]),
        )
        .unwrap();
        let all = scan_all(&addons);
        let a = all.iter().find(|x| x.key == "embedded_cover.vpk").unwrap();
        let preview = a.preview_path.clone().expect("embedded addonimage should become the preview");
        assert_eq!(preview, addons.join("embedded_cover.jpg"));
        assert_eq!(std::fs::read(&preview).unwrap(), jpg);
        // The cover entry is also indexed as a regular internal file.
        assert!(a.files.iter().any(|f| f == "addonimage.jpg"));

        // A sibling preview always wins over the embedded image and is left untouched.
        let sibling = b"fakejpg".to_vec();
        std::fs::write(addons.join("sibling_first.jpg"), &sibling).unwrap();
        std::fs::write(
            addons.join("sibling_first.vpk"),
            build_test_vpk(&[(" ", "addonimage", "jpg", &jpg)]),
        )
        .unwrap();
        let all = scan_all(&addons);
        let s = all.iter().find(|x| x.key == "sibling_first.vpk").unwrap();
        assert_eq!(s.preview_path, Some(addons.join("sibling_first.jpg")));
        assert_eq!(std::fs::read(addons.join("sibling_first.jpg")).unwrap(), sibling);

        // Without an embedded image or sibling file, no preview is invented.
        std::fs::write(
            addons.join("no_cover.vpk"),
            build_test_vpk(&[(" ", "addoninfo", "txt", b"\"AddonInfo\"{ addontitle \"NoCover\" }")]),
        )
        .unwrap();
        let all = scan_all(&addons);
        let n = all.iter().find(|x| x.key == "no_cover.vpk").unwrap();
        assert!(n.preview_path.is_none());
        assert!(!addons.join("no_cover.jpg").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
