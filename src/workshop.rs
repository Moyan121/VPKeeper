//! Workshop link resolution (single items + collections) and download/install into the mod library.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[cfg(test)]
use crate::addonlist::AddonList;
use crate::meta;
use crate::model;
use crate::steam::{self, RemoteDetail};
use crate::update;
use crate::util;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupKind {
    Item,
    Collection,
}

/// Where a workshop item is currently installed locally.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalState {
    None,
    Enabled,
    Disabled,
}

#[derive(Debug, Clone)]
pub struct WorkshopItem {
    pub id: String,
    pub title: String,
    /// File name reported by Steam (e.g. `pak01_dir.vpk`), cleaned of folder prefixes.
    pub filename: String,
    pub size: u64,
    pub file_url: String,
    pub preview_url: String,
    pub description: String,
    pub time_updated: i64,
    pub creator: String,
    pub is_main: bool,
    /// True when this item is a "required item" (必需物品) of the group's main item.
    pub is_required: bool,
    pub downloadable: bool,
    /// Why the item cannot be downloaded.
    pub reason: Option<String>,
    pub local: LocalState,
}

impl WorkshopItem {
    pub fn is_installed(&self) -> bool {
        self.local != LocalState::None
    }

    pub fn workshop_url(&self) -> String {
        util::workshop_url(&self.id)
    }
}

#[derive(Debug, Clone)]
pub struct WorkshopGroup {
    pub root_id: String,
    pub title: String,
    pub url: String,
    pub kind: GroupKind,
    /// For `GroupKind::Item` this is the single root item. For collections these are the children in order.
    pub items: Vec<WorkshopItem>,
    /// Set when the group itself could not be resolved (network error, Steam unavailable...).
    pub error: Option<String>,
    /// Set when checking the main item's "Required items" list failed (non-fatal).
    pub required_error: Option<String>,
}

impl WorkshopGroup {
    pub fn downloadable(&self) -> Vec<&WorkshopItem> {
        self.items.iter().filter(|i| i.downloadable).collect()
    }

    pub fn downloadable_count(&self) -> usize {
        self.items.iter().filter(|i| i.downloadable).count()
    }
}

/// Index of workshop IDs already installed in `addons/` (enabled) or `addons/disabled/`.
#[derive(Debug, Default)]
pub struct InstallIndex {
    entries: HashMap<String, (PathBuf, bool)>,
}

impl InstallIndex {
    pub fn build(addons_dir: &Path) -> Self {
        Self::build_inner(addons_dir, None)
    }

    /// Build an index for a mod library folder, reading enabled flags from its state file.
    pub fn build_with_state(library_dir: &Path, state: &crate::library::LibraryState) -> Self {
        Self::build_inner(library_dir, Some(state))
    }

    fn build_inner(addons_dir: &Path, state: Option<&crate::library::LibraryState>) -> Self {
        let mut entries = HashMap::new();
        for (dir, default_enabled) in [(addons_dir.to_path_buf(), true), (addons_dir.join("disabled"), false)] {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for ent in rd.flatten() {
                let path = ent.path();
                if !path.is_file() {
                    continue;
                }
                let key = ent.file_name().to_string_lossy().into_owned();
                if crate::library::is_managed_name(&key) {
                    continue;
                }
                let is_vpk = path
                    .extension()
                    .map(|e| e.eq_ignore_ascii_case("vpk"))
                    .unwrap_or(false);
                if !is_vpk {
                    continue;
                }
                let enabled = state.map(|s| s.is_enabled(&key)).unwrap_or(default_enabled);
                if let Some(m) = meta::load_meta(&path) {
                    let id = m.workshop_id.trim();
                    if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
                        entries.insert(id.to_string(), (path.clone(), enabled));
                    }
                }
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    if model::is_workshop_numeric_stem(stem) {
                        entries
                            .entry(stem.to_string())
                            .or_insert_with(|| (path.clone(), enabled));
                    }
                }
            }
        }
        InstallIndex { entries }
    }

    pub fn get(&self, id: &str) -> Option<&(PathBuf, bool)> {
        self.entries.get(id)
    }
}

fn local_state(index: &InstallIndex, id: &str) -> LocalState {
    match index.get(id) {
        Some((_, true)) => LocalState::Enabled,
        Some((_, false)) => LocalState::Disabled,
        None => LocalState::None,
    }
}

/// Only Steam's own content hosts may be downloaded from.
pub fn is_allowed_download_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = authority.split(':').next().unwrap_or("");
    host == "steamusercontent.com"
        || host.ends_with(".steamusercontent.com")
        || host == "steamcontent.com"
        || host.ends_with(".steamcontent.com")
}

fn validate_row(row: &RemoteDetail, filename: &str) -> Result<(), String> {
    if row.result != 1 {
        return Err("工坊物品不可用（可能已下架）".to_string());
    }
    if row.banned {
        return Err("该物品已被 Steam 封禁".to_string());
    }
    if row.consumer_app_id != 0 && row.consumer_app_id != steam::L4D2_APP_ID {
        return Err("不是 Left 4 Dead 2 的工坊物品".to_string());
    }
    let url = row.file_url.trim();
    if url.is_empty() {
        return Err("Steam 未提供下载地址（可能是合集或预览条目）".to_string());
    }
    if !is_allowed_download_url(url) {
        return Err("下载地址不受支持".to_string());
    }
    if filename.is_empty() {
        return Err("Steam 未提供文件名".to_string());
    }
    let ext = filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    if ext != "vpk" {
        if matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp") {
            return Err("该条目没有可下载的 VPK 文件（合集/预览条目）".to_string());
        }
        return Err(format!("暂不支持 .{} 文件（仅支持 .vpk）", ext));
    }
    Ok(())
}

pub fn item_from_remote(row: &RemoteDetail, id: &str, is_main: bool, index: &InstallIndex) -> WorkshopItem {
    let filename = steam::clean_workshop_filename(&row.filename);
    let reason = validate_row(row, &filename).err();
    WorkshopItem {
        id: id.to_string(),
        title: row.title.trim().to_string(),
        filename,
        size: row.file_size,
        file_url: row.file_url.trim().to_string(),
        preview_url: row.preview_url.trim().to_string(),
        description: row.description.clone(),
        time_updated: row.time_updated,
        creator: row.creator.clone(),
        is_main,
        is_required: false,
        downloadable: reason.is_none(),
        reason,
        local: local_state(index, id),
    }
}

fn missing_item(id: &str, is_main: bool, index: &InstallIndex) -> WorkshopItem {
    WorkshopItem {
        id: id.to_string(),
        title: format!("#{}", id),
        filename: String::new(),
        size: 0,
        file_url: String::new(),
        preview_url: String::new(),
        description: String::new(),
        time_updated: 0,
        creator: String::new(),
        is_main,
        is_required: false,
        downloadable: false,
        reason: Some("Steam 未返回该物品（可能已下架或无权访问）".to_string()),
        local: local_state(index, id),
    }
}

pub fn build_item_group(root_id: &str, row: Option<&RemoteDetail>, index: &InstallIndex) -> WorkshopGroup {
    let url = util::workshop_url(root_id);
    match row {
        None => WorkshopGroup {
            root_id: root_id.to_string(),
            title: format!("工坊物品 #{}", root_id),
            url,
            kind: GroupKind::Item,
            items: vec![missing_item(root_id, true, index)],
            error: None,
            required_error: None,
        },
        Some(r) => {
            let item = item_from_remote(r, root_id, true, index);
            let title = if item.title.is_empty() {
                format!("工坊物品 #{}", root_id)
            } else {
                item.title.clone()
            };
            WorkshopGroup {
                root_id: root_id.to_string(),
                title,
                url,
                kind: GroupKind::Item,
                items: vec![item],
                error: None,
                required_error: None,
            }
        }
    }
}

pub fn build_collection_group(
    root_id: &str,
    children: &[String],
    rows_by_id: &HashMap<String, RemoteDetail>,
    index: &InstallIndex,
) -> WorkshopGroup {
    let title = rows_by_id
        .get(root_id)
        .map(|r| r.title.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| format!("合集 #{}", root_id));
    let items = children
        .iter()
        .map(|cid| match rows_by_id.get(cid) {
            Some(r) => item_from_remote(r, cid, false, index),
            None => missing_item(cid, false, index),
        })
        .collect();
    WorkshopGroup {
        root_id: root_id.to_string(),
        title,
        url: util::workshop_url(root_id),
        kind: GroupKind::Collection,
        items,
        error: None,
        required_error: None,
    }
}

fn error_group(root_id: &str, msg: String) -> WorkshopGroup {
    WorkshopGroup {
        root_id: root_id.to_string(),
        title: format!("#{}", root_id),
        url: util::workshop_url(root_id),
        kind: GroupKind::Item,
        items: Vec::new(),
        error: Some(msg),
        required_error: None,
    }
}

/// Append `refs` (the main item's "Required items") to a single-item group.
/// IDs already present in the group are skipped, missing Steam metadata falls back to the page title.
pub fn append_required_items(
    group: &mut WorkshopGroup,
    refs: &[steam::RequiredRef],
    rows: &[RemoteDetail],
    index: &InstallIndex,
) {
    let by_id: HashMap<&str, &RemoteDetail> = rows.iter().map(|r| (r.id.as_str(), r)).collect();
    for rf in refs {
        let rid = rf.id.trim();
        if rid.is_empty() || group.items.iter().any(|it| it.id == rid) {
            continue;
        }
        let mut item = match by_id.get(rid) {
            Some(r) => item_from_remote(r, rid, false, index),
            None => missing_item(rid, false, index),
        };
        let fallback_title = format!("#{}", rid);
        if !rf.title.trim().is_empty() && (item.title.trim().is_empty() || item.title == fallback_title) {
            item.title = rf.title.trim().to_string();
        }
        item.is_required = true;
        group.items.push(item);
    }
}

/// Fetch and attach the "Required items" of the group's main workshop item (best effort).
fn detect_required_items(group: &mut WorkshopGroup, index: &InstallIndex) {
    let root_id = group.root_id.clone();
    let refs = match steam::fetch_required_items(&root_id) {
        Ok(v) => v,
        Err(e) => {
            group.required_error = Some(format!("检测必需物品失败: {}", e));
            return;
        }
    };
    let refs: Vec<steam::RequiredRef> = refs
        .into_iter()
        .filter(|r| r.id != root_id && !group.items.iter().any(|it| it.id == r.id))
        .collect();
    if refs.is_empty() {
        return;
    }
    let ids: Vec<String> = refs.iter().map(|r| r.id.clone()).collect();
    match steam::fetch_details(&ids) {
        Ok(rows) => append_required_items(group, &refs, &rows, index),
        Err(e) => {
            let before = group.items.len();
            append_required_items(group, &refs, &[], index);
            for it in group.items.iter_mut().skip(before) {
                it.reason = Some("暂未获取到该必需物品的详情".to_string());
            }
            group.required_error = Some(format!("必需物品详情获取失败: {}", e));
        }
    }
}

/// Resolve one workshop ID: a collection expands into its children, otherwise it is a single item.
pub fn resolve_one(root_id: &str, library_dir: Option<&Path>) -> WorkshopGroup {
    let index = library_dir
        .map(|d| InstallIndex::build_with_state(d, &crate::library::load(d)))
        .unwrap_or_default();
    let children = match steam::fetch_collection_children(root_id) {
        Ok(v) => v,
        Err(e) => return error_group(root_id, format!("查询合集信息失败: {}", e)),
    };
    if !children.is_empty() {
        let mut ids: Vec<String> = Vec::with_capacity(children.len() + 1);
        ids.push(root_id.to_string());
        for c in &children {
            if !ids.contains(c) {
                ids.push(c.clone());
            }
        }
        let rows = match steam::fetch_details(&ids) {
            Ok(r) => r,
            Err(e) => return error_group(root_id, format!("获取合集子项失败: {}", e)),
        };
        let map: HashMap<String, RemoteDetail> = rows.into_iter().map(|r| (r.id.clone(), r)).collect();
        return build_collection_group(root_id, &children, &map, &index);
    }
    match steam::fetch_details(&[root_id.to_string()]) {
        Ok(rows) => {
            let row = rows.into_iter().find(|r| r.id == root_id);
            let mut group = build_item_group(root_id, row.as_ref(), &index);
            if group.error.is_none() && row.as_ref().map(|r| r.is_ok()).unwrap_or(false) {
                detect_required_items(&mut group, &index);
            }
            group
        }
        Err(e) => error_group(root_id, format!("获取工坊信息失败: {}", e)),
    }
}

/// Parse user input (links and/or IDs) and resolve every entry (blocking).
pub fn resolve_links(input: &str, library_dir: Option<&Path>) -> Result<Vec<WorkshopGroup>, String> {
    let ids = steam::parse_workshop_input(input)?;
    Ok(ids.iter().map(|id| resolve_one(id, library_dir)).collect())
}

/// Where an item would be installed: an existing copy (by workshop ID) is reused.
pub fn target_for(library_dir: &Path, id: &str) -> (PathBuf, bool, bool) {
    let index = InstallIndex::build(library_dir);
    if let Some((p, enabled)) = index.get(id) {
        (p.clone(), true, *enabled)
    } else {
        (library_dir.join(format!("{}.vpk", id)), false, true)
    }
}

fn verify_vpk_header(path: &Path) -> Result<(), String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| format!("打开下载文件失败: {}", e))?;
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic)
        .map_err(|_| "下载的文件过小，不是有效的 VPK".to_string())?;
    if magic != [0x34, 0x12, 0xAA, 0x55] {
        return Err("下载的文件不是有效的 VPK（文件头不匹配）".to_string());
    }
    Ok(())
}

/// Download `item` to `<library>/temp` and install it as `<id>.vpk` (or over an existing copy).
/// The library state (enabled flag) and the push into the game folder are handled by the caller.
pub fn download_and_install<F: FnMut(u64, u64)>(
    library_dir: &Path,
    item: &WorkshopItem,
    cancel: &AtomicBool,
    progress: F,
) -> Result<PathBuf, String> {
    if !item.downloadable {
        return Err(item
            .reason
            .clone()
            .unwrap_or_else(|| "该条目不可下载".to_string()));
    }
    if !is_allowed_download_url(&item.file_url) {
        return Err("下载地址不受支持".to_string());
    }
    if item.id.is_empty() || !item.id.chars().all(|c| c.is_ascii_digit()) {
        return Err("无效的工坊 ID".to_string());
    }
    let (target, existed, _enabled_before) = target_for(library_dir, &item.id);
    std::fs::create_dir_all(library_dir).map_err(|e| format!("创建模组库目录失败: {}", e))?;
    let temp_dir = library_dir.join("temp");
    std::fs::create_dir_all(&temp_dir).map_err(|e| format!("创建临时目录失败: {}", e))?;
    let tmp = temp_dir.join(format!("{}.download.tmp", item.id));
    let size = match steam::download_file(&item.file_url, &tmp, item.size, cancel, progress) {
        Ok(s) => s,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    };
    if let Err(e) = verify_vpk_header(&tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let _ = existed;
    install_temp_file(item, &tmp, &target, size)
}

/// Run `work` for every item with at most `workers` running at the same time; the remaining
/// items wait in a FIFO queue. When `cancel` is set, queued items are skipped and the pool drains
/// (items already running see the same flag and stop on their own).
pub fn run_download_pool<F>(items: Vec<WorkshopItem>, workers: usize, cancel: &std::sync::Arc<AtomicBool>, work: F)
where
    F: Fn(WorkshopItem) + Send + Sync + 'static,
{
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::sync::atomic::Ordering;

    if items.is_empty() {
        return;
    }
    let workers = workers.max(1).min(items.len());
    let queue = Arc::new(Mutex::new(VecDeque::from(items)));
    let work = Arc::new(work);
    let cancel = cancel.clone();
    let mut handles = Vec::with_capacity(workers);
    for _ in 0..workers {
        let queue = queue.clone();
        let work = work.clone();
        let cancel = cancel.clone();
        handles.push(std::thread::spawn(move || loop {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let next = match queue.lock() {
                Ok(mut q) => q.pop_front(),
                Err(_) => None,
            };
            let Some(item) = next else { break };
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            work(item);
        }));
    }
    for h in handles {
        let _ = h.join();
    }
}

/// Move a verified temp VPK to its final location in the library and write `.meta` + preview.
/// Does not touch `addonlist.txt`: that file is rewritten by the push step only.
pub fn install_temp_file(
    item: &WorkshopItem,
    tmp: &Path,
    target: &Path,
    size: u64,
) -> Result<PathBuf, String> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {}", e))?;
    }
    if let Err(e) = std::fs::rename(tmp, target) {
        if let Err(e2) = std::fs::copy(tmp, target) {
            return Err(format!(
                "写入 VPK 失败（文件是否被占用？）: {} / {}",
                e, e2
            ));
        }
        let _ = std::fs::remove_file(tmp);
    }

    let mut m = meta::load_meta(target).unwrap_or_default();
    m.workshop_id = item.id.clone();
    if !item.title.trim().is_empty() {
        m.title = item.title.clone();
    }
    if !item.description.trim().is_empty() {
        m.description = item.description.clone();
    }
    m.preview_url = item.preview_url.clone();
    m.file_url = item.file_url.clone();
    m.time_updated = util::rfc3339_from_unix(item.time_updated);
    m.installed_time_updated = Some(m.time_updated.clone());
    m.downloaded_at = util::now_rfc3339();
    m.unavailable = false;
    meta::save_meta(target, &m)?;

    // Preview image (best effort, capped at 8 MB).
    update::remove_sibling_previews(target);
    if !item.preview_url.trim().is_empty() {
        if let Ok(bytes) = steam::http_get_bytes(&item.preview_url, 8 * 1024 * 1024) {
            let _ = update::save_preview(target, &bytes);
        }
    }

    let _ = size;
    Ok(target.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vpk::build_test_vpk;

    fn remote(id: &str, size: u64) -> RemoteDetail {
        RemoteDetail {
            id: id.to_string(),
            result: 1,
            consumer_app_id: 550,
            title: format!("Item {}", id),
            description: "desc".into(),
            creator: "7656".into(),
            file_size: size,
            filename: "pak01_dir.vpk".into(),
            time_updated: 1_775_011_385,
            file_url: "https://cdn.steamusercontent.com/ugc/1/ABC/".into(),
            preview_url: "https://images.steamusercontent.com/ugc/2/DEF/".into(),
            ..Default::default()
        }
    }

    #[test]
    fn validates_downloadable_items() {
        let index = InstallIndex::default();
        let good = item_from_remote(&remote("3696847335", 8_535_331), "3696847335", true, &index);
        assert!(good.downloadable, "reason={:?}", good.reason);
        assert_eq!(good.filename, "pak01_dir.vpk");
        assert_eq!(good.size, 8_535_331);

        let mut r = remote("1", 10);
        r.consumer_app_id = 730;
        assert!(!item_from_remote(&r, "1", true, &index).downloadable);

        let mut r = remote("2", 10);
        r.banned = true;
        assert!(!item_from_remote(&r, "2", true, &index).downloadable);

        let mut r = remote("3", 10);
        r.result = 9;
        assert!(!item_from_remote(&r, "3", true, &index).downloadable);

        let mut r = remote("4", 10);
        r.filename = "3628109373_preview_x.jpg".into();
        r.file_url = "https://images.steamusercontent.com/ugc/3/JPG/".into();
        let it = item_from_remote(&r, "4", false, &index);
        assert!(!it.downloadable);
        assert!(it.reason.unwrap().contains("没有可下载的 VPK"));

        let mut r = remote("5", 10);
        r.filename = "archive.zip".into();
        assert!(!item_from_remote(&r, "5", false, &index).downloadable);

        let mut r = remote("6", 10);
        r.file_url = "https://evil.example.com/x.vpk".into();
        assert!(!item_from_remote(&r, "6", false, &index).downloadable);

        let mut r = remote("7", 10);
        r.file_url = String::new();
        assert!(!item_from_remote(&r, "7", false, &index).downloadable);
    }

    #[test]
    fn allowed_download_hosts() {
        assert!(is_allowed_download_url("https://cdn.steamusercontent.com/ugc/1/"));
        assert!(is_allowed_download_url("https://images.steamusercontent.com/ugc/1/"));
        assert!(is_allowed_download_url("https://cache1.steamcontent.com/ugc/1/"));
        assert!(!is_allowed_download_url("http://cdn.steamusercontent.com/ugc/1/"));
        assert!(!is_allowed_download_url("https://steamusercontent.com.evil.com/x"));
        assert!(!is_allowed_download_url("https://user@cdn.steamusercontent.com/x"));
        assert!(!is_allowed_download_url("https://cdn.steamusercontent.com@evil.com/x"));
        assert!(!is_allowed_download_url(""));
    }

    #[test]
    fn collection_group_keeps_order_and_marks_missing() {
        let index = InstallIndex::default();
        let mut map = HashMap::new();
        map.insert("3628109373".to_string(), remote("3628109373", 31732));
        map.insert("200".to_string(), remote("200", 518_078));
        let children = vec!["100".to_string(), "200".to_string(), "300".to_string()];
        let g = build_collection_group("3628109373", &children, &map, &index);
        assert_eq!(g.kind, GroupKind::Collection);
        assert_eq!(g.items.len(), 3);
        assert_eq!(g.items[0].id, "100");
        assert!(g.items[0].reason.as_deref().unwrap().contains("未返回"));
        assert!(g.items[1].downloadable);
        assert!(!g.items[1].is_main);
        assert_eq!(g.items[2].id, "300");
        assert_eq!(g.downloadable_count(), 1);
    }

    #[test]
    fn required_items_are_appended_after_main_and_marked() {
        let index = InstallIndex::default();
        let main = remote("1344025444", 17_454_611);
        let mut g = build_item_group("1344025444", Some(&main), &index);
        let refs = vec![
            steam::RequiredRef { id: "1344025444".into(), title: "self".into() },
            steam::RequiredRef { id: "1380516683".into(), title: "The Particles Manifest".into() },
            steam::RequiredRef { id: "999".into(), title: "Missing & Fallback".into() },
        ];
        let rows = vec![remote("1380516683", 1234)];
        append_required_items(&mut g, &refs, &rows, &index);
        assert_eq!(g.items.len(), 3, "self reference should be skipped");
        assert!(g.items[0].is_main && !g.items[0].is_required);
        assert_eq!(g.items[1].id, "1380516683");
        assert!(g.items[1].is_required && !g.items[1].is_main && g.items[1].downloadable);
        assert_eq!(g.items[1].title, remote("1380516683", 1234).title);
        // Missing metadata keeps the page title and is listed as not downloadable.
        assert_eq!(g.items[2].id, "999");
        assert!(g.items[2].is_required && !g.items[2].downloadable);
        assert_eq!(g.items[2].title, "Missing & Fallback");
        assert_eq!(g.downloadable_count(), 2);

        // Appending the same refs again is a no-op.
        append_required_items(&mut g, &refs, &rows, &index);
        assert_eq!(g.items.len(), 3);
    }

    #[test]
    fn install_index_detects_enabled_and_disabled() {
        let root = std::env::temp_dir().join(format!("l4d2mm_wsidx_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let addons = root.join("addons");
        std::fs::create_dir_all(addons.join("disabled")).unwrap();
        std::fs::write(addons.join("3696847335.vpk"), b"x").unwrap();
        std::fs::write(addons.join("12345.vpk"), b"x").unwrap();
        // arbitrary name bound by meta workshop_id
        std::fs::write(addons.join("disabled").join("renamed.vpk"), b"x").unwrap();
        std::fs::write(
            addons.join("disabled").join("renamed.meta"),
            r#"{"workshop_id":"2748125283"}"#,
        )
        .unwrap();
        let index = InstallIndex::build(&addons);
        assert_eq!(index.get("3696847335").unwrap().1, true);
        assert_eq!(index.get("12345").unwrap().1, true);
        assert_eq!(index.get("2748125283").unwrap().1, false);
        assert_eq!(index.get("2748125283").unwrap().0, addons.join("disabled").join("renamed.vpk"));
        assert!(index.get("999999").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn sandbox(tag: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("l4d2mm_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let addons = root.join("addons");
        std::fs::create_dir_all(addons.join("disabled")).unwrap();
        std::fs::write(root.join("addonlist.txt"), "\"AddonList\"\n{\n\t\"local.vpk\"\t\t\"1\"\n}\n").unwrap();
        (root, addons)
    }

    #[test]
    fn install_temp_file_writes_vpk_meta_and_addonlist() {
        let (root, addons) = sandbox("wsinstall");
        let tmp_dir = addons.join("temp");
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let tmp = tmp_dir.join("3696847335.download.tmp");
        let vpk_bytes = build_test_vpk(&[(
            " ",
            "addoninfo",
            "txt",
            b"\"AddonInfo\"{ addontitle \"Halo 5 Magnum\" }",
        )]);
        std::fs::write(&tmp, &vpk_bytes).unwrap();
        verify_vpk_header(&tmp).unwrap();

        let item = WorkshopItem {
            id: "3696847335".into(),
            title: "Halo 5 Magnum".into(),
            filename: "pak01_dir.vpk".into(),
            size: vpk_bytes.len() as u64,
            file_url: "https://cdn.steamusercontent.com/ugc/1/ABC/".into(),
            preview_url: String::new(),
            description: "desc".into(),
            time_updated: 1_775_011_385,
            creator: String::new(),
            is_main: true,
            is_required: false,
            downloadable: true,
            reason: None,
            local: LocalState::None,
        };
        let target = addons.join("3696847335.vpk");
        let out = install_temp_file(&item, &tmp, &target, 0).unwrap();
        assert_eq!(out, target);
        assert_eq!(std::fs::read(&target).unwrap(), vpk_bytes);
        assert!(!tmp.exists());

        let m = meta::load_meta(&target).unwrap();
        assert_eq!(m.workshop_id, "3696847335");
        assert_eq!(m.title, "Halo 5 Magnum");
        assert_eq!(m.file_url, item.file_url);
        assert_eq!(m.time_updated, util::rfc3339_from_unix(1_775_011_385));
        assert_eq!(m.installed_time_updated, Some(m.time_updated.clone()));
        assert!(!m.downloaded_at.is_empty());

        // Installing into the library must not touch addonlist.txt (push owns that file).
        let list = AddonList::load(&model::addonlist_path(&addons));
        assert_eq!(list.get("3696847335.vpk"), None);
        assert_eq!(list.get("local.vpk"), Some(true));

        // scan sees it as an enabled workshop addon with the meta title
        let mut found = None;
        model::scan_addons(&addons, |ev| {
            if let model::ScanEvent::Addon(a) = ev {
                if a.key == "3696847335.vpk" {
                    found = Some(*a);
                }
            }
        });
        let a = found.unwrap();
        assert!(a.enabled);
        assert_eq!(a.workshop_id.as_deref(), Some("3696847335"));
        assert_eq!(a.title, "Halo 5 Magnum");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn replacing_existing_library_copy_keeps_meta_and_does_not_duplicate() {
        let (root, addons) = sandbox("wsreplace");
        let existing = addons.join("3696847335.vpk");
        std::fs::write(&existing, b"old").unwrap();
        std::fs::write(
            addons.join("3696847335.meta"),
            r#"{"workshop_id":"3696847335","lytvpk_manual":{"title":true}}"#,
        )
        .unwrap();
        // Library state says this addon is disabled; replacing the file must keep that state
        // (the state file is untouched by the installer).
        let mut st = crate::library::LibraryState::default();
        st.set_enabled("3696847335.vpk", false);
        crate::library::save(&addons, &st).unwrap();

        let (target, existed, _) = target_for(&addons, "3696847335");
        assert_eq!(target, existing);
        assert!(existed);

        let tmp = addons.join("temp").join("3696847335.download.tmp");
        std::fs::create_dir_all(tmp.parent().unwrap()).unwrap();
        let vpk_bytes = build_test_vpk(&[(" ", "addoninfo", "txt", b"\"AddonInfo\"{ addontitle \"T\" }")]);
        std::fs::write(&tmp, &vpk_bytes).unwrap();
        let item = WorkshopItem {
            id: "3696847335".into(),
            title: "New Title".into(),
            filename: "pak01_dir.vpk".into(),
            size: 0,
            file_url: "https://cdn.steamusercontent.com/ugc/1/ABC/".into(),
            preview_url: String::new(),
            description: String::new(),
            time_updated: 1_775_011_385,
            creator: String::new(),
            is_main: true,
            is_required: false,
            downloadable: true,
            reason: None,
            local: LocalState::Disabled,
        };
        let out = install_temp_file(&item, &tmp, &target, 0).unwrap();
        assert_eq!(out, existing);
        assert!(!addons.join("disabled").join("3696847335.vpk").exists());
        assert_eq!(std::fs::read(&existing).unwrap(), vpk_bytes);
        let m = meta::load_meta(&existing).unwrap();
        assert_eq!(m.title, "New Title");
        assert!(m.extra.contains_key("lytvpk_manual"));
        // Index built from the library state still reports the addon as disabled.
        let index = InstallIndex::build_with_state(&addons, &crate::library::load(&addons));
        assert_eq!(index.get("3696847335").unwrap().1, false);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_non_vpk_download() {
        let (root, addons) = sandbox("wsbad");
        let bad = addons.join("temp").join("x.download.tmp");
        std::fs::create_dir_all(bad.parent().unwrap()).unwrap();
        std::fs::write(&bad, b"<html>not a vpk</html>").unwrap();
        let err = verify_vpk_header(&bad).unwrap_err();
        assert!(err.contains("VPK"));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn dummy_item(id: &str) -> WorkshopItem {
        WorkshopItem {
            id: id.to_string(),
            title: format!("Item {}", id),
            filename: "pak01_dir.vpk".into(),
            size: 1,
            file_url: String::new(),
            preview_url: String::new(),
            description: String::new(),
            time_updated: 0,
            creator: String::new(),
            is_main: true,
            is_required: false,
            downloadable: true,
            reason: None,
            local: LocalState::None,
        }
    }

    #[test]
    fn download_pool_runs_up_to_limit_concurrently_and_queues_the_rest() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        let items: Vec<WorkshopItem> = (0..7).map(|i| dummy_item(&i.to_string())).collect();
        let cancel = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(Mutex::new(Vec::<String>::new()));
        let (a, p, d) = (active.clone(), peak.clone(), done.clone());
        run_download_pool(items, 3, &cancel, move |it| {
            let now = a.fetch_add(1, Ordering::SeqCst) + 1;
            p.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(40));
            d.lock().unwrap().push(it.id.clone());
            a.fetch_sub(1, Ordering::SeqCst);
        });
        assert_eq!(peak.load(Ordering::SeqCst), 3, "at most 3 items in flight, and they overlap");
        let mut ids = done.lock().unwrap().clone();
        ids.sort();
        assert_eq!(ids, vec!["0", "1", "2", "3", "4", "5", "6"]);

        // Cancellation stops the queue: with one worker, the second item is never started.
        let items: Vec<WorkshopItem> = (0..6).map(|i| dummy_item(&format!("c{}", i))).collect();
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(Mutex::new(Vec::<String>::new()));
        let (d, c) = (done.clone(), cancel.clone());
        run_download_pool(items, 1, &cancel, move |it| {
            d.lock().unwrap().push(it.id.clone());
            c.store(true, Ordering::SeqCst);
        });
        assert_eq!(done.lock().unwrap().len(), 1);

        // Fewer items than workers is fine.
        let items: Vec<WorkshopItem> = vec![dummy_item("only")];
        let cancel = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(AtomicUsize::new(0));
        let s = seen.clone();
        run_download_pool(items, 8, &cancel, move |_| {
            s.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(seen.load(Ordering::SeqCst), 1);
    }
}
