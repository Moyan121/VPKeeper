//! Mod categories following LYTvpk's tag set: 地图 / 人物 / 武器 / 其他.
//! Inferred from VPK contents (maps + weapon / character model & material paths) and
//! `addoninfo.txt` content tags, with optional manual overrides stored in the config.

/// Single display category per addon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Category {
    Map,
    Character,
    Weapon,
    #[default]
    Other,
}

impl Category {
    pub const ALL: [Category; 4] = [Category::Map, Category::Character, Category::Weapon, Category::Other];

    /// Stable id written to `config.json`.
    pub fn id(self) -> &'static str {
        match self {
            Category::Map => "map",
            Category::Character => "character",
            Category::Weapon => "weapon",
            Category::Other => "other",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Category::Map => "地图",
            Category::Character => "人物",
            Category::Weapon => "武器",
            Category::Other => "其他",
        }
    }

    /// Accepts current ids plus legacy ids / labels from older configs and the workshop
    /// (`skin`, `sound`, `script`, `ui` all fold into `other`).
    pub fn from_id(s: &str) -> Option<Category> {
        match s.trim().to_ascii_lowercase().as_str() {
            "map" | "maps" | "campaign" | "地图" | "战役" => Some(Category::Map),
            "character" | "characters" | "survivor" | "survivors" | "infected" | "人物" | "角色"
            | "幸存者" | "感染者" => Some(Category::Character),
            "weapon" | "weapons" | "武器" | "近战" => Some(Category::Weapon),
            "other" | "others" | "skin" | "skins" | "sound" | "script" | "scripts" | "ui"
            | "其他" | "其它" | "皮肤" | "材质皮肤" | "声音音乐" | "音乐" | "音效" | "界面"
            | "脚本" | "脚本玩法" => Some(Category::Other),
            _ => None,
        }
    }
}

/// Category state carried by each addon: what was detected and what is displayed.
#[derive(Debug, Clone, Copy, Default)]
pub struct CategoryInfo {
    /// Inferred from the VPK contents + tags.
    pub inferred: Category,
    /// Inferred category, or the manual override when `manual` is true.
    pub effective: Category,
    /// True when the user picked the category explicitly.
    pub manual: bool,
}

fn is_weapon_path(p: &str) -> bool {
    p.starts_with("models/weapons/")
        || p.starts_with("materials/models/weapons/")
        || p.contains("/weapons/")
        || p.contains("/weapon_")
}

fn is_character_path(p: &str) -> bool {
    p.starts_with("models/survivors/")
        || p.starts_with("models/infected/")
        || p.starts_with("models/special/")
        || p.starts_with("materials/models/survivors/")
        || p.starts_with("materials/models/infected/")
        || p.starts_with("materials/models/special/")
        || p.contains("/survivors/")
        || p.contains("/infected/")
        || p.contains("/special/")
}

/// Infer a category from the addon's internal file paths (lowercase, `/` separators) and its
/// display tags (`addonContent_*` labels + tagline).
///
/// Priority: maps (`.bsp` in `maps/` or 地图/战役 tag), then explicit 武器 / 人物 tags, then
/// model + material content proportions (weapon or character paths must be at least half of
/// them). Everything else — sounds, scripts, HUD/menu materials, plain retextures — is 其他.
pub fn infer(paths: &[String], tags: &[String]) -> Category {
    let has_tag = |labels: &[&str]| tags.iter().any(|t| labels.iter().any(|l| t.trim() == *l));

    if paths.iter().any(|p| p.starts_with("maps/") && p.ends_with(".bsp"))
        || has_tag(&["地图", "战役", "Campaign"])
    {
        return Category::Map;
    }
    if has_tag(&["武器", "近战", "Weapon", "Weapons"]) {
        return Category::Weapon;
    }
    if has_tag(&["幸存者", "感染者", "人物", "角色", "Survivor", "Survivors", "Infected"]) {
        return Category::Character;
    }

    let (mut model_mat, mut weaponish, mut charish) = (0usize, 0usize, 0usize);
    for p in paths {
        if p.starts_with("addoninfo") || p.starts_with("addonimage") {
            continue;
        }
        if p.starts_with("materials/vgui/") {
            continue; // HUD / menu materials are UI, not model skins
        }
        if p.starts_with("models/") || p.starts_with("materials/") {
            model_mat += 1;
            if is_weapon_path(p) {
                weaponish += 1;
            }
            if is_character_path(p) {
                charish += 1;
            }
        }
    }
    if model_mat == 0 {
        return Category::Other;
    }
    if weaponish > 0 && weaponish * 2 >= model_mat {
        return Category::Weapon;
    }
    if charish > 0 && charish * 2 >= model_mat {
        return Category::Character;
    }
    Category::Other
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn ids_roundtrip_and_labels() {
        for c in Category::ALL {
            assert_eq!(Category::from_id(c.id()), Some(c));
            assert_eq!(Category::from_id(&format!(" {} ", c.id().to_uppercase())), Some(c));
            assert!(!c.label().is_empty());
        }
        assert_eq!(Category::ALL.len(), 4);
        assert_eq!(Category::Map.label(), "地图");
        assert_eq!(Category::Character.label(), "人物");
        assert_eq!(Category::Weapon.label(), "武器");
        assert_eq!(Category::Other.label(), "其他");
        // Legacy config ids fold into the four LYTvpk-style buckets instead of failing.
        for legacy in ["skin", "sound", "script", "ui"] {
            assert_eq!(Category::from_id(legacy), Some(Category::Other), "{}", legacy);
        }
        assert_eq!(Category::from_id("角色"), Some(Category::Character));
        assert_eq!(Category::from_id("bogus"), None);
        assert_eq!(Category::from_id(""), None);
        // Distinct ids and labels.
        for (i, a) in Category::ALL.iter().enumerate() {
            for b in &Category::ALL[i + 1..] {
                assert_ne!(a.id(), b.id());
                assert_ne!(a.label(), b.label());
            }
        }
    }

    #[test]
    fn infers_map_weapon_character_from_paths_and_tags() {
        assert_eq!(
            infer(&paths(&["maps/c1m1_hotel.bsp", "maps/c1m1_hotel.nav"]), &[]),
            Category::Map
        );
        assert_eq!(
            infer(&paths(&["models/x.mdl", "materials/x.vmt"]), &["战役".into()]),
            Category::Map
        );
        // Explicit tags win over the content mix.
        assert_eq!(
            infer(&paths(&["materials/a.vmt", "models/a.mdl"]), &["武器".into()]),
            Category::Weapon
        );
        assert_eq!(
            infer(&paths(&["materials/a.vmt", "models/a.mdl"]), &["幸存者".into()]),
            Category::Character
        );
        // Weapon paths under models + materials.
        assert_eq!(
            infer(
                &paths(&["models/weapons/v_rifle.mdl", "materials/models/weapons/v_rifle.vmt"]),
                &[]
            ),
            Category::Weapon
        );
        // Character paths.
        assert_eq!(
            infer(
                &paths(&["models/survivors/survivor_coach.mdl", "materials/models/survivors/coach.vmt"]),
                &[]
            ),
            Category::Character
        );
        // A lone weapon file among otherwise unrelated materials is not enough.
        assert_eq!(
            infer(
                &paths(&[
                    "models/weapons/v_rifle.mdl",
                    "materials/a.vmt",
                    "materials/b.vmt",
                    "materials/c.vmt"
                ]),
                &[]
            ),
            Category::Other
        );
    }

    #[test]
    fn everything_else_falls_into_other() {
        // Sounds, HUD materials, scripts, plain retextures, vscripts, empty -> 其他.
        assert_eq!(
            infer(&paths(&["sound/a.wav", "sound/b.wav", "materials/a.vmt"]), &[]),
            Category::Other
        );
        assert_eq!(
            infer(
                &paths(&["materials/vgui/a.vmt", "materials/vgui/b.vmt", "resource/c.txt"]),
                &[]
            ),
            Category::Other
        );
        assert_eq!(
            infer(&paths(&["scripts/vscripts/director_base_addon.nut", "materials/a.vmt"]), &[]),
            Category::Other
        );
        assert_eq!(infer(&paths(&["materials/a.vmt", "materials/b.vmt"]), &[]), Category::Other);
        assert_eq!(infer(&paths(&["scripts/a.txt", "scripts/b.txt"]), &[]), Category::Other);
        assert_eq!(infer(&paths(&["materials/models/a.vmt", "models/a.mdl"]), &["皮肤".into()]), Category::Other);
        assert_eq!(infer(&[], &[]), Category::Other);
        assert_eq!(infer(&paths(&["addoninfo.txt"]), &[]), Category::Other);
    }
}
