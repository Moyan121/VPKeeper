//! Minimal VPK reader: parses the header + directory tree and can extract single
//! entries (we only need `addoninfo.txt` / embedded preview images).

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const VPK_SIGNATURE: u32 = 0x55aa_1234;
pub const EMBEDDED_ARCHIVE_INDEX: u16 = 0x7fff;
const MAX_TREE_SIZE: u32 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct VpkEntry {
    pub ext: String,
    /// `" "` means archive root.
    pub path: String,
    pub name: String,
    pub crc: u32,
    pub archive_index: u16,
    pub offset: u32,
    pub length: u32,
    pub preload: Vec<u8>,
}

impl VpkEntry {
    pub fn full_name(&self) -> String {
        let base = if self.path.trim().is_empty() {
            self.name.clone()
        } else {
            format!("{}/{}", self.path.trim_end_matches('/'), self.name)
        };
        if self.ext.is_empty() {
            base
        } else {
            format!("{}.{}", base, self.ext)
        }
    }
}

#[derive(Debug, Clone)]
pub struct Vpk {
    pub path: PathBuf,
    pub version: u32,
    pub tree_size: u32,
    /// Absolute file offset where the embedded data section starts.
    pub data_start: u64,
    pub entries: Vec<VpkEntry>,
}

fn rd_u32(buf: &[u8], pos: usize) -> Option<u32> {
    buf.get(pos..pos + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn rd_u16(buf: &[u8], pos: usize) -> Option<u16> {
    buf.get(pos..pos + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
}

/// Read a NUL-terminated string starting at `pos`, advancing `pos` past the NUL.
fn rd_cstr(buf: &[u8], pos: &mut usize) -> Option<String> {
    let start = *pos;
    let rel = buf.get(start..)?.iter().position(|&b| b == 0)?;
    let s = String::from_utf8_lossy(&buf[start..start + rel]).into_owned();
    *pos = start + rel + 1;
    Some(s)
}

impl Vpk {
    /// Open a VPK and parse its directory tree. Only the header + tree are read.
    pub fn open(path: &Path) -> Result<Vpk, String> {
        let file = File::open(path).map_err(|e| format!("无法打开文件: {}", e))?;
        let mut reader = BufReader::new(file);

        let mut head = [0u8; 12];
        reader
            .read_exact(&mut head)
            .map_err(|e| format!("读取 VPK 头失败: {}", e))?;
        let sig = rd_u32(&head, 0).unwrap();
        if sig != VPK_SIGNATURE {
            return Err(format!("不是 VPK 文件 (签名 0x{:08X})", sig));
        }
        let version = rd_u32(&head, 4).unwrap();
        let tree_size = rd_u32(&head, 8).unwrap();
        let header_size: u64 = match version {
            1 => 12,
            2 => {
                let mut extra = [0u8; 16];
                reader
                    .read_exact(&mut extra)
                    .map_err(|e| format!("读取 VPK v2 头失败: {}", e))?;
                28
            }
            other => return Err(format!("不支持的 VPK 版本 {}", other)),
        };
        if tree_size == 0 || tree_size > MAX_TREE_SIZE {
            return Err(format!("VPK 目录树大小异常: {}", tree_size));
        }

        let mut tree = vec![0u8; tree_size as usize];
        reader
            .read_exact(&mut tree)
            .map_err(|e| format!("读取 VPK 目录树失败: {}", e))?;

        let entries = parse_tree(&tree)?;
        Ok(Vpk {
            path: path.to_path_buf(),
            version,
            tree_size,
            data_start: header_size + tree_size as u64,
            entries,
        })
    }

    /// Case-insensitive lookup of a file stored at the archive root (`" "` path).
    pub fn find_root(&self, base: &str, ext: &str) -> Option<&VpkEntry> {
        let direct = self.entries.iter().find(|e| {
            e.path.trim().is_empty() && e.name.eq_ignore_ascii_case(base) && e.ext.eq_ignore_ascii_case(ext)
        });
        direct.or_else(|| {
            self.entries.iter().find(|e| {
                e.name.eq_ignore_ascii_case(base) && e.ext.eq_ignore_ascii_case(ext) && e.path.trim().is_empty()
            })
        })
    }

    /// Lookup by full internal path such as `addoninfo.txt` or `resource/foo.txt`.
    pub fn find(&self, full_path: &str) -> Option<&VpkEntry> {
        let needle = full_path.replace('\\', "/");
        self.entries
            .iter()
            .find(|e| e.full_name().eq_ignore_ascii_case(&needle))
    }

    /// Read the bytes of an entry.
    pub fn read_entry(&self, entry: &VpkEntry) -> Result<Vec<u8>, String> {
        if entry.length == 0 {
            return Ok(entry.preload.clone());
        }
        let mut out = Vec::with_capacity(entry.length as usize + entry.preload.len());
        out.extend_from_slice(&entry.preload);
        let mut file = File::open(&self.path).map_err(|e| format!("无法打开文件: {}", e))?;
        let (start, len) = if entry.archive_index == EMBEDDED_ARCHIVE_INDEX {
            (self.data_start + entry.offset as u64, entry.length)
        } else {
            let archive = archive_path(&self.path, entry.archive_index)
                .ok_or_else(|| format!("无法定位外部 VPK 分卷 {}", entry.archive_index))?;
            let mut f = File::open(&archive).map_err(|e| format!("无法打开分卷 {}: {}", archive.display(), e))?;
            f.seek(SeekFrom::Start(entry.offset as u64))
                .map_err(|e| format!("分卷定位失败: {}", e))?;
            let mut data = vec![0u8; entry.length as usize];
            f.read_exact(&mut data).map_err(|e| format!("读取分卷失败: {}", e))?;
            out.extend_from_slice(&data);
            return Ok(out);
        };
        file.seek(SeekFrom::Start(start)).map_err(|e| format!("定位数据失败: {}", e))?;
        let mut data = vec![0u8; len as usize];
        file.read_exact(&mut data).map_err(|e| format!("读取数据失败: {}", e))?;
        out.extend_from_slice(&data);
        Ok(out)
    }

    /// Read `addoninfo.txt` from the archive root, if present.
    pub fn read_addoninfo_text(&self) -> Option<String> {
        let entry = self.find_root("addoninfo", "txt")?;
        let bytes = self.read_entry(entry).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }
}

fn archive_path(vpk_path: &Path, archive_index: u16) -> Option<PathBuf> {
    let stem = vpk_path.file_stem()?.to_string_lossy().into_owned();
    let dir = vpk_path.parent()?;
    let name = if archive_index == 0 {
        format!("{}_dir.vpk", stem)
    } else {
        format!("{}_{:03}.vpk", stem, archive_index)
    };
    Some(dir.join(name))
}

fn parse_tree(tree: &[u8]) -> Result<Vec<VpkEntry>, String> {
    let mut pos = 0usize;
    let mut entries = Vec::new();
    loop {
        let ext = rd_cstr(tree, &mut pos).ok_or("VPK 目录树在扩展名处截断")?;
        if ext.is_empty() {
            break;
        }
        loop {
            let path = rd_cstr(tree, &mut pos).ok_or("VPK 目录树在路径处截断")?;
            if path.is_empty() {
                break;
            }
            loop {
                let name = rd_cstr(tree, &mut pos).ok_or("VPK 目录树在文件名处截断")?;
                if name.is_empty() {
                    break;
                }
                if pos + 18 > tree.len() {
                    return Err("VPK 目录项被截断".to_string());
                }
                let crc = rd_u32(tree, pos).unwrap();
                let preload_bytes = rd_u16(tree, pos + 4).unwrap() as usize;
                let archive_index = rd_u16(tree, pos + 6).unwrap();
                let offset = rd_u32(tree, pos + 8).unwrap();
                let length = rd_u32(tree, pos + 12).unwrap();
                let terminator = rd_u16(tree, pos + 16).unwrap();
                if terminator != 0xffff {
                    return Err(format!("VPK 目录项终止符异常 ({:#x})", terminator));
                }
                pos += 18;
                if pos + preload_bytes > tree.len() {
                    return Err("VPK 预载数据被截断".to_string());
                }
                let preload = tree[pos..pos + preload_bytes].to_vec();
                pos += preload_bytes;
                entries.push(VpkEntry {
                    ext: ext.clone(),
                    path: path.clone(),
                    name: name.clone(),
                    crc,
                    archive_index,
                    offset,
                    length,
                    preload,
                });
            }
        }
    }
    Ok(entries)
}

/// Build a synthetic single-entry VPK (version 1, embedded data) for tests.
#[cfg(test)]
pub fn build_test_vpk(files: &[(&str, &str, &str, &[u8])]) -> Vec<u8> {
    // files: (dir, name, ext, data)
    let mut tree = Vec::new();
    let mut data = Vec::new();
    // group by ext/path/name as given (caller keeps them ordered)
    let mut i = 0usize;
    while i < files.len() {
        let ext = files[i].2;
        tree.extend_from_slice(ext.as_bytes());
        tree.push(0);
        while i < files.len() && files[i].2 == ext {
            let path = files[i].0;
            tree.extend_from_slice(path.as_bytes());
            tree.push(0);
            while i < files.len() && files[i].2 == ext && files[i].0 == path {
                let (_, name, _, bytes) = files[i];
                tree.extend_from_slice(name.as_bytes());
                tree.push(0);
                let offset = data.len() as u32;
                let crc: u32 = bytes.iter().fold(0u32, |a, b| a.wrapping_add(*b as u32));
                tree.extend_from_slice(&crc.to_le_bytes());
                tree.extend_from_slice(&0u16.to_le_bytes());
                tree.extend_from_slice(&EMBEDDED_ARCHIVE_INDEX.to_le_bytes());
                tree.extend_from_slice(&offset.to_le_bytes());
                tree.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                tree.extend_from_slice(&0xffffu16.to_le_bytes());
                data.extend_from_slice(bytes);
                i += 1;
            }
            tree.push(0);
        }
        tree.push(0);
    }
    tree.push(0);
    let mut out = Vec::new();
    out.extend_from_slice(&VPK_SIGNATURE.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&(tree.len() as u32).to_le_bytes());
    out.extend_from_slice(&tree);
    out.extend_from_slice(&data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synthetic_vpk_and_extracts_addoninfo() {
        let info = "\"AddonInfo\" { addontitle \"测试\" addonversion \"1.0\" addonauthor \"tester\" }";
        let vpk_bytes = build_test_vpk(&[
            (" ", "addoninfo", "txt", info.as_bytes()),
            ("materials/models", "foo", "vmt", b"12345"),
        ]);
        let dir = std::env::temp_dir().join(format!("vpk_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("test.vpk");
        std::fs::write(&p, &vpk_bytes).unwrap();
        let vpk = Vpk::open(&p).unwrap();
        assert_eq!(vpk.entries.len(), 2);
        assert_eq!(vpk.read_addoninfo_text().unwrap(), info);
        let e = vpk.find("materials/models/foo.vmt").unwrap();
        assert_eq!(vpk.read_entry(e).unwrap(), b"12345");
        assert!(vpk.find_root("addoninfo", "txt").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_non_vpk() {
        let p = std::env::temp_dir().join("not_a_vpk.bin");
        std::fs::write(&p, b"hello world, definitely not a vpk").unwrap();
        assert!(Vpk::open(&p).is_err());
        let _ = std::fs::remove_file(&p);
    }
}
