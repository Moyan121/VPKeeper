//! `addonlist.txt` reader/writer. Keys are kept verbatim (e.g. `workshop\123.vpk`)
//! so the file round-trips exactly like the game writes it.

use std::path::Path;

use crate::util::write_text_atomic;

#[derive(Debug, Clone, Default)]
pub struct AddonList {
    pub entries: Vec<(String, bool)>,
}

fn is_token_char_quoted(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut toks = Vec::new();
    if i < n && chars[i] == '\u{feff}' {
        i += 1;
    }
    while i < n {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < n && chars[i + 1] == '/' {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '{' || c == '}' {
            toks.push(c.to_string());
            i += 1;
            continue;
        }
        if c == '"' {
            i += 1;
            let mut s = String::new();
            while i < n {
                let ch = chars[i];
                if ch == '\\' && i + 1 < n {
                    // Keep the backslash verbatim (paths such as workshop\123.vpk or \\" escapes).
                    s.push(ch);
                    s.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                if ch == '"' {
                    i += 1;
                    break;
                }
                s.push(ch);
                i += 1;
            }
            toks.push(s);
            continue;
        }
        // Unquoted token
        let mut s = String::new();
        while i < n && !chars[i].is_whitespace() && chars[i] != '{' && chars[i] != '}' && chars[i] != '"' {
            s.push(chars[i]);
            i += 1;
        }
        if !s.is_empty() {
            toks.push(s);
        }
    }
    toks
}

fn unescape_key(raw: &str) -> String {
    if raw.contains("\\\"") {
        raw.replace("\\\"", "\"")
    } else {
        raw.to_string()
    }
}

impl AddonList {
    pub fn parse(text: &str) -> AddonList {
        let toks = is_token_char_quoted(text);
        let mut entries: Vec<(String, bool)> = Vec::new();
        let mut i = 0usize;
        while i + 1 < toks.len() {
            let k = &toks[i];
            let v = &toks[i + 1];
            if k == "{" || k == "}" || v == "{" || v == "}" || k == "AddonList" {
                i += 1;
                continue;
            }
            if v == "0" || v == "1" {
                let key = unescape_key(k);
                let enabled = v == "1";
                if let Some(slot) = entries.iter_mut().find(|(ek, _)| ek.eq_ignore_ascii_case(&key)) {
                    slot.1 = enabled;
                } else {
                    entries.push((key, enabled));
                }
                i += 2;
            } else {
                i += 1;
            }
        }
        AddonList { entries }
    }

    pub fn load(path: &Path) -> AddonList {
        match std::fs::read(path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                AddonList::parse(text.trim_start_matches('\u{feff}'))
            }
            Err(_) => AddonList::default(),
        }
    }

    /// Like [`AddonList::load`], but refuses a non-blank file that does not start with an
    /// `AddonList` block, so a corrupted file is never silently overwritten with fewer entries.
    pub fn load_checked(path: &Path) -> Result<AddonList, String> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let body = text.trim_start_matches('\u{feff}');
                let trimmed = body.trim_start();
                if trimmed.is_empty() {
                    return Ok(AddonList::default());
                }
                if !trimmed.to_ascii_lowercase().starts_with("\"addonlist\"")
                    && !trimmed.to_ascii_lowercase().starts_with("addonlist")
                {
                    return Err(format!(
                        "addonlist.txt 内容无法识别，为避免丢失原有条目已中止；请检查或备份后重试: {}",
                        path.display()
                    ));
                }
                Ok(AddonList::parse(body))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(AddonList::default()),
            Err(e) => Err(format!("读取 addonlist.txt 失败: {}", e)),
        }
    }

    pub fn to_text(&self) -> String {
        let mut out = String::from("\"AddonList\"\n{\n");
        for (k, v) in &self.entries {
            out.push_str(&format!("\t\"{}\"\t\t\"{}\"\n", k, if *v { 1 } else { 0 }));
        }
        out.push_str("}\n");
        out
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        write_text_atomic(path, &self.to_text()).map_err(|e| format!("写入 addonlist.txt 失败: {}", e))
    }

    pub fn get(&self, key: &str) -> Option<bool> {
        self.entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| *v)
    }

    pub fn set(&mut self, key: &str, enabled: bool) {
        if let Some(slot) = self.entries.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key)) {
            slot.1 = enabled;
        } else {
            self.entries.push((key.to_string(), enabled));
        }
    }

    pub fn remove(&mut self, key: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
        self.entries.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_game_written_addonlist() {
        let text = "\"AddonList\"\n{\n\t\"workshop\\\\2778745349.vpk\"\t\t\"0\"\n\t\"20HUD - Menu (Reupload)-1685464129.vpk\"\t\t\"1\"\n\t\"中文 名字.vpk\"\t\"1\"\n}\n";
        // Note: the raw file contains a single backslash; in this Rust literal that is "\\".
        let text = text.replace("\\\\", "\\");
        let list = AddonList::parse(&text);
        assert_eq!(list.entries.len(), 3);
        assert_eq!(list.get("workshop\\2778745349.vpk"), Some(false));
        assert_eq!(list.get("20HUD - Menu (Reupload)-1685464129.vpk"), Some(true));
        assert_eq!(list.get("中文 名字.vpk"), Some(true));
        let round = AddonList::parse(&list.to_text());
        assert_eq!(round.entries, list.entries);
    }

    #[test]
    fn checked_load_rejects_corrupted_files_and_accepts_missing_or_blank() {
        let dir = std::env::temp_dir().join(format!("l4d2mm_addonlist_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("addonlist.txt");
        // Missing and blank files are fine (fresh game folder).
        assert!(AddonList::load_checked(&p).unwrap().entries.is_empty());
        std::fs::write(&p, "\u{feff}  \r\n").unwrap();
        assert!(AddonList::load_checked(&p).unwrap().entries.is_empty());
        // A real file round-trips, BOM included.
        std::fs::write(&p, "\u{feff}\"AddonList\"\n{\n\t\"workshop\\1.vpk\"\t\"1\"\n}\n").unwrap();
        let ok = AddonList::load_checked(&p).unwrap();
        assert_eq!(ok.get("workshop\\1.vpk"), Some(true));
        // Garbage / truncated content is refused rather than parsed as empty.
        for bad in ["not an addonlist", "<html>oops</html>", "{ broken"] {
            std::fs::write(&p, bad).unwrap();
            assert!(AddonList::load_checked(&p).is_err(), "should reject {:?}", bad);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_and_remove() {
        let mut list = AddonList::parse("\"AddonList\"\n{\n\t\"a.vpk\"\t\"1\"\n}\n");
        list.set("a.vpk", false);
        list.set("b.vpk", true);
        assert_eq!(list.get("A.VPK"), Some(false));
        assert_eq!(list.get("b.vpk"), Some(true));
        assert!(list.remove("a.vpk"));
        assert_eq!(list.entries.len(), 1);
        assert!(list.to_text().contains("\t\"b.vpk\"\t\t\"1\"\n"));
    }
}
