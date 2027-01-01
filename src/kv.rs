//! Minimal Valve KeyValues (text VDF) parser, plus the `addoninfo.txt` model.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq)]
pub enum Kv {
    Str(String),
    Block(Vec<(String, Kv)>),
}

impl Kv {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Kv::Str(s) => Some(s),
            Kv::Block(_) => None,
        }
    }

    pub fn as_block(&self) -> Option<&[(String, Kv)]> {
        match self {
            Kv::Block(v) => Some(v),
            Kv::Str(_) => None,
        }
    }

    /// Case-insensitive lookup inside a block.
    pub fn get(&self, key: &str) -> Option<&Kv> {
        self.as_block()?
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(|v| v.as_str())
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    LBrace,
    RBrace,
    Str(String),
}

fn tokenize(text: &str) -> Vec<Tok> {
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
        if c == '{' {
            toks.push(Tok::LBrace);
            i += 1;
            continue;
        }
        if c == '}' {
            toks.push(Tok::RBrace);
            i += 1;
            continue;
        }
        if c == '"' {
            i += 1;
            let mut s = String::new();
            while i < n {
                let ch = chars[i];
                if ch == '\\' && i + 1 < n {
                    let nx = chars[i + 1];
                    match nx {
                        '"' => {
                            s.push('"');
                            i += 2;
                        }
                        '\\' => {
                            s.push('\\');
                            i += 2;
                        }
                        'n' => {
                            s.push('\n');
                            i += 2;
                        }
                        't' => {
                            s.push('\t');
                            i += 2;
                        }
                        // Keep unknown escapes verbatim (e.g. `workshop\123.vpk`).
                        _ => {
                            s.push('\\');
                            s.push(nx);
                            i += 2;
                        }
                    }
                    continue;
                }
                if ch == '"' {
                    i += 1;
                    break;
                }
                s.push(ch);
                i += 1;
            }
            toks.push(Tok::Str(s));
            continue;
        }
        let mut s = String::new();
        while i < n {
            let ch = chars[i];
            if ch.is_whitespace() || ch == '{' || ch == '}' || ch == '"' {
                break;
            }
            if ch == '/' && i + 1 < n && chars[i + 1] == '/' {
                break;
            }
            s.push(ch);
            i += 1;
        }
        if !s.is_empty() {
            toks.push(Tok::Str(s));
        }
    }
    toks
}

fn is_conditional(s: &str) -> bool {
    s.starts_with('[') && s.ends_with(']')
}

fn parse_pairs(toks: &[Tok], i: &mut usize, in_block: bool) -> Vec<(String, Kv)> {
    let mut out = Vec::new();
    while *i < toks.len() {
        match &toks[*i] {
            Tok::RBrace => {
                *i += 1;
                if in_block {
                    break;
                }
            }
            Tok::LBrace => {
                *i += 1;
            }
            Tok::Str(k) => {
                if is_conditional(k) {
                    *i += 1;
                    continue;
                }
                let key = k.clone();
                *i += 1;
                while *i < toks.len() {
                    match &toks[*i] {
                        Tok::Str(s) if is_conditional(s) => {
                            // Only skip a conditional here if an actual value / block follows it.
                            let next = toks.get(*i + 1);
                            let value_follows = matches!(next, Some(Tok::Str(v)) if !is_conditional(v))
                                || matches!(next, Some(Tok::LBrace));
                            if value_follows {
                                *i += 1;
                            } else {
                                break;
                            }
                        }
                        _ => break,
                    }
                }
                if *i >= toks.len() {
                    out.push((key, Kv::Str(String::new())));
                    break;
                }
                match &toks[*i] {
                    Tok::LBrace => {
                        *i += 1;
                        let children = parse_pairs(toks, i, true);
                        out.push((key, Kv::Block(children)));
                    }
                    Tok::Str(v) => {
                        let v = v.clone();
                        *i += 1;
                        out.push((key, Kv::Str(v)));
                    }
                    Tok::RBrace => {
                        out.push((key, Kv::Str(String::new())));
                        *i += 1;
                        if in_block {
                            break;
                        }
                    }
                }
            }
        }
    }
    out
}

/// Parse a KeyValues text into a list of top-level pairs.
pub fn parse(text: &str) -> Vec<(String, Kv)> {
    let toks = tokenize(text);
    let mut i = 0usize;
    parse_pairs(&toks, &mut i, false)
}

fn content_label(suffix: &str) -> String {
    match suffix.to_ascii_lowercase().as_str() {
        "campaign" => "战役".to_string(),
        "map" => "地图".to_string(),
        "skin" => "皮肤".to_string(),
        "weapon" => "武器".to_string(),
        "bossinfected" => "感染者".to_string(),
        "melee" => "近战".to_string(),
        "music" => "音乐".to_string(),
        "sound" => "音效".to_string(),
        "survivor" => "幸存者".to_string(),
        "script" | "scripts" => "脚本".to_string(),
        "ui" => "界面".to_string(),
        _ => suffix.to_string(),
    }
}

/// Parsed `addoninfo.txt` of a VPK addon.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AddonInfo {
    pub title: String,
    pub author: String,
    pub version: String,
    pub tagline: String,
    pub description: String,
    pub app_id: String,
    pub content_flags: Vec<String>,
}

impl AddonInfo {
    pub fn from_text(text: &str) -> AddonInfo {
        let pairs = parse(text);
        Self::from_pairs(&pairs)
    }

    pub fn from_pairs(pairs: &[(String, Kv)]) -> AddonInfo {
        let mut root: &[(String, Kv)] = pairs;
        if let Some((_, Kv::Block(children))) = pairs
            .iter()
            .find(|(k, v)| k.eq_ignore_ascii_case("AddonInfo") && matches!(v, Kv::Block(_)))
        {
            root = children;
        } else if let Some((_, Kv::Block(children))) = pairs.iter().find(|(_, v)| matches!(v, Kv::Block(_)))
        {
            root = children;
        }
        let mut info = AddonInfo::default();
        for (k, v) in root {
            let Some(val) = v.as_str() else { continue };
            let key = k.to_ascii_lowercase();
            let val_trim = val.trim();
            match key.as_str() {
                "addontitle" => info.title = val_trim.to_string(),
                "addonauthor" => info.author = val_trim.to_string(),
                "addonversion" => info.version = val_trim.to_string(),
                "addontagline" => info.tagline = val_trim.to_string(),
                "addondescription" => info.description = val.trim().to_string(),
                "addonsteamappid" => info.app_id = val_trim.to_string(),
                _ => {
                    if let Some(suffix) = key.strip_prefix("addoncontent_") {
                        let on = !val_trim.is_empty() && val_trim != "0";
                        if on {
                            info.content_flags.push(content_label(suffix));
                        }
                    }
                }
            }
        }
        let mut flags = Vec::new();
        for f in info.content_flags.drain(..) {
            if !flags.contains(&f) {
                flags.push(f);
            }
        }
        info.content_flags = flags;
        info
    }

    /// Display tags derived from `addonContent_*` flags and `addonTagline`.
    pub fn tags(&self) -> Vec<String> {
        let mut tags = self.content_flags.clone();
        let tagline = self.tagline.trim();
        if !tagline.is_empty() && tagline.chars().count() <= 32 && !tags.iter().any(|t| t == tagline) {
            tags.push(tagline.to_string());
        }
        tags
    }

    pub fn is_empty(&self) -> bool {
        self.title.is_empty()
            && self.author.is_empty()
            && self.version.is_empty()
            && self.description.is_empty()
            && self.content_flags.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_addoninfo_with_comments_and_unquoted_numbers() {
        let text = r#"
"AddonInfo"
{
    addonSteamAppID        550
    addontitle              "EFT MP153（Replace SPAS-12）"
    addonversion            "1.0"
    addontagline            "Weapons"
    addonauthor             "逝去的十月"
    addonDescription        "改装ing // not a comment inside quotes"
    addonContent_Campaign  0 // comment
    addonContent_weapon    1
    addonContent_Melee     1
}
"#;
        let info = AddonInfo::from_text(text);
        assert_eq!(info.title, "EFT MP153（Replace SPAS-12）");
        assert_eq!(info.author, "逝去的十月");
        assert_eq!(info.version, "1.0");
        assert_eq!(info.tagline, "Weapons");
        assert_eq!(info.description, "改装ing // not a comment inside quotes");
        assert_eq!(info.app_id, "550");
        assert_eq!(info.content_flags, vec!["武器", "近战"]);
        let tags = info.tags();
        assert!(tags.contains(&"武器".to_string()));
        assert!(tags.contains(&"Weapons".to_string()));
    }

    #[test]
    fn addonlist_style_keys_keep_backslashes() {
        let text = "\"AddonList\"\n{\n\t\"workshop\\2778745349.vpk\"\t\t\"0\"\n\t\"a\\\"b.vpk\"\t\"1\"\n}\n";
        let pairs = parse(text);
        let block = pairs[0].1.as_block().unwrap();
        assert_eq!(block[0].0, "workshop\\2778745349.vpk");
        assert_eq!(block[0].1.as_str(), Some("0"));
        assert_eq!(block[1].0, "a\"b.vpk");
    }

    #[test]
    fn escapes_and_conditionals() {
        let text = "\"Root\" { \"k\" \"line1\\nline2\" [$WIN32] \"p\" \"[x]\" }";
        let pairs = parse(text);
        let block = pairs[0].1.as_block().unwrap();
        assert_eq!(block[0].1.as_str(), Some("line1\nline2"));
        assert_eq!(block[1].1.as_str(), Some("[x]"));
    }
}
