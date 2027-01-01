//! Mod library state (`.l4d2mm.json` inside the library folder) and "push":
//! enabled library addons are exposed to the game as links in `left4dead2/addons`
//! plus managed entries in `addonlist.txt`, so VPKs never have to live in `addons`.
//!
//! Link creation tries, in order: symbolic link → hard link → file copy. The last two
//! work without Developer Mode / administrator rights.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::addonlist::AddonList;
use crate::util;

pub const STATE_FILE: &str = ".l4d2mm.json";
pub const LINK_PREFIX: &str = "l4d2mm_link_";

fn default_version() -> u32 {
    1
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AddonState {
    #[serde(default)]
    pub enabled: bool,
}

/// Record of the last successful push, used to tell whether the game folder is in sync
/// and how the files were placed (symlink / hard link / copy).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PushRecord {
    #[serde(default)]
    pub game_dir: String,
    #[serde(default)]
    pub signature: String,
    #[serde(default)]
    pub links: Vec<String>,
    /// Pushed link file name -> library addon key, so the UI can tell which mods are
    /// currently exposed in the game folder even after the enabled set changed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub link_map: BTreeMap<String, String>,
    #[serde(default)]
    pub linked: usize,
    #[serde(default)]
    pub hardlinked: usize,
    #[serde(default)]
    pub copied: usize,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryState {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub addons: BTreeMap<String, AddonState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_push: Option<PushRecord>,
    /// Set when the user explicitly removed the push; auto-push stays off (even across
    /// restarts) until the next explicit push or until auto-push is re-enabled.
    #[serde(default, skip_serializing_if = "is_false")]
    pub push_paused: bool,
}

impl Default for LibraryState {
    fn default() -> Self {
        LibraryState {
            version: default_version(),
            addons: BTreeMap::new(),
            last_push: None,
            push_paused: false,
        }
    }
}

impl LibraryState {
    pub fn is_enabled(&self, key: &str) -> bool {
        self.addons.get(key).map(|a| a.enabled).unwrap_or(false)
    }

    pub fn set_enabled(&mut self, key: &str, enabled: bool) {
        let slot = self.addons.entry(key.to_string()).or_default();
        slot.enabled = enabled;
    }

    /// Drop state for addons whose files are gone from the library.
    pub fn retain_existing(&mut self, library_dir: &Path) {
        self.addons.retain(|k, _| library_dir.join(k).is_file());
    }
}

pub fn state_path(library_dir: &Path) -> PathBuf {
    library_dir.join(STATE_FILE)
}

pub fn load(library_dir: &Path) -> LibraryState {
    std::fs::read_to_string(state_path(library_dir))
        .ok()
        .and_then(|s| serde_json::from_str::<LibraryState>(s.trim_start_matches('\u{feff}')).ok())
        .unwrap_or_default()
}

pub fn save(library_dir: &Path, state: &LibraryState) -> Result<(), String> {
    let text = serde_json::to_string_pretty(state).map_err(|e| format!("序列化模组库状态失败: {}", e))?;
    util::write_text_atomic(&state_path(library_dir), &format!("{}\n", text))
        .map_err(|e| format!("写入模组库状态失败: {}", e))
}

/// File names this tool manages inside the game's `addons` folder.
pub fn is_managed_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with(LINK_PREFIX) && lower.ends_with(".vpk")
}

/// Enabled library addons whose VPK file exists, sorted by key.
pub fn enabled_existing(library_dir: &Path, state: &LibraryState) -> Vec<String> {
    state
        .addons
        .iter()
        .filter(|(k, v)| v.enabled && !is_managed_name(k) && library_dir.join(k).is_file())
        .map(|(k, _)| k.clone())
        .collect()
}

fn fnv_mix(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= *b as u64;
        *h = h.wrapping_mul(0x100000001b3);
    }
}

/// Fingerprint of "which addons are enabled, with which file versions".
/// Any toggle, import, delete or in-place update changes it.
pub fn plan_signature(library_dir: &Path, state: &LibraryState) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for key in enabled_existing(library_dir, state) {
        let path = library_dir.join(&key);
        let (size, mtime) = std::fs::metadata(&path)
            .map(|m| {
                let t = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                (m.len(), t)
            })
            .unwrap_or((0, 0));
        fnv_mix(&mut h, key.as_bytes());
        fnv_mix(&mut h, &size.to_le_bytes());
        fnv_mix(&mut h, &mtime.to_le_bytes());
    }
    format!("{:016x}", h)
}

fn same_dir_text(a: &str, b: &Path) -> bool {
    let normalize = |p: &Path| -> String {
        let s = p.to_string_lossy().replace('/', "\\");
        s.trim_end_matches('\\').to_ascii_lowercase()
    };
    let Ok(ca) = std::fs::canonicalize(a) else {
        return normalize(Path::new(a)) == normalize(b);
    };
    let cb = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

/// Whether the game `addons` folder currently matches what the library wants.
pub fn in_sync(library_dir: &Path, game_addons_dir: &Path, state: &LibraryState) -> bool {
    let Some(rec) = &state.last_push else {
        // Never pushed: in sync only when there is nothing to expose and nothing of ours is left.
        return enabled_existing(library_dir, state).is_empty() && list_managed(game_addons_dir).is_empty();
    };
    if !same_dir_text(&rec.game_dir, game_addons_dir) {
        return false;
    }
    if rec.signature != plan_signature(library_dir, state) {
        return false;
    }
    let Ok(list) = AddonList::load_checked(&crate::model::addonlist_path(game_addons_dir)) else {
        return false;
    };
    rec.links
        .iter()
        .all(|name| game_addons_dir.join(name).is_file() && list.get(name) == Some(true))
}

/// Which library addons are currently exposed in the game `addons` folder:
/// key -> managed link file name. Only links that still exist and are enabled in
/// `addonlist.txt` count; links removed outside this tool drop out.
pub fn pushed_keys(
    library_dir: &Path,
    game_addons_dir: &Path,
    state: &LibraryState,
) -> BTreeMap<String, String> {
    let Some(rec) = &state.last_push else {
        return BTreeMap::new();
    };
    if !same_dir_text(&rec.game_dir, game_addons_dir) {
        return BTreeMap::new();
    }
    let Ok(list) = AddonList::load_checked(&crate::model::addonlist_path(game_addons_dir)) else {
        return BTreeMap::new();
    };
    let mut link_to_key: BTreeMap<String, String> = BTreeMap::new();
    if !rec.link_map.is_empty() {
        for (link, key) in &rec.link_map {
            link_to_key.insert(link.clone(), key.clone());
        }
    } else if rec.signature == plan_signature(library_dir, state) {
        // Records written before `link_map` existed: links were created in
        // `enabled_existing` order, so the two lists still line up.
        for (link, key) in rec.links.iter().zip(enabled_existing(library_dir, state)) {
            link_to_key.insert(link.clone(), key);
        }
    } else {
        // Legacy record whose enabled set changed since the push: only symbolic links
        // can still be traced back to their library file.
        for link in &rec.links {
            if let Some(key) = symlink_target_key(library_dir, &game_addons_dir.join(link)) {
                link_to_key.insert(link.clone(), key);
            }
        }
    }
    let mut out = BTreeMap::new();
    for (link, key) in link_to_key {
        if !game_addons_dir.join(&link).is_file() || list.get(&link) != Some(true) {
            continue;
        }
        // A key is only reported while its library file still exists (stale record).
        if library_dir.join(&key).is_file() {
            out.insert(key, link);
        }
    }
    out
}

/// Resolve a symbolic link inside the game `addons` folder back to a library file name.
fn symlink_target_key(library_dir: &Path, link_path: &Path) -> Option<String> {
    let target = std::fs::read_link(link_path).ok()?;
    let target = if target.is_absolute() {
        target
    } else {
        link_path.parent()?.join(target)
    };
    let canon = std::fs::canonicalize(&target).ok()?;
    let lib = std::fs::canonicalize(library_dir).unwrap_or_else(|_| library_dir.to_path_buf());
    let rel = canon.strip_prefix(&lib).ok()?;
    if rel.components().count() != 1 {
        return None;
    }
    let name = rel.file_name()?.to_string_lossy().into_owned();
    if library_dir.join(&name).is_file() {
        Some(name)
    } else {
        None
    }
}

/// Managed entries currently present in the game `addons` folder.
pub fn list_managed(game_addons_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(game_addons_dir) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            if is_managed_name(&name) {
                out.push(name);
            }
        }
    }
    out.sort();
    out
}

/// Non-managed `.vpk` files sitting directly in the game `addons` folder.
pub fn count_unmanaged_vpk(game_addons_dir: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(game_addons_dir) else { return 0 };
    rd.flatten()
        .filter(|ent| {
            let name = ent.file_name().to_string_lossy().into_owned();
            let is_vpk = Path::new(&name)
                .extension()
                .map(|e| e.eq_ignore_ascii_case("vpk"))
                .unwrap_or(false);
            is_vpk && !is_managed_name(&name) && ent.path().is_file()
        })
        .count()
}

#[derive(Debug, Clone, Default)]
pub struct PushOutcome {
    /// Links created as symbolic links.
    pub linked: usize,
    /// Links created as hard links (no symlink privilege required).
    pub hardlinked: usize,
    /// Addons that had to be copied because neither link type worked.
    pub copied: usize,
    pub removed: usize,
    pub failed: Vec<String>,
    pub total_size: u64,
}

impl PushOutcome {
    pub fn exposed(&self) -> usize {
        self.linked + self.hardlinked + self.copied
    }
}

fn absolute_join(dir: &Path, name: &str) -> PathBuf {
    if dir.is_absolute() {
        dir.join(name)
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(dir).join(name))
            .unwrap_or_else(|_| dir.join(name))
    }
}

fn remove_managed(game_addons_dir: &Path) -> usize {
    let mut removed = 0usize;
    for name in list_managed(game_addons_dir) {
        let path = game_addons_dir.join(&name);
        let is_dir = std::fs::symlink_metadata(&path).map(|m| m.is_dir()).unwrap_or(false);
        if is_dir {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn drop_managed_entries(list: &mut AddonList) {
    list.entries.retain(|(k, _)| !is_managed_name(k));
}

#[cfg(windows)]
fn try_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

#[cfg(not(windows))]
fn try_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

/// Expose every enabled library addon in the game's `addons` folder and rewrite the
/// managed part of `addonlist.txt`. Unmanaged files and addonlist entries are preserved.
pub fn push(library_dir: &Path, game_addons_dir: &Path, state: &mut LibraryState) -> Result<PushOutcome, String> {
    std::fs::create_dir_all(game_addons_dir).map_err(|e| format!("创建 addons 目录失败: {}", e))?;
    // Validate addonlist.txt before touching any existing link: a corrupted file aborts the push.
    let list_path = crate::model::addonlist_path(game_addons_dir);
    let mut list = AddonList::load_checked(&list_path)?;
    drop_managed_entries(&mut list);

    let mut outcome = PushOutcome::default();
    outcome.removed = remove_managed(game_addons_dir);

    // Names already taken by files we do not manage.
    let mut reserved: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Ok(rd) = std::fs::read_dir(game_addons_dir) {
        for ent in rd.flatten() {
            reserved.insert(ent.file_name().to_string_lossy().to_ascii_lowercase());
        }
    }

    let mut links: Vec<String> = Vec::new();
    let mut link_map: BTreeMap<String, String> = BTreeMap::new();
    let mut next_id: usize = 1;
    for key in enabled_existing(library_dir, state) {
        let target = absolute_join(library_dir, &key);
        let link_name = loop {
            let cand = format!("{}{:x}.vpk", LINK_PREFIX, next_id);
            next_id += 1;
            if reserved.insert(cand.to_ascii_lowercase()) {
                break cand;
            }
        };
        let link_path = game_addons_dir.join(&link_name);

        let mut last_err: Option<String> = None;
        let mut mode: Option<u8> = None; // 1 symlink, 2 hard link, 3 copy
        match try_symlink(&target, &link_path) {
            Ok(()) => mode = Some(1),
            Err(e) => last_err = Some(e.to_string()),
        }
        if mode.is_none() {
            match std::fs::hard_link(&target, &link_path) {
                Ok(()) => mode = Some(2),
                Err(e) => last_err = Some(e.to_string()),
            }
        }
        if mode.is_none() {
            match std::fs::copy(&target, &link_path) {
                Ok(_) => mode = Some(3),
                Err(e) => last_err = Some(e.to_string()),
            }
        }
        match mode {
            Some(1) => outcome.linked += 1,
            Some(2) => outcome.hardlinked += 1,
            Some(3) => outcome.copied += 1,
            _ => {
                let _ = std::fs::remove_file(&link_path);
                outcome
                    .failed
                    .push(format!("{}: {}", key, last_err.unwrap_or_else(|| "创建链接失败".to_string())));
                continue;
            }
        }
        outcome.total_size += std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
        list.set(&link_name, true);
        link_map.insert(link_name.clone(), key);
        links.push(link_name);
    }

    list.save(&list_path)?;
    state.last_push = Some(PushRecord {
        game_dir: game_addons_dir.to_string_lossy().into_owned(),
        signature: plan_signature(library_dir, state),
        links,
        link_map,
        linked: outcome.linked,
        hardlinked: outcome.hardlinked,
        copied: outcome.copied,
    });
    save(library_dir, state)?;
    Ok(outcome)
}

/// Remove every file and addonlist entry this tool manages from the game `addons` folder.
pub fn unpush(game_addons_dir: &Path) -> Result<usize, String> {
    let list_path = crate::model::addonlist_path(game_addons_dir);
    let mut list = AddonList::load_checked(&list_path)?;
    let removed = remove_managed(game_addons_dir);
    let before = list.entries.len();
    drop_managed_entries(&mut list);
    if list.entries.len() != before || list_path.exists() {
        list.save(&list_path)?;
    }
    Ok(removed)
}

#[derive(Debug, Clone, Default)]
pub struct MigrateOutcome {
    pub moved: usize,
    pub skipped: usize,
    pub failed: Vec<String>,
}

/// Move loose `.vpk` files (plus `.meta` and preview images) from the game `addons` folder
/// into the library and enable them there. Existing library files with the same name win.
pub fn migrate_from_game(
    game_addons_dir: &Path,
    library_dir: &Path,
    state: &mut LibraryState,
) -> Result<MigrateOutcome, String> {
    std::fs::create_dir_all(library_dir).map_err(|e| format!("创建模组库目录失败: {}", e))?;
    let mut outcome = MigrateOutcome::default();
    let Ok(rd) = std::fs::read_dir(game_addons_dir) else { return Ok(outcome) };
    let list_path = crate::model::addonlist_path(game_addons_dir);
    let mut list = AddonList::load_checked(&list_path)?;
    let mut list_changed = false;

    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|ent| {
            let name = ent.file_name().to_string_lossy().into_owned();
            let is_vpk = Path::new(&name)
                .extension()
                .map(|e| e.eq_ignore_ascii_case("vpk"))
                .unwrap_or(false);
            (is_vpk && !is_managed_name(&name) && ent.path().is_file()).then_some(name)
        })
        .collect();
    names.sort();

    for name in names {
        let src = game_addons_dir.join(&name);
        let dst = library_dir.join(&name);
        if dst.exists() {
            outcome.skipped += 1;
            continue;
        }
        let companions = crate::model::companion_files(&src);
        let mut ok = true;
        for comp in companions {
            let Some(fname) = comp.file_name() else { continue };
            let c_dst = library_dir.join(fname);
            if c_dst.exists() {
                continue;
            }
            if let Err(e) = util::move_file(&comp, &c_dst) {
                outcome.failed.push(format!("{}: {}", comp.display(), e));
                ok = false;
                break;
            }
        }
        if !ok {
            continue;
        }
        state.set_enabled(&name, true);
        if list.remove(&name) {
            list_changed = true;
        }
        outcome.moved += 1;
    }

    if list_changed {
        list.save(&list_path)?;
    }
    save(library_dir, state)?;
    Ok(outcome)
}

/// Contents of a library folder: number of mods and total size, used before asking whether
/// to migrate a library to a new folder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DirStats {
    /// Top-level `.vpk` files.
    pub vpks: usize,
    /// All files (state file, previews, `temp/` downloads, ...).
    pub files: usize,
    pub bytes: u64,
}

pub fn dir_stats(dir: &Path) -> DirStats {
    let mut st = DirStats::default();
    let Ok(rd) = std::fs::read_dir(dir) else { return st };
    for ent in rd.flatten() {
        let Ok(ft) = ent.file_type() else { continue };
        if ft.is_dir() {
            count_files(&ent.path(), &mut st);
        } else {
            if ent
                .file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .ends_with(".vpk")
            {
                st.vpks += 1;
            }
            st.files += 1;
            st.bytes += ent.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
    st
}

fn count_files(dir: &Path, st: &mut DirStats) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for ent in rd.flatten() {
        let Ok(ft) = ent.file_type() else { continue };
        if ft.is_dir() {
            count_files(&ent.path(), st);
        } else {
            st.files += 1;
            st.bytes += ent.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct MoveOutcome {
    pub moved: usize,
    /// Files left behind because the destination already has a file with the same name.
    pub skipped: usize,
    pub skipped_names: Vec<String>,
    pub bytes: u64,
}

fn collect_rel_files(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(root.join(rel)) else { return };
    for ent in rd.flatten() {
        let child = rel.join(ent.file_name());
        let Ok(ft) = ent.file_type() else { continue };
        if ft.is_dir() {
            collect_rel_files(root, &child, out);
        } else {
            out.push(child);
        }
    }
}

fn prune_empty_dirs(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for ent in rd.flatten() {
        let p = ent.path();
        if ent.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            prune_empty_dirs(&p);
            let _ = std::fs::remove_dir(&p);
        }
    }
}

/// Move the whole library folder `from` into `to` (created when missing). Files that already
/// exist at `to` under the same relative path are kept and reported as skipped; everything
/// else is moved and empty folders are pruned. If any move fails, files already moved are put
/// back so the old library stays intact, and an error is returned.
pub fn move_library(from: &Path, to: &Path) -> Result<MoveOutcome, String> {
    std::fs::create_dir_all(to).map_err(|e| format!("无法创建新模组库目录: {}", e))?;
    let from = std::fs::canonicalize(from).map_err(|e| format!("无法访问当前模组库目录: {}", e))?;
    let to = std::fs::canonicalize(to).map_err(|e| format!("无法访问新模组库目录: {}", e))?;
    if from == to {
        return Ok(MoveOutcome::default());
    }
    if to.starts_with(&from) {
        return Err("不能把模组库迁移到它自己的子文件夹".to_string());
    }

    let mut rels: Vec<PathBuf> = Vec::new();
    collect_rel_files(&from, Path::new(""), &mut rels);
    rels.sort();

    let mut plan: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
    let mut outcome = MoveOutcome::default();
    for rel in rels {
        let src = from.join(&rel);
        let dst = to.join(&rel);
        if dst.exists() {
            outcome.skipped += 1;
            outcome.skipped_names.push(rel.to_string_lossy().into_owned());
            continue;
        }
        let size = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
        plan.push((src, dst, size));
    }

    let mut done: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
    for (src, dst, size) in &plan {
        let moved = (|| -> Result<(), String> {
            if dst.exists() {
                return Err(format!("目标文件已存在: {}", dst.display()));
            }
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("创建目录失败 ({}): {}", parent.display(), e))?;
            }
            util::move_file(src, dst)
        })();
        if let Err(e) = moved {
            for (s, d, _) in done.iter().rev() {
                let _ = util::move_file(d, s);
            }
            return Err(e);
        }
        done.push((src.clone(), dst.clone(), *size));
    }

    outcome.moved = done.len();
    outcome.bytes = done.iter().map(|(_, _, s)| *s).sum();
    prune_empty_dirs(&from);
    let _ = std::fs::remove_dir(&from);
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vpk::build_test_vpk;

    fn sandbox(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("l4d2mm_lib_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let library = root.join("library");
        let game = root.join("left4dead2").join("addons");
        std::fs::create_dir_all(&library).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        (root, library, game)
    }

    fn write_vpk(library: &Path, name: &str, title: &str) -> PathBuf {
        let info = format!("\"AddonInfo\" {{ addontitle \"{}\" }}", title);
        let path = library.join(name);
        std::fs::write(
            &path,
            build_test_vpk(&[(" ", "addoninfo", "txt", info.as_bytes()), ("materials/a", "b", "vmt", b"x")]),
        )
        .unwrap();
        path
    }

    #[test]
    fn state_roundtrip_and_enabled_defaults_to_false() {
        let (root, library, _game) = sandbox("state");
        write_vpk(&library, "a.vpk", "A");
        let mut st = LibraryState::default();
        assert!(!st.is_enabled("a.vpk"));
        st.set_enabled("a.vpk", true);
        save(&library, &st).unwrap();
        let back = load(&library);
        assert!(back.is_enabled("a.vpk"));
        assert!(!back.is_enabled("b.vpk"));
        // Missing / corrupt state file falls back to defaults instead of failing.
        std::fs::write(state_path(&library), b"{not json").unwrap();
        assert!(load(&library).addons.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_state_without_pause_flag_or_link_kinds_loads_as_defaults() {
        let (root, library, _game) = sandbox("legacy");
        std::fs::write(
            state_path(&library),
            r#"{"version":1,"addons":{"a.vpk":{"enabled":true}},"last_push":{"game_dir":"X:/addons","signature":"abc","links":["l4d2mm_link_1.vpk"],"copied":0}}"#,
        )
        .unwrap();
        let st = load(&library);
        assert!(st.is_enabled("a.vpk"));
        assert!(!st.push_paused);
        let rec = st.last_push.clone().unwrap();
        assert_eq!((rec.linked, rec.hardlinked, rec.copied), (0, 0, 0));

        let mut st2 = st.clone();
        st2.push_paused = true;
        save(&library, &st2).unwrap();
        assert!(load(&library).push_paused);
        // The flag is omitted from the file while false.
        st2.push_paused = false;
        save(&library, &st2).unwrap();
        assert!(!std::fs::read_to_string(state_path(&library))
            .unwrap()
            .contains("push_paused"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn push_links_enabled_addons_and_preserves_unmanaged_entries() {
        let (root, library, game) = sandbox("push");
        let a = write_vpk(&library, "111.vpk", "One");
        let b = write_vpk(&library, "222.vpk", "Two");
        // A disabled addon must not be exposed.
        write_vpk(&library, "333.vpk", "Three");
        // Unmanaged file + addonlist entry in the game folder must survive.
        std::fs::write(game.join("workshop_mod.vpk"), b"user").unwrap();
        std::fs::write(
            crate::model::addonlist_path(&game),
            "\"AddonList\"\n{\n\t\"workshop\\2778745349.vpk\"\t\t\"1\"\n\t\"l4d2mm_link_9.vpk\"\t\t\"1\"\n}\n",
        )
        .unwrap();

        let mut st = LibraryState::default();
        st.set_enabled("111.vpk", true);
        st.set_enabled("222.vpk", true);
        let out = push(&library, &game, &mut st).unwrap();
        assert_eq!(out.exposed(), 2, "{:?}", out);
        assert!(out.failed.is_empty());

        let names = list_managed(&game);
        assert_eq!(names, vec!["l4d2mm_link_1.vpk".to_string(), "l4d2mm_link_2.vpk".to_string()]);
        let mut targets: Vec<String> = names
            .iter()
            .map(|n| {
                let p = game.join(n);
                match std::fs::read_link(&p) {
                    Ok(t) => t.display().to_string(),
                    Err(_) => format!("hardlink:{}", std::fs::read(&p).unwrap().len()),
                }
            })
            .collect();
        targets.sort();
        assert!(targets.iter().any(|t| t.ends_with("111.vpk") || t.starts_with("hardlink:")));
        for p in [&a, &b] {
            assert!(p.is_file());
        }
        assert!(game.join("workshop_mod.vpk").is_file());

        let list = AddonList::load(&crate::model::addonlist_path(&game));
        assert_eq!(list.get("workshop\\2778745349.vpk"), Some(true));
        assert_eq!(list.get("l4d2mm_link_1.vpk"), Some(true));
        assert_eq!(list.get("l4d2mm_link_2.vpk"), Some(true));
        // Stale managed entry from before the push is gone.
        assert_eq!(list.get("l4d2mm_link_9.vpk"), None);
        let rec = st.last_push.clone().unwrap();
        assert_eq!(
            (rec.linked, rec.hardlinked, rec.copied),
            (out.linked, out.hardlinked, out.copied)
        );
        assert_eq!(rec.links.len(), 2);
        assert!(in_sync(&library, &game, &st));

        // Disabling one addon + pushing removes its link and keeps the other.
        st.set_enabled("222.vpk", false);
        assert!(!in_sync(&library, &game, &st));
        let out2 = push(&library, &game, &mut st).unwrap();
        assert_eq!(out2.exposed(), 1);
        assert_eq!(out2.removed, 2);
        assert_eq!(list_managed(&game), vec!["l4d2mm_link_1.vpk".to_string()]);
        let list2 = AddonList::load(&crate::model::addonlist_path(&game));
        assert_eq!(list2.get("l4d2mm_link_1.vpk"), Some(true));
        assert_eq!(list2.get("l4d2mm_link_2.vpk"), None);
        assert_eq!(list2.get("workshop\\2778745349.vpk"), Some(true));
        assert!(in_sync(&library, &game, &st));

        // External tampering (link deleted) is detected as out of sync.
        std::fs::remove_file(game.join("l4d2mm_link_1.vpk")).unwrap();
        assert!(!in_sync(&library, &game, &st));

        // Unpush removes every managed file / entry, leaving unmanaged ones alone.
        let removed = unpush(&game).unwrap();
        assert_eq!(removed, 0); // the only link was already deleted above
        let list3 = AddonList::load(&crate::model::addonlist_path(&game));
        assert_eq!(list3.get("l4d2mm_link_1.vpk"), None);
        assert_eq!(list3.get("workshop\\2778745349.vpk"), Some(true));
        assert!(game.join("workshop_mod.vpk").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pushed_keys_tracks_exposed_addons() {
        let (root, library, game) = sandbox("pushed_keys");
        write_vpk(&library, "111.vpk", "One");
        write_vpk(&library, "222.vpk", "Two");
        let mut st = LibraryState::default();
        st.set_enabled("111.vpk", true);
        st.set_enabled("222.vpk", true);
        push(&library, &game, &mut st).unwrap();
        let pushed = pushed_keys(&library, &game, &st);
        assert_eq!(pushed.len(), 2);
        assert_eq!(pushed.get("111.vpk").map(String::as_str), Some("l4d2mm_link_1.vpk"));
        assert_eq!(pushed.get("222.vpk").map(String::as_str), Some("l4d2mm_link_2.vpk"));

        // Toggling without pushing: the game folder still exposes the old set, and the
        // saved link map keeps the per-mod state accurate.
        st.set_enabled("111.vpk", false);
        let still = pushed_keys(&library, &game, &st);
        assert_eq!(still.len(), 2);
        assert!(still.contains_key("111.vpk"));

        // Legacy record (no link_map) with an unchanged signature is inferred from order.
        let mut legacy = st.clone();
        push(&library, &game, &mut legacy).unwrap();
        if let Some(rec) = legacy.last_push.as_mut() {
            rec.link_map.clear();
        }
        let legacy_pushed = pushed_keys(&library, &game, &legacy);
        assert_eq!(legacy_pushed.len(), 1);
        assert_eq!(legacy_pushed.get("222.vpk").map(String::as_str), Some("l4d2mm_link_1.vpk"));

        // A record for another game folder is ignored.
        let other = root.join("other_addons");
        std::fs::create_dir_all(&other).unwrap();
        assert!(pushed_keys(&library, &other, &legacy).is_empty());

        // Disabled in addonlist.txt counts as not pushed.
        let list_path = crate::model::addonlist_path(&game);
        let mut list = AddonList::load(&list_path);
        list.set("l4d2mm_link_1.vpk", false);
        list.save(&list_path).unwrap();
        assert!(pushed_keys(&library, &game, &legacy).is_empty());

        // Removing a link externally drops the mod from the pushed set.
        std::fs::remove_file(game.join("l4d2mm_link_1.vpk")).unwrap();
        assert!(pushed_keys(&library, &game, &legacy).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn push_with_no_enabled_addons_cleans_previous_links() {
        let (root, library, game) = sandbox("empty");
        write_vpk(&library, "111.vpk", "One");
        let mut st = LibraryState::default();
        st.set_enabled("111.vpk", true);
        push(&library, &game, &mut st).unwrap();
        assert_eq!(list_managed(&game).len(), 1);

        st.set_enabled("111.vpk", false);
        let out = push(&library, &game, &mut st).unwrap();
        assert_eq!(out.exposed(), 0);
        assert!(list_managed(&game).is_empty());
        let list = AddonList::load(&crate::model::addonlist_path(&game));
        assert!(list.entries.is_empty());
        assert!(in_sync(&library, &game, &st));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn push_skips_missing_files_and_reuses_stale_managed_names() {
        let (root, library, game) = sandbox("collide");
        write_vpk(&library, "111.vpk", "One");
        // Whatever sits under a managed name from an earlier run is ours and gets replaced.
        std::fs::write(game.join("l4d2mm_link_1.vpk"), b"stale").unwrap();
        let mut st = LibraryState::default();
        st.set_enabled("111.vpk", true);
        st.set_enabled("gone.vpk", true);
        let out = push(&library, &game, &mut st).unwrap();
        assert_eq!(out.exposed(), 1);
        assert_eq!(out.removed, 1);
        assert_eq!(list_managed(&game), vec!["l4d2mm_link_1.vpk".to_string()]);
        assert!(game.join("l4d2mm_link_1.vpk").is_file());
        // Enabled but missing files are simply not exposed; they are not failures.
        assert!(out.failed.is_empty());
        assert!(in_sync(&library, &game, &st));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupted_addonlist_aborts_push_without_touching_links() {
        let (root, library, game) = sandbox("corrupt");
        write_vpk(&library, "111.vpk", "One");
        let mut st = LibraryState::default();
        st.set_enabled("111.vpk", true);
        // First push succeeds and creates a link.
        push(&library, &game, &mut st).unwrap();
        let before_links = list_managed(&game);
        assert_eq!(before_links.len(), 1);
        // Somebody corrupts addonlist.txt: the next push must fail and leave everything intact.
        std::fs::write(crate::model::addonlist_path(&game), b"<<<not an addonlist>>>").unwrap();
        let err = push(&library, &game, &mut st).unwrap_err();
        assert!(err.contains("addonlist.txt"), "{}", err);
        assert_eq!(list_managed(&game), before_links);
        assert_eq!(
            std::fs::read_to_string(crate::model::addonlist_path(&game)).unwrap(),
            "<<<not an addonlist>>>"
        );
        assert!(unpush(&game).is_err());
        assert_eq!(list_managed(&game), before_links);
        assert!(!in_sync(&library, &game, &st));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn migrate_moves_loose_vpks_with_companions_and_enables_them() {
        let (root, library, game) = sandbox("migrate");
        std::fs::write(game.join("123456.vpk"), build_test_vpk(&[(" ", "addoninfo", "txt", b"\"AddonInfo\"{ addontitle \"W\" }")])).unwrap();
        std::fs::write(game.join("123456.meta"), r#"{"workshop_id":"123456"}"#).unwrap();
        std::fs::write(game.join("123456.jpg"), b"img").unwrap();
        std::fs::write(
            crate::model::addonlist_path(&game),
            "\"AddonList\"\n{\n\t\"123456.vpk\"\t\t\"1\"\n\t\"other.vpk\"\t\t\"0\"\n}\n",
        )
        .unwrap();

        let mut st = LibraryState::default();
        let out = migrate_from_game(&game, &library, &mut st).unwrap();
        assert_eq!(out.moved, 1);
        assert!(out.failed.is_empty(), "{:?}", out.failed);
        assert!(library.join("123456.vpk").is_file());
        assert!(library.join("123456.meta").is_file());
        assert!(library.join("123456.jpg").is_file());
        assert!(!game.join("123456.vpk").exists());
        assert!(st.is_enabled("123456.vpk"));
        let list = AddonList::load(&crate::model::addonlist_path(&game));
        assert_eq!(list.get("123456.vpk"), None);
        assert_eq!(list.get("other.vpk"), Some(false));

        // Pushing afterwards exposes it again through a link.
        let out2 = push(&library, &game, &mut st).unwrap();
        assert_eq!(out2.exposed(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dir_stats_counts_mods_and_all_files() {
        let (root, library, _game) = sandbox("stats");
        write_vpk(&library, "a.vpk", "A");
        std::fs::write(library.join("a.meta"), b"{}").unwrap();
        std::fs::create_dir_all(library.join("temp")).unwrap();
        std::fs::write(library.join("temp").join("part.bin"), b"12345").unwrap();
        let st = dir_stats(&library);
        assert_eq!(st.vpks, 1);
        assert_eq!(st.files, 3);
        assert!(st.bytes > 5);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn move_library_moves_everything_and_cleans_the_old_folder() {
        let (root, library, _game) = sandbox("movelib");
        write_vpk(&library, "a.vpk", "A");
        std::fs::write(library.join("a.meta"), r#"{"workshop_id":"1"}"#).unwrap();
        std::fs::create_dir_all(library.join("temp")).unwrap();
        std::fs::write(library.join("temp").join("part.bin"), b"tmp").unwrap();
        let mut st = LibraryState::default();
        st.set_enabled("a.vpk", true);
        save(&library, &st).unwrap();

        let target = root.join("newlib");
        let out = move_library(&library, &target).unwrap();
        assert_eq!(out.skipped, 0);
        assert_eq!(out.moved, 4, "a.vpk, a.meta, state file, temp/part.bin");
        assert!(target.join("a.vpk").is_file());
        assert!(target.join("a.meta").is_file());
        assert!(target.join("temp").join("part.bin").is_file());
        assert!(load(&target).is_enabled("a.vpk"));
        assert!(!library.exists(), "empty old library folder is removed");

        // Choosing a parent folder works too: children land one level up.
        let parent = root.join("parentlib");
        std::fs::create_dir_all(&parent).unwrap();
        let nested = parent.join("inner");
        std::fs::create_dir_all(&nested).unwrap();
        let out2 = move_library(&nested, &parent).unwrap();
        assert_eq!(out2.moved, 0);
        assert!(!nested.exists());

        // Migrating into the library's own subfolder is rejected.
        let err = move_library(&target, &target.join("sub")).unwrap_err();
        assert!(err.contains("子文件夹"), "{}", err);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn move_library_keeps_destination_copies_and_reports_skips() {
        let (root, library, _game) = sandbox("moveconflict");
        write_vpk(&library, "a.vpk", "Old");
        write_vpk(&library, "b.vpk", "B");
        let target = root.join("newlib");
        std::fs::create_dir_all(&target).unwrap();
        write_vpk(&target, "a.vpk", "New");

        let out = move_library(&library, &target).unwrap();
        assert_eq!(out.moved, 1);
        assert_eq!(out.skipped, 1);
        assert_eq!(out.skipped_names, vec!["a.vpk".to_string()]);
        assert!(target.join("a.vpk").is_file());
        assert!(target.join("b.vpk").is_file());
        assert!(library.join("a.vpk").is_file(), "conflicting source stays in the old folder");
        assert!(!library.join("b.vpk").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
