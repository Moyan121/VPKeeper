//! Workshop update detection, baseline persistence and the download/apply step.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use crate::meta::{self, WorkshopMeta};
use crate::model::{Addon, UpdateInfo, UpdateState};
use crate::steam::{self, RemoteDetail};
use crate::util::{self, parse_rfc3339, rfc3339_from_unix};

pub const BATCH_SIZE: usize = 100;

/// Installed workshop version baseline: `installed_time_updated`, else `time_updated`
/// (lytvpk writes the latter at install time as well).
pub fn baseline_ts(meta: &WorkshopMeta) -> Option<i64> {
    meta.installed_time_updated
        .as_deref()
        .and_then(parse_rfc3339)
        .or_else(|| parse_rfc3339(&meta.time_updated))
}

pub fn info_from_remote(remote: &RemoteDetail) -> UpdateInfo {
    UpdateInfo {
        remote_time_updated: remote.time_updated,
        remote_size: remote.file_size,
        file_url: remote.file_url.clone(),
        title: remote.title.clone(),
        preview_url: remote.preview_url.clone(),
        description: remote.description.clone(),
        tags: remote.tags.clone(),
    }
}

pub fn remote_from_info(workshop_id: &str, info: &UpdateInfo) -> RemoteDetail {
    RemoteDetail {
        id: workshop_id.to_string(),
        result: 1,
        consumer_app_id: steam::L4D2_APP_ID,
        title: info.title.clone(),
        description: info.description.clone(),
        file_size: info.remote_size,
        time_updated: info.remote_time_updated,
        file_url: info.file_url.clone(),
        preview_url: info.preview_url.clone(),
        tags: info.tags.clone(),
        ..Default::default()
    }
}

/// Decide whether the locally installed VPK is outdated compared to `remote`.
///
/// Primary signal: byte size must match the workshop file exactly (VPKs are stored
/// verbatim). Secondary signal: remote `time_updated` newer than the recorded baseline.
pub fn evaluate(addon: &Addon, remote: &RemoteDetail) -> UpdateState {
    if !remote.is_ok() {
        return UpdateState::Unavailable;
    }
    if remote.consumer_app_id != 0 && remote.consumer_app_id != steam::L4D2_APP_ID {
        return UpdateState::Unavailable;
    }
    let size_mismatch = remote.file_size > 0 && addon.size != remote.file_size;
    let ts_newer = addon
        .meta
        .as_ref()
        .and_then(baseline_ts)
        .map(|b| remote.time_updated > b)
        .unwrap_or(false);
    if size_mismatch || ts_newer {
        UpdateState::Available(info_from_remote(remote))
    } else {
        UpdateState::UpToDate
    }
}

/// Apply a remote detail to an addon: update the in-memory state, update `.meta`
/// (compatible with lytvpk fields) and persist it. Returns `true` if meta was written.
pub fn apply_check_result(addon: &mut Addon, remote: &RemoteDetail) -> Result<bool, String> {
    let state = evaluate(addon, remote);
    let mut meta_changed = false;
    let mut new_meta = addon.meta.clone();

    if !remote.is_ok() {
        if let Some(m) = new_meta.as_mut() {
            if !m.unavailable {
                m.unavailable = true;
                meta_changed = true;
            }
        }
    } else {
        let m = new_meta.get_or_insert_with(|| WorkshopMeta {
            workshop_id: remote.id.clone(),
            ..Default::default()
        });
        let before = m.clone();
        if m.workshop_id.trim().is_empty() {
            m.workshop_id = remote.id.clone();
        }
        m.unavailable = false;
        if m.file_url.trim().is_empty() || state == UpdateState::UpToDate {
            if !remote.file_url.is_empty() {
                m.file_url = remote.file_url.clone();
            }
        }
        match &state {
            UpdateState::UpToDate => {
                let ts = rfc3339_from_unix(remote.time_updated);
                if !remote.title.trim().is_empty() {
                    m.title = remote.title.clone();
                }
                if !remote.description.trim().is_empty() {
                    m.description = remote.description.clone();
                }
                if !remote.preview_url.is_empty() {
                    m.preview_url = remote.preview_url.clone();
                }
                m.time_updated = ts.clone();
                m.installed_time_updated = Some(ts);
            }
            UpdateState::Available(_) => {
                // Installed version is behind: never advance the baseline here.
                if m.title.trim().is_empty() && !remote.title.trim().is_empty() {
                    m.title = remote.title.clone();
                }
                if m.description.trim().is_empty() && !remote.description.trim().is_empty() {
                    m.description = remote.description.clone();
                }
                if m.preview_url.trim().is_empty() && !remote.preview_url.is_empty() {
                    m.preview_url = remote.preview_url.clone();
                }
            }
            _ => {}
        }
        if *m != before {
            meta_changed = true;
        }
    }

    if meta_changed {
        if let Some(m) = new_meta.as_ref() {
            meta::save_meta(&addon.path, m)?;
        }
    }
    addon.meta = new_meta;
    addon.update = state;
    addon.refresh_display();
    Ok(meta_changed)
}

/// Metadata to write after a successful downloaded update.
pub fn finish_update_meta(m: &mut WorkshopMeta, remote: &RemoteDetail) {
    m.workshop_id = remote.id.clone();
    if !remote.title.trim().is_empty() {
        m.title = remote.title.clone();
    }
    if !remote.description.trim().is_empty() {
        m.description = remote.description.clone();
    }
    if !remote.preview_url.is_empty() {
        m.preview_url = remote.preview_url.clone();
    }
    m.file_url = remote.file_url.clone();
    let ts = rfc3339_from_unix(remote.time_updated);
    m.time_updated = ts.clone();
    m.installed_time_updated = Some(ts);
    m.downloaded_at = util::now_rfc3339();
    m.unavailable = false;
}

#[derive(Debug, Clone, Default)]
pub struct CheckSummary {
    pub checked: usize,
    pub updates: usize,
    pub unavailable: usize,
    pub failed: usize,
    pub first_error: Option<String>,
}

/// Check updates for all workshop addons in `addons` (blocking; batches of 100 unique IDs).
/// `on_each` is called once per checked addon after its state/meta were updated.
pub fn check_updates_with<F: FnMut(&Addon)>(addons: &mut [Addon], mut on_each: F) -> CheckSummary {
    let mut summary = CheckSummary::default();
    let mut ids: Vec<String> = Vec::new();
    for a in addons.iter() {
        if let Some(id) = &a.workshop_id {
            if !id.is_empty() && !ids.contains(id) {
                ids.push(id.clone());
            }
        }
    }
    for chunk in ids.chunks(BATCH_SIZE) {
        match steam::fetch_details_batch(chunk) {
            Ok(details) => {
                for addon in addons.iter_mut() {
                    let Some(id) = addon.workshop_id.clone() else { continue };
                    if !chunk.contains(&id) {
                        continue;
                    }
                    summary.checked += 1;
                    match details.iter().find(|d| d.id == id) {
                        Some(remote) => match apply_check_result(addon, remote) {
                            Ok(_) => {
                                match &addon.update {
                                    UpdateState::Available(_) => summary.updates += 1,
                                    UpdateState::Unavailable => summary.unavailable += 1,
                                    _ => {}
                                }
                            }
                            Err(e) => {
                                summary.failed += 1;
                                summary.first_error.get_or_insert(e.clone());
                                addon.update = UpdateState::Error(format!("写入 meta 失败: {}", e));
                            }
                        },
                        None => {
                            summary.failed += 1;
                            addon.update = UpdateState::Error("Steam 未返回该物品".to_string());
                        }
                    }
                    on_each(addon);
                }
            }
            Err(e) => {
                summary.first_error.get_or_insert(e.clone());
                for addon in addons.iter_mut() {
                    let Some(id) = addon.workshop_id.clone() else { continue };
                    if !chunk.contains(&id) {
                        continue;
                    }
                    summary.checked += 1;
                    summary.failed += 1;
                    addon.update = UpdateState::Error(e.clone());
                    on_each(addon);
                }
            }
        }
    }
    summary
}

fn preview_ext(bytes: &[u8]) -> Option<&'static str> {
    match image::guess_format(bytes).ok()? {
        image::ImageFormat::Jpeg => Some("jpg"),
        image::ImageFormat::Png => Some("png"),
        image::ImageFormat::Gif => Some("gif"),
        image::ImageFormat::Bmp => Some("bmp"),
        _ => None,
    }
}

pub fn remove_sibling_previews(vpk: &Path) {
    if let (Some(dir), Some(stem)) = (vpk.parent(), vpk.file_stem()) {
        for ext in util::PREVIEW_EXTS {
            let p = dir.join(format!("{}.{}", stem.to_string_lossy(), ext));
            let _ = std::fs::remove_file(p);
        }
    }
}

pub fn save_preview(vpk: &Path, bytes: &[u8]) -> Option<std::path::PathBuf> {
    let ext = preview_ext(bytes)?;
    let dir = vpk.parent()?;
    let stem = vpk.file_stem()?;
    let path = dir.join(format!("{}.{}", stem.to_string_lossy(), ext));
    std::fs::write(&path, bytes).ok()?;
    Some(path)
}

/// Download the available update for `addon`, verify it, replace the VPK, refresh
/// `.meta` and the preview image. `temp_dir` is normally `<addons>/temp`.
pub fn perform_update<F: FnMut(u64, u64)>(
    addon: &mut Addon,
    temp_dir: &Path,
    cancel: &AtomicBool,
    progress: F,
) -> Result<(), String> {
    let UpdateState::Available(info) = addon.update.clone() else {
        return Err("当前没有可用更新".to_string());
    };
    let workshop_id = addon.workshop_id.clone().unwrap_or_default();
    let url = if !info.file_url.trim().is_empty() {
        info.file_url.clone()
    } else {
        addon.meta.as_ref().map(|m| m.file_url.clone()).unwrap_or_default()
    };
    if url.trim().is_empty() {
        return Err("没有可用的下载地址（Steam 接口和 .meta 都未提供 file_url）".to_string());
    }
    std::fs::create_dir_all(temp_dir).map_err(|e| format!("创建临时目录失败: {}", e))?;
    let tmp = temp_dir.join(format!("{}.download.tmp", addon.key));

    let new_size = steam::download_file(&url, &tmp, info.remote_size, cancel, progress)?;

    // Replace the VPK in place (keeps enabled/disabled location).
    if let Err(e) = std::fs::rename(&tmp, &addon.path) {
        // Fallback: copy over the destination.
        if let Err(e2) = std::fs::copy(&tmp, &addon.path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("替换 VPK 失败（游戏是否正在运行？）: {} / {}", e, e2));
        }
        let _ = std::fs::remove_file(&tmp);
    }

    // Apply metadata.
    let remote = remote_from_info(&workshop_id, &info);
    let mut m = addon.meta.clone().unwrap_or_default();
    finish_update_meta(&mut m, &remote);
    meta::save_meta(&addon.path, &m)?;

    // Refresh preview (best effort) — only after the VPK has been replaced successfully.
    remove_sibling_previews(&addon.path);
    let mut new_preview = None;
    if !info.preview_url.trim().is_empty() {
        if let Ok(bytes) = steam::http_get_bytes(&info.preview_url, 8 * 1024 * 1024) {
            new_preview = save_preview(&addon.path, &bytes);
        }
    }

    addon.size = new_size;
    addon.meta = Some(m);
    addon.update = UpdateState::UpToDate;
    addon.preview_path = new_preview;
    addon.refresh_display();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::UpdateState;

    fn make_addon(size: u64, meta: Option<WorkshopMeta>) -> Addon {
        let mut a = Addon {
            key: "10001.vpk".into(),
            enabled: true,
            path: std::env::temp_dir().join("l4d2mm_update_dummy").join("10001.vpk"),
            size,
            modified_ts: 0,
            info: Default::default(),
            meta,
            workshop_id: Some("10001".into()),
            preview_path: None,
            title: String::new(),
            author: String::new(),
            version: String::new(),
            description: String::new(),
            tags: Vec::new(),
            update: UpdateState::Unknown,
            error: None,
            files: Vec::new(),
            category: Default::default(),
        };
        a.refresh_display();
        a
    }

    fn remote(size: u64, updated: i64) -> RemoteDetail {
        RemoteDetail {
            id: "10001".into(),
            result: 1,
            consumer_app_id: 550,
            title: "Remote Title".into(),
            description: "Remote Desc".into(),
            file_size: size,
            time_updated: updated,
            file_url: "https://cdn/f".into(),
            preview_url: "https://img/p".into(),
            tags: vec!["Weapons".into()],
            ..Default::default()
        }
    }

    #[test]
    fn size_mismatch_means_update_available() {
        let addon = make_addon(1000, None);
        let r = remote(2000, 1_700_000_000);
        match evaluate(&addon, &r) {
            UpdateState::Available(info) => {
                assert_eq!(info.remote_size, 2000);
                assert_eq!(info.file_url, "https://cdn/f");
            }
            other => panic!("unexpected {:?}", other),
        }
    }

    #[test]
    fn same_size_is_up_to_date_even_without_baseline() {
        let addon = make_addon(2000, None);
        let r = remote(2000, 1_700_000_000);
        assert_eq!(evaluate(&addon, &r), UpdateState::UpToDate);
    }

    #[test]
    fn newer_timestamp_than_baseline_is_an_update() {
        let mut m = WorkshopMeta::default();
        m.workshop_id = "10001".into();
        m.installed_time_updated = Some(rfc3339_from_unix(1_700_000_000));
        let addon = make_addon(2000, Some(m));
        // same size but remote timestamp newer -> update (e.g. re-upload with same byte count)
        let r = remote(2000, 1_700_000_100);
        assert!(evaluate(&addon, &r).is_available());
        // older/equal -> up to date
        let r2 = remote(2000, 1_700_000_000);
        assert_eq!(evaluate(&addon, &r2), UpdateState::UpToDate);
    }

    #[test]
    fn unavailable_and_other_app_items() {
        let addon = make_addon(2000, None);
        let mut r = remote(2000, 1_700_000_000);
        r.result = 9;
        assert_eq!(evaluate(&addon, &r), UpdateState::Unavailable);
        let mut r2 = remote(2000, 1_700_000_000);
        r2.consumer_app_id = 730;
        assert_eq!(evaluate(&addon, &r2), UpdateState::Unavailable);
    }

    #[test]
    fn apply_check_result_creates_meta_and_baseline_and_persists() {
        let dir = std::env::temp_dir().join(format!("l4d2mm_apply_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut addon = make_addon(2000, None);
        addon.path = dir.join("10001.vpk");
        std::fs::write(&addon.path, b"x").ok();

        // 1) Up to date -> meta created with installed baseline
        let r = remote(2000, 1_700_000_000);
        let changed = apply_check_result(&mut addon, &r).unwrap();
        assert!(changed);
        let m = addon.meta.clone().unwrap();
        assert_eq!(m.workshop_id, "10001");
        assert_eq!(m.title, "Remote Title");
        assert_eq!(m.installed_time_updated.as_deref(), Some(rfc3339_from_unix(1_700_000_000).as_str()));
        assert_eq!(m.time_updated, rfc3339_from_unix(1_700_000_000));
        assert_eq!(addon.title, "Remote Title");
        let on_disk = meta::load_meta(&addon.path).unwrap();
        assert_eq!(on_disk.installed_time_updated, m.installed_time_updated);

        // 2) Remote got newer & bigger -> Available; baseline must NOT advance
        let r2 = remote(3000, 1_700_000_500);
        let changed2 = apply_check_result(&mut addon, &r2).unwrap();
        assert!(!changed2, "available state keeps installed meta content");
        assert!(addon.update.is_available());
        let m2 = addon.meta.clone().unwrap();
        assert_eq!(m2.installed_time_updated.as_deref(), Some(rfc3339_from_unix(1_700_000_000).as_str()));
        assert_eq!(m2.title, "Remote Title");
        // a second check keeps reporting the update (no baseline clobber)
        assert!(evaluate(&addon, &r2).is_available());

        // 3) finish_update_meta advances baseline and refreshes info
        let remote2 = remote_from_info("10001", &info_from_remote(&r2));
        let mut m3 = m2;
        finish_update_meta(&mut m3, &remote2);
        assert_eq!(m3.installed_time_updated.as_deref(), Some(rfc3339_from_unix(1_700_000_500).as_str()));
        assert_eq!(m3.file_url, "https://cdn/f");

        // 4) Unavailable marks meta and does not error without meta
        let mut r3 = remote(2000, 1_700_000_000);
        r3.result = 9;
        let addon2 = make_addon(2000, None);
        assert_eq!(evaluate(&addon2, &r3), UpdateState::Unavailable);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
