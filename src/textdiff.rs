//! Text loading and line diff for comparing an internal file across two addons, ported from
//! FireAxe Next's `VpkConflictTextDiff`: text-extension filter, 256 KB / 5000 line limits,
//! UTF-8 + UTF-16 BOM decoding, and an LCS alignment using one score row and one direction
//! bit per (left, right) line pair.

use std::collections::HashMap;
use std::path::Path;

use crate::vpk::Vpk;

/// Maximum text size per side (matches FireAxe).
pub const MAX_BYTES: usize = 256 * 1024;
/// Maximum line count per side (matches FireAxe).
pub const MAX_LINES: usize = 5000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    /// Same line on both sides.
    Same,
    /// Both sides present but different, aligned inside a mismatch run.
    Changed,
    /// Only the left side has this line.
    Removed,
    /// Only the right side has this line.
    Added,
}

/// One display row of the side-by-side diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRow {
    pub kind: DiffKind,
    /// 1-based line number on the left (None = empty cell).
    pub left_no: Option<usize>,
    pub left: String,
    /// 1-based line number on the right (None = empty cell).
    pub right_no: Option<usize>,
    pub right: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextError {
    FileTooLarge,
    TooManyLines,
    UnsupportedEncoding,
    UnsupportedFile,
    ReadFailed(String),
}

impl TextError {
    pub fn message(&self) -> String {
        match self {
            TextError::FileTooLarge => format!("文件超过 {} KB，无法比较文本", MAX_BYTES / 1024),
            TextError::TooManyLines => format!("超过 {} 行，无法比较文本", MAX_LINES),
            TextError::UnsupportedEncoding => "不是受支持的文本编码（UTF-8 / UTF-16）".to_string(),
            TextError::UnsupportedFile => "该类型文件不支持文本对比".to_string(),
            TextError::ReadFailed(e) => format!("读取失败: {}", e),
        }
    }
}

/// Whether this internal path is a text file type FireAxe supports comparing
/// (`txt cfg vmt res nut vdf kv ini json xml`).
pub fn supports(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "txt" | "cfg" | "vmt" | "res" | "nut" | "vdf" | "kv" | "ini" | "json" | "xml"
    )
}

/// Read one text entry from a VPK and split it into lines.
pub fn read_lines(vpk: &Path, file: &str) -> Result<Vec<String>, TextError> {
    let v = Vpk::open(vpk).map_err(TextError::ReadFailed)?;
    let entry = v
        .find(file)
        .ok_or_else(|| TextError::ReadFailed(format!("VPK 中找不到 {}", file)))?;
    let total = entry.length as usize + entry.preload.len();
    if total > MAX_BYTES {
        return Err(TextError::FileTooLarge);
    }
    let data = v.read_entry(entry).map_err(TextError::ReadFailed)?;
    if data.len() > MAX_BYTES {
        return Err(TextError::FileTooLarge);
    }
    decode_lines(&data)
}

/// Decode UTF-8 (with or without BOM) or UTF-16 (BOM required) text and split it into lines.
pub fn decode_lines(data: &[u8]) -> Result<Vec<String>, TextError> {
    let text: String = if let Some(rest) = data.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8(rest.to_vec()).map_err(|_| TextError::UnsupportedEncoding)?
    } else if let Some(rest) = data.strip_prefix(&[0xFF, 0xFE]) {
        decode_utf16(rest, true)?
    } else if let Some(rest) = data.strip_prefix(&[0xFE, 0xFF]) {
        decode_utf16(rest, false)?
    } else {
        String::from_utf8(data.to_vec()).map_err(|_| TextError::UnsupportedEncoding)?
    };
    if text
        .chars()
        .any(|c| c == '\u{FFFD}' || (c.is_control() && !matches!(c, '\t' | '\r' | '\n')))
    {
        return Err(TextError::UnsupportedEncoding);
    }
    let lines = split_lines(&text);
    if lines.len() > MAX_LINES {
        return Err(TextError::TooManyLines);
    }
    Ok(lines)
}

fn decode_utf16(bytes: &[u8], little: bool) -> Result<String, TextError> {
    if bytes.len() % 2 != 0 {
        return Err(TextError::UnsupportedEncoding);
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| {
            if little {
                u16::from_le_bytes([c[0], c[1]])
            } else {
                u16::from_be_bytes([c[0], c[1]])
            }
        })
        .collect();
    String::from_utf16(&units).map_err(|_| TextError::UnsupportedEncoding)
}

/// Split text into lines like .NET `StringReader.ReadLine`: `\r\n`, `\r` or `\n` terminate a
/// line, and a trailing newline does not produce an extra empty line.
fn split_lines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                lines.push(std::mem::take(&mut cur));
            }
            '\n' => lines.push(std::mem::take(&mut cur)),
            other => cur.push(other),
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

fn intern<'a>(ids: &mut HashMap<&'a str, usize>, s: &'a str) -> usize {
    if let Some(&id) = ids.get(s) {
        return id;
    }
    let id = ids.len();
    ids.insert(s, id);
    id
}

/// Align two line lists with an LCS (port of FireAxe's `VpkConflictTextDiff.Align`).
pub fn diff_lines(a: &[String], b: &[String]) -> Vec<DiffRow> {
    let n = a.len();
    let m = b.len();
    let mut ids: HashMap<&str, usize> = HashMap::new();
    let left: Vec<usize> = a
        .iter()
        .map(|s| intern(&mut ids, s.as_str()))
        .collect();
    let right: Vec<usize> = b
        .iter()
        .map(|s| intern(&mut ids, s.as_str()))
        .collect();

    // One bit per (i, j): 1 = the LCS path moves down (consume a left line).
    let cells = n.saturating_mul(m);
    let mut down = vec![0u64; (cells + 63) / 64];
    let mut scores = vec![0usize; m + 1];
    for i in (0..n).rev() {
        let mut diagonal = 0usize;
        for j in (0..m).rev() {
            let below = scores[j];
            if left[i] == right[j] {
                scores[j] = diagonal + 1;
            } else if below >= scores[j + 1] {
                let idx = i * m + j;
                down[idx >> 6] |= 1u64 << (idx & 63);
            } else {
                scores[j] = scores[j + 1];
            }
            diagonal = below;
        }
    }

    let mut rows: Vec<DiffRow> = Vec::new();
    let (mut x, mut y) = (0usize, 0usize);
    while x < n || y < m {
        let (start_x, start_y) = (x, y);
        while x < n && y < m && left[x] != right[y] {
            let idx = x * m + y;
            if (down[idx >> 6] >> (idx & 63)) & 1 == 1 {
                x += 1;
            } else {
                y += 1;
            }
        }
        if x == n || y == m {
            x = n;
            y = m;
        }
        let mut sx = start_x;
        let mut sy = start_y;
        while sx < x || sy < y {
            let left_cell = if sx == x {
                (None, String::new())
            } else {
                let c = (Some(sx + 1), a[sx].clone());
                sx += 1;
                c
            };
            let right_cell = if sy == y {
                (None, String::new())
            } else {
                let c = (Some(sy + 1), b[sy].clone());
                sy += 1;
                c
            };
            let kind = match (left_cell.0.is_some(), right_cell.0.is_some()) {
                (true, true) => DiffKind::Changed,
                (true, false) => DiffKind::Removed,
                _ => DiffKind::Added,
            };
            rows.push(DiffRow {
                kind,
                left_no: left_cell.0,
                left: left_cell.1,
                right_no: right_cell.0,
                right: right_cell.1,
            });
        }
        if x < n && y < m {
            rows.push(DiffRow {
                kind: DiffKind::Same,
                left_no: Some(x + 1),
                left: a[x].clone(),
                right_no: Some(y + 1),
                right: b[y].clone(),
            });
            x += 1;
            y += 1;
        }
    }
    rows
}

/// Number of rows where the two sides differ (`Changed` + `Removed` + `Added`).
pub fn count_diff_rows(rows: &[DiffRow]) -> usize {
    rows.iter().filter(|r| r.kind != DiffKind::Same).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn supports_text_extensions_only() {
        assert!(supports("scripts/population.txt"));
        assert!(supports("materials/foo.VMT"));
        assert!(supports("scripts/vscripts/a.nut"));
        assert!(supports("resource/closecaption_english.txt"));
        assert!(!supports("models/foo.mdl"));
        assert!(!supports("materials/foo.vtf"));
        assert!(!supports("materials.v2/foo"));
        assert!(!supports("README"));
    }

    #[test]
    fn decodes_utf8_and_utf16_with_bom_and_handles_newlines() {
        assert_eq!(decode_lines(b"a\r\nb\rc\nd\n").unwrap(), lines(&["a", "b", "c", "d"]));
        assert_eq!(decode_lines(b"a\n\n").unwrap(), lines(&["a", ""]));
        assert_eq!(decode_lines(b"").unwrap(), Vec::<String>::new());
        assert_eq!(
            decode_lines(&[0xEF, 0xBB, 0xBF, b'h', b'i']).unwrap(),
            lines(&["hi"])
        );
        let mut utf16: Vec<u8> = vec![0xFF, 0xFE];
        for u in "中文\nx".encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_lines(&utf16).unwrap(), lines(&["中文", "x"]));
        // Invalid UTF-8 / control characters are rejected.
        assert_eq!(decode_lines(&[0xC3, 0x28]).unwrap_err(), TextError::UnsupportedEncoding);
        assert_eq!(decode_lines(b"a\x01b").unwrap_err(), TextError::UnsupportedEncoding);
    }

    #[test]
    fn too_many_lines_is_rejected() {
        let text = "x\n".repeat(MAX_LINES + 1);
        assert_eq!(decode_lines(text.as_bytes()).unwrap_err(), TextError::TooManyLines);
        let ok = "x\n".repeat(MAX_LINES);
        assert_eq!(decode_lines(ok.as_bytes()).unwrap().len(), MAX_LINES);
    }

    #[test]
    fn diff_identical_and_changed_lines() {
        let same = diff_lines(&lines(&["a", "b"]), &lines(&["a", "b"]));
        assert_eq!(same.len(), 2);
        assert!(same.iter().all(|r| r.kind == DiffKind::Same));
        assert_eq!(count_diff_rows(&same), 0);

        let rows = diff_lines(&lines(&["a", "b", "c"]), &lines(&["a", "x", "c"]));
        let kinds: Vec<DiffKind> = rows.iter().map(|r| r.kind).collect();
        assert_eq!(kinds, vec![DiffKind::Same, DiffKind::Changed, DiffKind::Same]);
        assert_eq!(rows[1].left_no, Some(2));
        assert_eq!(rows[1].left, "b");
        assert_eq!(rows[1].right_no, Some(2));
        assert_eq!(rows[1].right, "x");
        assert_eq!(count_diff_rows(&rows), 1);
    }

    #[test]
    fn diff_added_and_removed_lines() {
        let rows = diff_lines(&lines(&["a", "b"]), &lines(&["a", "c", "d"]));
        let kinds: Vec<DiffKind> = rows.iter().map(|r| r.kind).collect();
        assert_eq!(kinds, vec![DiffKind::Same, DiffKind::Changed, DiffKind::Added]);
        assert_eq!(rows[2].left_no, None);
        assert_eq!(rows[2].right, "d");

        let rows = diff_lines(&lines(&["a", "b", "c"]), &lines(&["a"]));
        let kinds: Vec<DiffKind> = rows.iter().map(|r| r.kind).collect();
        assert_eq!(kinds, vec![DiffKind::Same, DiffKind::Removed, DiffKind::Removed]);

        // Empty sides.
        assert_eq!(diff_lines(&[], &lines(&["x"])).len(), 1);
        assert_eq!(diff_lines(&lines(&["x"]), &[])[0].kind, DiffKind::Removed);
        assert!(diff_lines(&[], &[]).is_empty());
    }

    #[test]
    fn read_lines_reads_entry_from_vpk() {
        let dir = std::env::temp_dir().join(format!("l4d2mm_textdiff_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.vpk");
        let bytes = crate::vpk::build_test_vpk(&[("scripts", "population", "txt", b"one\ntwo\n")]);
        std::fs::write(&p, bytes).unwrap();
        assert_eq!(read_lines(&p, "scripts/population.txt").unwrap(), lines(&["one", "two"]));
        assert!(matches!(
            read_lines(&p, "scripts/missing.txt"),
            Err(TextError::ReadFailed(_))
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
