//! File-level conflict detection between enabled addons, modelled after FireAxe Next:
//!
//! - a built-in ignore list for the boilerplate files almost every addon ships
//!   (`addoninfo.txt`, preview images, `sound/sound.cache`, stock vscripts addon stubs);
//! - user ignore rules with anchored paths and `*` / `?` / `**/` wildcards, where a trailing
//!   `/` covers a whole subtree (`scripts/talker/`);
//! - per-addon opt-out (skip the addon entirely) and per-addon ignored files;
//! - content comparison: when several addons ship the same internal path, the files are only a
//!   conflict if their bytes differ. Entries are first bucketed by the VPK directory entry
//!   (size + CRC32); matching buckets are verified byte-for-byte within a read budget.
//!
//! Overlapping paths that survive the filters are still grouped by the set of addons that ship
//! them, with a severity per path (scripts/missions/cfg > models/particles > the rest).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::vpk::Vpk;

/// Maximum number of paths listed per group (for display); `total_paths` / `identical_paths`
/// always hold the real counts.
pub const MAX_LISTED_PATHS: usize = 200;

/// Files every addon tends to ship in a slightly different form; never flagged (FireAxe list).
pub const COMMON_IGNORED_FILES: &[&str] = &[
    "addoninfo.txt",
    "addoninfo.jpg",
    "addonimage.jpg",
    "addonimage.vtf",
    "sound/sound.cache",
    "scripts/vscripts/mapspawn_addon.nut",
    "scripts/vscripts/response_testbed_addon.nut",
    "scripts/vscripts/scriptedmode_addon.nut",
    "scripts/vscripts/director_base_addon.nut",
];

/// Single files larger than this are treated as identical when their directory entry
/// (size + CRC32) matches, instead of being read and compared byte-for-byte.
pub const COMPARE_SIZE_LIMIT: u64 = 32 * 1024 * 1024;
/// Total bytes one analysis may read for byte-for-byte comparison.
pub const COMPARE_BUDGET: u64 = 4 * COMPARE_SIZE_LIMIT;

/// How disruptive an overlap on this internal path is likely to be.
/// 3 = high (scripts / missions / cfg), 2 = medium (models / particles), 1 = low (everything else).
pub fn severity_of(path: &str) -> u8 {
    if path.starts_with("scripts/")
        || path.starts_with("missions/")
        || path.starts_with("cfg/")
        || path == "gamemodes.txt"
    {
        3
    } else if path.starts_with("models/") || path.starts_with("particles/") {
        2
    } else {
        1
    }
}

/// Normalise a path or rule the way FireAxe does: trim, backslashes to `/`, drop leading `/`
/// and any `./` prefixes.
pub fn path_text(value: &str) -> String {
    let mut v = value.trim().replace('\\', "/");
    v = v.trim_start_matches('/').to_string();
    while let Some(rest) = v.strip_prefix("./") {
        v = rest.trim_start_matches('/').to_string();
    }
    v
}

fn is_pattern(rule: &str) -> bool {
    rule.ends_with('/') || rule.contains('*') || rule.contains('?')
}

/// Clean a list of rules: trim, normalise separators, drop blanks and `#` comments, and
/// de-duplicate case-insensitively (first spelling wins).
pub fn normalize_rules<I, S>(rules: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for line in rules {
        if line.as_ref().trim().is_empty() {
            continue;
        }
        let text = path_text(line.as_ref());
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        if seen.insert(text.to_ascii_lowercase()) {
            out.push(text);
        }
    }
    out
}

/// `*` spans everything (including `/`), `?` matches one non-`/` byte, `**/` matches zero or
/// more directories, everything else is anchored and compared case-insensitively.
/// Port of FireAxe's `VpkConflictIgnoreRules.Matches` (only the most recent `*` is a retry
/// point, so arbitrarily long literal prefixes never need a regex).
fn wildcard_match(rule: &str, file: &str) -> bool {
    let r = rule.as_bytes();
    let f = file.as_bytes();
    let mut pattern = 0usize;
    let mut position = 0usize;
    let mut resume: isize = -1;
    let mut retry = 0usize;
    let mut directories = false;
    while position < f.len() {
        if pattern < r.len() && r[pattern] == b'*' {
            directories = (pattern == 0 || r[pattern - 1] == b'/') && r[pattern..].starts_with(b"**/");
            pattern += if directories { 3 } else { 1 };
            resume = pattern as isize;
            retry = position;
        } else if pattern < r.len()
            && if r[pattern] == b'?' {
                f[position] != b'/'
            } else {
                r[pattern].eq_ignore_ascii_case(&f[position])
            }
        {
            pattern += 1;
            position += 1;
        } else {
            if resume < 0 {
                return false;
            }
            if directories {
                match f[retry..].iter().position(|&b| b == b'/') {
                    Some(idx) => retry += idx,
                    None => return false,
                }
            }
            retry += 1;
            position = retry;
            pattern = resume as usize;
        }
    }
    r[pattern..].iter().all(|&b| b == b'*')
}

/// User ignore rules (exact paths + wildcard patterns).
#[derive(Debug, Clone, Default)]
pub struct IgnoreRules {
    exact: HashSet<String>,
    patterns: Vec<String>,
}

impl IgnoreRules {
    pub fn new<I, S>(rules: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut exact = HashSet::new();
        let mut patterns = Vec::new();
        for rule in normalize_rules(rules) {
            let lower = rule.to_ascii_lowercase();
            if lower.ends_with('/') {
                patterns.push(format!("{}*", lower));
            } else if is_pattern(&lower) {
                patterns.push(lower);
            } else {
                exact.insert(lower);
            }
        }
        IgnoreRules { exact, patterns }
    }

    pub fn is_empty(&self) -> bool {
        self.exact.is_empty() && self.patterns.is_empty()
    }

    pub fn should_ignore(&self, file: &str) -> bool {
        let file = path_text(file).to_ascii_lowercase();
        if self.exact.contains(&file) {
            return true;
        }
        self.patterns.iter().any(|p| wildcard_match(p, &file))
    }
}

/// Load `*.txt` rule files from a folder (one rule per line, `readme.txt` skipped, like
/// FireAxe's `CustomVpkAddonConflictIgnoringFiles` folder).
pub fn load_rule_files(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .map(|e| e.eq_ignore_ascii_case("txt"))
                    .unwrap_or(false)
                && !p
                    .file_name()
                    .map(|n| n.to_string_lossy().eq_ignore_ascii_case("readme.txt"))
                    .unwrap_or(false)
        })
        .collect();
    files.sort();
    let mut out = Vec::new();
    for p in files {
        let Ok(bytes) = std::fs::read(&p) else { continue };
        let text = String::from_utf8_lossy(&bytes);
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.trim();
            if !line.is_empty() {
                out.push(line.to_string());
            }
        }
    }
    out
}

/// Built-in ignore list: boilerplate files that never count as conflicts.
pub fn common_ignored(file: &str) -> bool {
    let f = path_text(file).to_ascii_lowercase();
    COMMON_IGNORED_FILES.contains(&f.as_str())
}

/// How the contents of an overlapping path compare across its owners.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentStatus {
    /// Bytes differ (or the VPK directory entries differ): a real conflict.
    Different,
    /// Sampled entries are byte-identical: not a conflict.
    Identical,
    /// A VPK could not be opened, the entry was missing, or reading failed.
    Unreadable,
}

impl ContentStatus {
    pub fn label(self) -> &'static str {
        match self {
            ContentStatus::Different => "内容不同",
            ContentStatus::Identical => "内容相同",
            ContentStatus::Unreadable => "无法比较",
        }
    }
}

/// One conflicting (non-identical) overlapping path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictPath {
    pub path: String,
    pub severity: u8,
    pub status: ContentStatus,
}

/// One set of addons that share at least one internal path with differing content.
#[derive(Debug, Clone, PartialEq)]
pub struct Conflict {
    /// Highest severity among the conflicting paths.
    pub severity: u8,
    /// Addon keys involved (sorted).
    pub keys: Vec<String>,
    /// Conflicting paths, sorted by severity (desc) then path; capped at `MAX_LISTED_PATHS`.
    pub paths: Vec<ConflictPath>,
    /// Number of conflicting paths (always exact).
    pub total_paths: usize,
    pub high_paths: usize,
    pub mid_paths: usize,
    pub low_paths: usize,
    /// Overlapping paths with identical content (not conflicts), capped for display.
    pub identical_paths: usize,
    pub identical: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ConflictIndex {
    /// Sorted by severity (desc), then total conflicting paths (desc), then keys.
    pub conflicts: Vec<Conflict>,
    /// Addon key -> highest severity among the conflicts it takes part in.
    pub max_sev: HashMap<String, u8>,
    /// Total overlapping paths skipped because their contents are identical.
    pub identical_total: usize,
}

impl ConflictIndex {
    pub fn is_empty(&self) -> bool {
        self.conflicts.is_empty()
    }
}

/// Detection settings built from the app config.
#[derive(Debug, Clone, Default)]
pub struct ConflictConfig {
    /// Global user ignore rules (wildcards supported).
    pub rules: IgnoreRules,
    /// Addon keys excluded from conflict detection entirely (lowercase).
    pub ignored_addons: HashSet<String>,
    /// Addon key -> ignored internal paths (normalised, lowercase).
    pub ignored_files: HashMap<String, HashSet<String>>,
}

/// One enabled addon to analyse. `files` must be lowercased internal VPK paths
/// (`model::collect_files`).
pub struct Candidate<'a> {
    pub key: &'a str,
    pub vpk: &'a Path,
    pub files: &'a [String],
}

struct Opened {
    vpk: Vpk,
    index: HashMap<String, usize>,
}

/// Lazily opens the VPKs that actually have overlapping paths and compares entry contents.
struct Comparer<'a> {
    paths: HashMap<&'a str, &'a Path>,
    opened: HashMap<&'a str, Option<Opened>>,
    remaining: u64,
}

impl<'a> Comparer<'a> {
    fn new(candidates: &[Candidate<'a>]) -> Self {
        let mut paths = HashMap::new();
        for c in candidates {
            paths.insert(c.key, c.vpk);
        }
        Comparer {
            paths,
            opened: HashMap::new(),
            remaining: COMPARE_BUDGET,
        }
    }

    fn open(&mut self, key: &'a str) -> Option<&Opened> {
        if !self.opened.contains_key(key) {
            let opened = self.paths.get(key).and_then(|p| Vpk::open(p).ok()).map(|vpk| {
                let mut index = HashMap::with_capacity(vpk.entries.len());
                for (i, e) in vpk.entries.iter().enumerate() {
                    index.insert(e.full_name().replace('\\', "/").to_ascii_lowercase(), i);
                }
                Opened { vpk, index }
            });
            self.opened.insert(key, opened);
        }
        self.opened.get(key).and_then(|o| o.as_ref())
    }

    fn compare(&mut self, path: &str, keys: &[&'a str]) -> ContentStatus {
        // Directory entries first: (key, total size incl. preload, CRC32).
        let mut metas: Vec<(&'a str, u64, u32)> = Vec::with_capacity(keys.len());
        for &k in keys {
            let Some(op) = self.open(k) else {
                return ContentStatus::Unreadable;
            };
            let Some(&idx) = op.index.get(path) else {
                return ContentStatus::Unreadable;
            };
            let e = &op.vpk.entries[idx];
            metas.push((k, e.length as u64 + e.preload.len() as u64, e.crc));
        }
        let (_, first_len, first_crc) = metas[0];
        if metas.iter().any(|m| m.1 != first_len || m.2 != first_crc) {
            return ContentStatus::Different;
        }
        // Same size + CRC32: over the per-file limit or the read budget, trust the directory key.
        if first_len > COMPARE_SIZE_LIMIT || first_len.saturating_mul(metas.len() as u64) > self.remaining {
            return ContentStatus::Identical;
        }
        let mut first_bytes: Option<Vec<u8>> = None;
        for &(k, _, _) in &metas {
            let bytes = {
                let op = self.opened.get(k).and_then(|o| o.as_ref());
                match op {
                    Some(op) => match op.index.get(path) {
                        Some(&idx) => op.vpk.read_entry(&op.vpk.entries[idx]),
                        None => return ContentStatus::Unreadable,
                    },
                    None => return ContentStatus::Unreadable,
                }
            };
            let bytes = match bytes {
                Ok(b) => b,
                Err(_) => return ContentStatus::Unreadable,
            };
            self.remaining = self.remaining.saturating_sub(bytes.len() as u64);
            match &first_bytes {
                None => first_bytes = Some(bytes),
                Some(d0) => {
                    if d0 != &bytes {
                        return ContentStatus::Different;
                    }
                }
            }
        }
        ContentStatus::Identical
    }
}

/// Detect overlapping internal paths among enabled addons and compare their contents.
/// Callers pass only enabled addons: disabled mods do not load, so they cannot conflict.
pub fn analyze<'a>(candidates: &[Candidate<'a>], cfg: &ConflictConfig) -> ConflictIndex {
    let mut owners: HashMap<&'a str, Vec<&'a str>> = HashMap::new();
    for c in candidates {
        if cfg.ignored_addons.contains(&c.key.to_ascii_lowercase()) {
            continue;
        }
        let ignored = cfg.ignored_files.get(&c.key.to_ascii_lowercase());
        for f in c.files {
            if common_ignored(f) || cfg.rules.should_ignore(f) {
                continue;
            }
            if let Some(set) = ignored {
                if set.contains(f.as_str()) {
                    continue;
                }
            }
            let list = owners.entry(f.as_str()).or_default();
            if !list.contains(&c.key) {
                list.push(c.key);
            }
        }
    }

    // Group overlapping paths by the addon set that ships them.
    let mut grouped: HashMap<Vec<&'a str>, Vec<&'a str>> = HashMap::new();
    for (path, mut keys) in owners {
        if keys.len() < 2 {
            continue;
        }
        keys.sort_unstable();
        keys.dedup();
        if keys.len() < 2 {
            continue;
        }
        grouped.entry(keys).or_default().push(path);
    }
    if grouped.is_empty() {
        return ConflictIndex::default();
    }

    let mut comparer = Comparer::new(candidates);
    let mut conflicts: Vec<Conflict> = Vec::new();
    let mut identical_total = 0usize;
    for (keys, mut paths) in grouped {
        paths.sort_unstable();
        let mut conflict_paths: Vec<ConflictPath> = Vec::new();
        let mut identical: Vec<String> = Vec::new();
        let (mut high, mut mid, mut low, mut max_sev) = (0usize, 0usize, 0usize, 0u8);
        for p in paths {
            let status = comparer.compare(p, &keys);
            if status == ContentStatus::Identical {
                identical.push(p.to_string());
                continue;
            }
            let sev = severity_of(p);
            match sev {
                3 => high += 1,
                2 => mid += 1,
                _ => low += 1,
            }
            if sev > max_sev {
                max_sev = sev;
            }
            conflict_paths.push(ConflictPath {
                path: p.to_string(),
                severity: sev,
                status,
            });
        }
        identical_total += identical.len();
        if conflict_paths.is_empty() {
            continue;
        }
        conflict_paths.sort_by(|a, b| b.severity.cmp(&a.severity).then_with(|| a.path.cmp(&b.path)));
        let total = conflict_paths.len();
        conflict_paths.truncate(MAX_LISTED_PATHS);
        let identical_paths = identical.len();
        identical.truncate(MAX_LISTED_PATHS);
        conflicts.push(Conflict {
            severity: max_sev,
            keys: keys.into_iter().map(|k| k.to_string()).collect(),
            paths: conflict_paths,
            total_paths: total,
            high_paths: high,
            mid_paths: mid,
            low_paths: low,
            identical_paths,
            identical,
        });
    }
    conflicts.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| b.total_paths.cmp(&a.total_paths))
            .then_with(|| a.keys.cmp(&b.keys))
    });

    let mut max_sev: HashMap<String, u8> = HashMap::new();
    for c in &conflicts {
        for k in &c.keys {
            let e = max_sev.entry(k.clone()).or_insert(0);
            if c.severity > *e {
                *e = c.severity;
            }
        }
    }
    ConflictIndex {
        conflicts,
        max_sev,
        identical_total,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("l4d2mm_conflict_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    struct TestAddon {
        key: String,
        path: PathBuf,
        files: Vec<String>,
    }

    /// Write a real VPK with the given `(internal path, bytes)` entries and derive its file list.
    fn addon(dir: &Path, key: &str, files: &[(&str, &[u8])]) -> TestAddon {
        let mut entries: Vec<(String, String, String, Vec<u8>)> = Vec::new();
        for (full, data) in files {
            let (d, f) = match full.rfind('/') {
                Some(i) => (&full[..i], &full[i + 1..]),
                None => (" ", *full),
            };
            let (stem, ext) = match f.rfind('.') {
                Some(i) => (&f[..i], &f[i + 1..]),
                None => (f, ""),
            };
            entries.push((d.to_string(), stem.to_string(), ext.to_string(), data.to_vec()));
        }
        entries.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)).then_with(|| a.1.cmp(&b.1)));
        let refs: Vec<(&str, &str, &str, &[u8])> = entries
            .iter()
            .map(|(d, n, e, b)| (d.as_str(), n.as_str(), e.as_str(), b.as_slice()))
            .collect();
        let bytes = crate::vpk::build_test_vpk(&refs);
        let path = dir.join(key);
        std::fs::write(&path, bytes).unwrap();
        let mut list: Vec<String> = refs
            .iter()
            .map(|(d, n, e, _)| {
                let base = if d.trim().is_empty() {
                    n.to_string()
                } else {
                    format!("{}/{}", d.trim_end_matches('/'), n)
                };
                if e.is_empty() {
                    base
                } else {
                    format!("{}.{}", base, e)
                }
                .to_ascii_lowercase()
            })
            .collect();
        list.sort();
        list.dedup();
        TestAddon {
            key: key.to_string(),
            path,
            files: list,
        }
    }

    fn cands(list: &[TestAddon]) -> Vec<Candidate<'_>> {
        list.iter()
            .map(|a| Candidate {
                key: a.key.as_str(),
                vpk: a.path.as_path(),
                files: a.files.as_slice(),
            })
            .collect()
    }

    #[test]
    fn severity_buckets() {
        assert_eq!(severity_of("scripts/population.txt"), 3);
        assert_eq!(severity_of("scripts/vscripts/x.nut"), 3);
        assert_eq!(severity_of("missions/c1m1.txt"), 3);
        assert_eq!(severity_of("models/weapons/v_rifle.mdl"), 2);
        assert_eq!(severity_of("particles/x.pcf"), 2);
        assert_eq!(severity_of("materials/a.vmt"), 1);
        assert_eq!(severity_of("sound/a.wav"), 1);
        assert_eq!(severity_of("resource/closecaption_english.txt"), 1);
    }

    #[test]
    fn ignore_rule_wildcards_match_fireaxe_semantics() {
        let cases: &[(&str, &str, bool)] = &[
            (r" ./\Materials\hud.vtf ", "MATERIALS/hud.vtf", true),
            ("materials/hud.vtf", "materials/hud.vtf.bak", false),
            ("scripts/talker/", "scripts/talker/a/b.txt", true),
            ("scripts/talker/*", "scripts/talker/a/b.txt", true),
            ("scripts/talker/**", "scripts/talker/b.txt", true),
            ("scripts/talker/", "scripts/talker2/a.txt", false),
            ("*.bik", r"Media\INTRO.BIK", true),
            ("sound/player/*/death_*.wav", "sound/player/a/death_1.wav", true),
            ("**/*.vmt", "glass.vmt", true),
            ("**/*.vmt", "a/b/glass.vmt", true),
            ("models/**/a?.mdl", "models/a1.mdl", true),
            ("models/**/a?.mdl", "models/aa/b/a1.mdl", true),
            ("models/**/a?.mdl", "models/ba1.mdl", false),
            ("*.bik", "movies/a.bik.bak", false),
            ("models/survivors/*", "models/survivors/a/b.mdl", true),
            ("*", "a/b", true),
            ("a?c", "abc", true),
            ("a?c", "a/c", false),
            ("a?c", "abbc", false),
            (" # *", "# *", false),
            (" ", "", false),
        ];
        for (rule, path, expected) in cases {
            assert_eq!(
                IgnoreRules::new([*rule]).should_ignore(path),
                *expected,
                "rule {:?} on {:?}",
                rule,
                path
            );
        }
    }

    #[test]
    fn rule_normalisation_dedupes_and_drops_comments() {
        let rules = normalize_rules([" A\\B ", "# note", "a/b", "./models/", "", "  "]);
        assert_eq!(rules, vec!["A/B".to_string(), "models/".to_string()]);
        assert_eq!(path_text(" ./Materials\\hud.vtf "), "Materials/hud.vtf");
        assert_eq!(path_text("///a//b"), "a//b");
    }

    #[test]
    fn rule_files_load_txt_except_readme() {
        let dir = tmp_dir("rulefiles");
        std::fs::write(dir.join("rules.TXT"), " A\\B \n# note\na/b\n./models/\n").unwrap();
        std::fs::write(dir.join("README.txt"), "*").unwrap();
        std::fs::write(dir.join("notes.md"), "ignored/").unwrap();
        let rules = IgnoreRules::new(load_rule_files(&dir));
        assert!(rules.should_ignore("a/b"));
        assert!(rules.should_ignore("models/x/y.vmt"));
        assert!(!rules.should_ignore("anything/else"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn common_boilerplate_files_never_conflict() {
        let dir = tmp_dir("common");
        let a = addon(
            &dir,
            "a.vpk",
            &[
                ("addoninfo.txt", b"title A"),
                ("addoninfo.jpg", b"img-a"),
                ("sound/sound.cache", b"a"),
                ("scripts/vscripts/director_base_addon.nut", b"a"),
                ("materials/a.vmt", b"A"),
            ],
        );
        let b = addon(
            &dir,
            "b.vpk",
            &[
                ("addoninfo.txt", b"title B"),
                ("addoninfo.jpg", b"img-b"),
                ("sound/sound.cache", b"b"),
                ("scripts/vscripts/director_base_addon.nut", b"b"),
                ("materials/b.vmt", b"B"),
            ],
        );
        let idx = analyze(&cands(&[a, b]), &ConflictConfig::default());
        assert!(idx.is_empty());
        assert_eq!(idx.identical_total, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn identical_content_is_not_a_conflict_but_different_content_is() {
        let dir = tmp_dir("content");
        let a = addon(
            &dir,
            "a.vpk",
            &[
                ("scripts/shared.txt", b"same script"),
                ("materials/same.vmt", b"\x00\x01\x02same"),
                ("materials/x.vmt", b"aaa"),
                ("materials/only_diff.vmt", b"A"),
                ("models/x.mdl", b"model-a"),
            ],
        );
        let b = addon(
            &dir,
            "b.vpk",
            &[
                ("scripts/shared.txt", b"same script"),
                ("materials/same.vmt", b"\x00\x01\x02same"),
                ("materials/x.vmt", b"bbb"),
                ("materials/only_diff.vmt", b"B"),
                ("models/x.mdl", b"model-b"),
            ],
        );
        let idx = analyze(&cands(&[a, b]), &ConflictConfig::default());
        assert_eq!(idx.conflicts.len(), 1);
        let c = &idx.conflicts[0];
        assert_eq!(c.keys, vec!["a.vpk".to_string(), "b.vpk".to_string()]);
        assert_eq!(c.total_paths, 3);
        assert_eq!(c.identical_paths, 2);
        assert_eq!(c.identical, vec!["materials/same.vmt".to_string(), "scripts/shared.txt".to_string()]);
        assert_eq!(idx.identical_total, 2);
        assert_eq!((c.high_paths, c.mid_paths, c.low_paths), (0, 1, 2));
        assert_eq!(c.severity, 2);
        assert_eq!(c.paths[0].path, "models/x.mdl");
        assert_eq!(c.paths[0].status, ContentStatus::Different);
        assert!(c.paths.iter().all(|p| p.path != "scripts/shared.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn equal_directory_crc_but_different_bytes_still_conflicts() {
        // The synthetic VPK builder uses the byte sum as CRC: "ab" and "ba" share size + CRC.
        let dir = tmp_dir("crc");
        let a = addon(&dir, "a.vpk", &[("materials/x.vmt", b"ab")]);
        let b = addon(&dir, "b.vpk", &[("materials/x.vmt", b"ba")]);
        let idx = analyze(&cands(&[a, b]), &ConflictConfig::default());
        assert_eq!(idx.conflicts.len(), 1);
        assert_eq!(idx.conflicts[0].paths[0].status, ContentStatus::Different);
        assert_eq!(idx.conflicts[0].identical_paths, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_addon_ignores_and_global_rules_remove_owners() {
        let dir = tmp_dir("ignores");
        let a = addon(
            &dir,
            "a.vpk",
            &[
                ("materials/x.vmt", b"a"),
                ("materials/y.vmt", b"a"),
                ("scripts/s.txt", b"a"),
            ],
        );
        let b = addon(
            &dir,
            "b.vpk",
            &[
                ("materials/x.vmt", b"b"),
                ("materials/y.vmt", b"b"),
                ("scripts/s.txt", b"b"),
            ],
        );
        let pair = [a, b];
        let all = cands(&pair);
        // x ignored for a: only b ships it now; scripts/* covered by a global rule; y remains.
        let mut cfg = ConflictConfig::default();
        cfg.ignored_files.insert("a.vpk".to_string(), HashSet::from(["materials/x.vmt".to_string()]));
        cfg.rules = IgnoreRules::new(["scripts/*"]);
        let idx = analyze(&all, &cfg);
        assert_eq!(idx.conflicts.len(), 1);
        let c = &idx.conflicts[0];
        assert_eq!(c.total_paths, 1);
        assert_eq!(c.paths[0].path, "materials/y.vmt");

        // Ignoring an addon entirely leaves a single participant -> no conflicts.
        let mut cfg2 = ConflictConfig::default();
        cfg2.ignored_addons.insert("b.vpk".to_string());
        assert!(analyze(&all, &cfg2).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn identical_only_group_is_dropped() {
        let dir = tmp_dir("identical_only");
        let a = addon(&dir, "a.vpk", &[("materials/same.vmt", b"x"), ("materials/diff.vmt", b"1")]);
        let b = addon(&dir, "b.vpk", &[("materials/same.vmt", b"x"), ("materials/diff.vmt", b"2")]);
        let idx = analyze(&cands(&[a, b]), &ConflictConfig::default());
        assert_eq!(idx.conflicts.len(), 1);
        assert_eq!(idx.conflicts[0].total_paths, 1);
        assert_eq!(idx.conflicts[0].identical_paths, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_vpk_counts_as_conflict() {
        let dir = tmp_dir("unreadable");
        let d = addon(&dir, "d.vpk", &[("scripts/a.txt", b"x")]);
        let files = vec!["scripts/a.txt".to_string()];
        let gone = Candidate {
            key: "gone.vpk",
            vpk: Path::new("Z:/l4d2mm_missing_dir/missing.vpk"),
            files: &files,
        };
        let present = Candidate {
            key: d.key.as_str(),
            vpk: d.path.as_path(),
            files: d.files.as_slice(),
        };
        let idx = analyze(&[gone, present], &ConflictConfig::default());
        assert_eq!(idx.conflicts.len(), 1);
        assert_eq!(idx.conflicts[0].total_paths, 1);
        assert_eq!(idx.conflicts[0].paths[0].status, ContentStatus::Unreadable);
        assert_eq!(idx.conflicts[0].severity, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn grouped_by_addon_set_and_sorted_by_severity() {
        let dir = tmp_dir("groups");
        let a = addon(
            &dir,
            "a.vpk",
            &[("scripts/pop.txt", b"a"), ("materials/ab.vmt", b"a"), ("materials/all.vmt", b"a")],
        );
        let b = addon(
            &dir,
            "b.vpk",
            &[("scripts/pop.txt", b"b"), ("materials/ab.vmt", b"b"), ("materials/all.vmt", b"b")],
        );
        let c = addon(&dir, "c.vpk", &[("materials/all.vmt", b"c")]);
        let idx = analyze(&cands(&[a, b, c]), &ConflictConfig::default());
        assert_eq!(idx.conflicts.len(), 2);
        assert_eq!(idx.conflicts[0].keys, vec!["a.vpk", "b.vpk"]);
        assert_eq!(idx.conflicts[0].severity, 3);
        assert_eq!(idx.conflicts[0].total_paths, 2);
        assert_eq!(idx.conflicts[1].keys.len(), 3);
        assert_eq!(idx.conflicts[1].total_paths, 1);
        assert_eq!(idx.max_sev.get("c.vpk"), Some(&1));
        assert_eq!(idx.max_sev.get("a.vpk"), Some(&3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_overlap_means_no_conflict() {
        let dir = tmp_dir("none");
        let a = addon(&dir, "a.vpk", &[("materials/a.vmt", b"a")]);
        let b = addon(&dir, "b.vpk", &[("materials/b.vmt", b"b")]);
        let idx = analyze(&cands(&[a, b]), &ConflictConfig::default());
        assert!(idx.is_empty());
        assert!(idx.max_sev.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_list_is_capped_but_total_is_exact() {
        let dir = tmp_dir("cap");
        let n = MAX_LISTED_PATHS + 25;
        let names: Vec<String> = (0..n).map(|i| format!("materials/f{:04}.vmt", i)).collect();
        let mut fa: Vec<(String, Vec<u8>)> = Vec::new();
        let mut fb: Vec<(String, Vec<u8>)> = Vec::new();
        for name in &names {
            fa.push((name.clone(), b"aaaa".to_vec()));
            fb.push((name.clone(), b"bbbb".to_vec()));
        }
        let ra: Vec<(&str, &[u8])> = fa.iter().map(|(k, v)| (k.as_str(), v.as_slice())).collect();
        let rb: Vec<(&str, &[u8])> = fb.iter().map(|(k, v)| (k.as_str(), v.as_slice())).collect();
        let a = addon(&dir, "a.vpk", &ra);
        let b = addon(&dir, "b.vpk", &rb);
        let idx = analyze(&cands(&[a, b]), &ConflictConfig::default());
        assert_eq!(idx.conflicts.len(), 1);
        let c = &idx.conflicts[0];
        assert_eq!(c.total_paths, n);
        assert_eq!(c.paths.len(), MAX_LISTED_PATHS);
        assert_eq!(c.identical_paths, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
