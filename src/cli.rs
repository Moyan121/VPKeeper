//! Headless subcommands (also handy for debugging against a real addons folder):
//!   scan <dir>
//!   check-updates <addons_dir> [--dry-run]
//!   update <addons_dir> <file name or workshop id> [--dry-run]

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::config;
use crate::ipselect;
use crate::model::{self, Addon, ScanEvent, UpdateState};
use crate::steam;
use crate::update::{self, apply_check_result};
use crate::util;
use crate::workshop::{self, GroupKind, LocalState, WorkshopGroup, WorkshopItem};

const HELP: &str = "用法:
  vpkeeper [--settings]                                 启动图形界面（--settings 启动时打开设置）
  vpkeeper [--download <工坊链接|ID>]                   启动图形界面并打开工坊下载
  vpkeeper [--conflicts]                                启动图形界面并打开冲突检测
  vpkeeper scan <addons目录>                            扫描并列出 addons
  vpkeeper check-updates <addons目录> [--dry-run]
                                                        检查工坊 mod 更新（--dry-run 不写入 .meta）
  vpkeeper update <addons目录> <文件名|工坊ID> [--dry-run]
                                                        检查并更新指定 mod
  vpkeeper link-info <工坊链接|ID> [...]                 解析工坊链接/合集（只读）
  vpkeeper download <addons目录> <工坊链接|ID> [--only <子ID>] [--dry-run]
                                                        解析并下载安装到模组库（合集子项与必需物品默认一并下载，新下载默认启用）
  vpkeeper push <模组库目录> <游戏addons目录>
                                                        把模组库中已启用的 mod 推送为 addons 内的链接并写入 addonlist.txt
  vpkeeper conflicts <模组库目录> [--all]               检测启用 mod 的内容冲突（--all 把全部 VPK 当作启用）
  vpkeeper ip-test [--operator 电信|移动|联通] [--fixed <IP>]
                                                        测试工坊下载 IP 优选（获取 IP 池并测速）";

/// Returns `Some(exit_code)` when a CLI subcommand handled the invocation.
pub fn try_run(args: &[String]) -> Option<u8> {
    if args.is_empty()
        || args[0] == "--settings"
        || args[0] == "--conflicts"
        || args[0] == "--download"
        || args[0].starts_with("--download=")
    {
        return None;
    }
    match args[0].as_str() {
        "-h" | "--help" | "help" => {
            println!("{}", HELP);
            Some(0)
        }
        "scan" => Some(cmd_scan(&args[1..])),
        "check-updates" => Some(cmd_check(&args[1..])),
        "update" => Some(cmd_update(&args[1..])),
        "link-info" => Some(cmd_link_info(&args[1..])),
        "download" => Some(cmd_download(&args[1..])),
        "push" => Some(cmd_push(&args[1..])),
        "conflicts" => Some(cmd_conflicts(&args[1..])),
        "ip-test" => Some(cmd_ip_test(&args[1..])),
        other => {
            eprintln!("未知命令: {}\n\n{}", other, HELP);
            Some(2)
        }
    }
}

fn resolve_dir(arg: &str) -> Result<PathBuf, String> {
    if arg.trim().is_empty() {
        return Err("缺少 addons 目录参数".to_string());
    }
    let dir = config::normalize_addons_dir(Path::new(arg));
    if !dir.is_dir() {
        return Err(format!("目录不存在: {}", dir.display()));
    }
    Ok(dir)
}

fn scan_blocking(dir: &Path) -> Vec<Addon> {
    let mut addons = Vec::new();
    model::scan_addons(dir, |ev| {
        if let ScanEvent::Addon(a) = ev {
            addons.push(*a);
        }
    });
    addons
}

fn state_label(a: &Addon) -> String {
    match &a.update {
        UpdateState::Unknown => String::new(),
        UpdateState::UpToDate => "已是最新".to_string(),
        UpdateState::Available(i) => format!(
            "有更新 ({} -> {})",
            util::human_size(a.size),
            util::human_size(i.remote_size)
        ),
        UpdateState::Unavailable => "已下架/不可用".to_string(),
        UpdateState::Error(e) => format!("检查失败: {}", e),
    }
}

fn cmd_scan(args: &[String]) -> u8 {
    let Some(arg) = args.first() else {
        eprintln!("缺少 addons 目录参数");
        return 2;
    };
    let dir = match resolve_dir(arg) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{}", e);
            return 2;
        }
    };
    let addons = scan_blocking(&dir);
    let enabled = addons.iter().filter(|a| a.enabled).count();
    let workshop = addons.iter().filter(|a| a.is_workshop()).count();
    let failed = addons.iter().filter(|a| a.error.is_some()).count();
    println!("addons 目录: {}", dir.display());
    println!(
        "共 {} 个 VPK：已启用 {}，已禁用 {}，工坊来源 {}，解析失败 {}",
        addons.len(),
        enabled,
        addons.len() - enabled,
        workshop,
        failed
    );
    for a in &addons {
        println!(
            "[{}] {} | 作者: {} | 版本: {} | {} | 工坊: {} | 标签: {}{}",
            if a.enabled { "启用" } else { "禁用" },
            a.title,
            if a.author.is_empty() { "-" } else { &a.author },
            if a.version.is_empty() { "-" } else { &a.version },
            util::human_size(a.size),
            a.workshop_id.as_deref().unwrap_or("-"),
            if a.tags.is_empty() { "-".to_string() } else { a.tags.join(",") },
            a.error.as_ref().map(|e| format!(" | 错误: {}", e)).unwrap_or_default()
        );
    }
    0
}

fn cmd_check(args: &[String]) -> u8 {
    let dry = args.iter().any(|a| a == "--dry-run");
    let Some(arg) = args.iter().find(|a| !a.starts_with("--")) else {
        eprintln!("缺少 addons 目录参数");
        return 2;
    };
    let dir = match resolve_dir(arg) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{}", e);
            return 2;
        }
    };
    let mut addons = scan_blocking(&dir);
    let targets: Vec<usize> = addons
        .iter()
        .enumerate()
        .filter(|(_, a)| a.workshop_id.is_some())
        .map(|(i, _)| i)
        .collect();
    if targets.is_empty() {
        println!("没有识别到工坊来源的 mod（需要 .meta 或纯数字文件名）");
        return 0;
    }
    if dry {
        // Evaluate without touching any .meta file.
        let mut ids: Vec<String> = Vec::new();
        for &i in &targets {
            let id = addons[i].workshop_id.clone().unwrap();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let mut errors = 0usize;
        let mut updates = 0usize;
        let mut unavailable = 0usize;
        let mut last_err = String::new();
        for chunk in ids.chunks(100) {
            match steam::fetch_details_batch(chunk) {
                Ok(details) => {
                    for &i in &targets {
                        let a = &mut addons[i];
                        let id = a.workshop_id.clone().unwrap();
                        if !chunk.contains(&id) {
                            continue;
                        }
                        match details.iter().find(|d| d.id == id) {
                            Some(remote) => {
                                a.update = update::evaluate(a, remote);
                                match &a.update {
                                    UpdateState::Available(_) => updates += 1,
                                    UpdateState::Unavailable => unavailable += 1,
                                    _ => {}
                                }
                                println!("{} -> {}", a.key, state_label(a));
                            }
                            None => {
                                errors += 1;
                                println!("{} -> Steam 未返回该物品", a.key);
                            }
                        }
                    }
                }
                Err(e) => {
                    last_err = e;
                    errors += targets.len();
                    break;
                }
            }
        }
        println!(
            "检查完成（只读）: 工坊 mod {} 个，有更新 {}，不可用 {}，失败 {}{}",
            targets.len(),
            updates,
            unavailable,
            errors,
            if last_err.is_empty() { String::new() } else { format!("（{}）", last_err) }
        );
        return if errors > 0 && updates == 0 && unavailable == 0 { 1 } else { 0 };
    }

    // Non-dry: apply results (writes baselines and auto-fills missing .meta).
    let mut checked = 0usize;
    let mut updates = 0usize;
    let mut unavailable = 0usize;
    let mut failed = 0usize;
    let mut first_error: Option<String> = None;
    let mut ids: Vec<String> = Vec::new();
    for &i in &targets {
        let id = addons[i].workshop_id.clone().unwrap();
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    for chunk in ids.chunks(100) {
        match steam::fetch_details_batch(chunk) {
            Ok(details) => {
                for &i in &targets {
                    let a = &mut addons[i];
                    let id = a.workshop_id.clone().unwrap();
                    if !chunk.contains(&id) {
                        continue;
                    }
                    checked += 1;
                    match details.iter().find(|d| d.id == id) {
                        Some(remote) => match apply_check_result(a, remote) {
                            Ok(_) => {
                                match &a.update {
                                    UpdateState::Available(_) => updates += 1,
                                    UpdateState::Unavailable => unavailable += 1,
                                    _ => {}
                                }
                                println!("{} -> {}", a.key, state_label(a));
                            }
                            Err(e) => {
                                failed += 1;
                                first_error.get_or_insert(e);
                                println!("{} -> 失败", a.key);
                            }
                        },
                        None => {
                            failed += 1;
                            println!("{} -> Steam 未返回该物品", a.key);
                        }
                    }
                }
            }
            Err(e) => {
                failed += chunk.len();
                first_error.get_or_insert(e);
                break;
            }
        }
    }
    println!(
        "检查完成: 已检查 {}，有更新 {}，不可用 {}，失败 {}{}",
        checked,
        updates,
        unavailable,
        failed,
        first_error.map(|e| format!("（{}）", e)).unwrap_or_default()
    );
    if failed > 0 && updates == 0 {
        1
    } else {
        0
    }
}

fn cmd_update(args: &[String]) -> u8 {
    let dry = args.iter().any(|a| a == "--dry-run");
    let positional: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    if positional.len() < 2 {
        eprintln!("用法: update <addons目录> <文件名|工坊ID> [--dry-run]");
        return 2;
    }
    let dir = match resolve_dir(positional[0]) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{}", e);
            return 2;
        }
    };
    let needle = positional[1].trim();
    let mut addons = scan_blocking(&dir);
    let Some(pos) = addons.iter().position(|a| {
        a.key.eq_ignore_ascii_case(needle)
            || a.workshop_id.as_deref() == Some(needle)
            || a.title.eq_ignore_ascii_case(needle)
    }) else {
        eprintln!("未找到匹配的 mod: {}", needle);
        return 2;
    };
    let addon = &mut addons[pos];
    let Some(id) = addon.workshop_id.clone() else {
        eprintln!("{} 不是工坊来源的 mod", addon.key);
        return 2;
    };
    let details = match steam::fetch_details_batch(&[id.clone()]) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("查询失败: {}", e);
            return 1;
        }
    };
    let Some(remote) = details.iter().find(|d| d.id == id) else {
        eprintln!("Steam 未返回该物品");
        return 1;
    };
    if let Err(e) = apply_check_result(addon, remote) {
        eprintln!("写入 meta 失败: {}", e);
        return 1;
    }
    println!("{}: {}", addon.key, state_label(addon));
    if !addon.update.is_available() {
        return 0;
    }
    if dry {
        println!("--dry-run: 不下载");
        return 0;
    }
    let temp = dir.join("temp");
    let cancel = AtomicBool::new(false);
    let mut last_pct = 251u32;
    let res = update::perform_update(addon, &temp, &cancel, |done, total| {
        let pct = if total > 0 { (done * 100 / total) as u32 } else { 0 };
        if pct / 5 != last_pct / 5 {
            last_pct = pct;
            println!("  下载 {}% ({}/{})", pct, util::human_size(done), util::human_size(total));
        }
    });
    match res {
        Ok(()) => {
            println!("更新完成: {} ({})", addon.key, util::human_size(addon.size));
            0
        }
        Err(e) => {
            eprintln!("更新失败: {}", e);
            1
        }
    }
}

fn local_state_label(s: LocalState) -> &'static str {
    match s {
        LocalState::None => "未安装",
        LocalState::Enabled => "已安装（启用）",
        LocalState::Disabled => "已安装（禁用）",
    }
}

fn print_group(g: &WorkshopGroup) {
    let kind = match g.kind {
        GroupKind::Item => "物品",
        GroupKind::Collection => "合集",
    };
    println!("组 {} [{}] {}  ({})", g.root_id, kind, g.title, g.url);
    if let Some(err) = &g.error {
        println!("  解析失败: {}", err);
        return;
    }
    if let Some(note) = &g.required_error {
        println!("  必需物品检测: {}", note);
    }
    for it in &g.items {
        let status = if it.downloadable {
            format!("可下载  本地: {}", local_state_label(it.local))
        } else {
            format!(
                "不可下载 ({})",
                it.reason.clone().unwrap_or_else(|| "未知原因".to_string())
            )
        };
        let tag = if it.is_main {
            "[主物品]"
        } else if it.is_required {
            "[必需物品]"
        } else {
            "[子项]"
        };
        println!(
            "  {} {} #{} | {} | 文件名: {} | 大小: {}",
            tag,
            it.title,
            it.id,
            status,
            if it.filename.is_empty() { "-" } else { &it.filename },
            util::human_size(it.size)
        );
    }
}

fn cmd_link_info(args: &[String]) -> u8 {
    let input = args
        .iter()
        .filter(|a| !a.starts_with("--"))
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    if input.trim().is_empty() {
        eprintln!("用法: link-info <工坊链接|ID> [...]");
        return 2;
    }
    let addons_dir = config::detect_addons_dir();
    let groups = match workshop::resolve_links(&input, addons_dir.as_deref()) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("解析失败: {}", e);
            return 2;
        }
    };
    let total: usize = groups.iter().map(|g| g.downloadable_count()).sum();
    println!("已解析 {} 组 / {} 个可下载文件", groups.len(), total);
    for g in &groups {
        print_group(g);
    }
    if groups.iter().all(|g| g.error.is_some()) {
        1
    } else {
        0
    }
}

fn cmd_ip_test(args: &[String]) -> u8 {
    let mut operator = String::new();
    let mut fixed = String::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        if let Some(v) = a.strip_prefix("--operator=") {
            operator = v.trim().to_string();
            i += 1;
            continue;
        }
        if a == "--operator" {
            operator = args.get(i + 1).cloned().unwrap_or_default().trim().to_string();
            i += 2;
            continue;
        }
        if let Some(v) = a.strip_prefix("--fixed=") {
            fixed = v.trim().to_string();
            i += 1;
            continue;
        }
        if a == "--fixed" {
            fixed = args.get(i + 1).cloned().unwrap_or_default().trim().to_string();
            i += 2;
            continue;
        }
        if !a.starts_with("--") && operator.is_empty() {
            operator = a.trim().to_string();
        }
        i += 1;
    }
    if !fixed.is_empty() {
        return match ipselect::valid_fixed_ip(&fixed) {
            Some(ip) => {
                println!("固定 IP: {}（不测速；下载时直接使用）", ip);
                0
            }
            None => {
                eprintln!("无效的 IP 地址: {}", fixed);
                2
            }
        };
    }
    if !operator.is_empty() && ipselect::normalize_operator(&operator).is_empty() {
        eprintln!("无效的运营商: {}（可选: 电信 / 移动 / 联通）", operator);
        return 2;
    }
    println!(
        "正在获取 IP 池并测速（运营商: {}）…",
        if operator.is_empty() { "不指定" } else { operator.as_str() }
    );
    let started = std::time::Instant::now();
    match ipselect::retest(&operator) {
        Ok(sel) => {
            println!(
                "最佳 IP: {}（{}）  实测速度: {:.2} MB/s  用时: {:.1}s",
                sel.ip,
                sel.category,
                sel.speed_mbps,
                started.elapsed().as_secs_f64()
            );
            if let Some(err) = ipselect::pool_error() {
                println!("IP 池提示: {}", err);
            }
            0
        }
        Err(e) => {
            eprintln!("测速失败: {}", e);
            if let Some(err) = ipselect::pool_error() {
                eprintln!("IP 池提示: {}", err);
            }
            1
        }
    }
}

fn cmd_download(args: &[String]) -> u8 {
    let dry = args.iter().any(|a| a == "--dry-run");
    let mut only: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        if a == "--dry-run" {
            i += 1;
            continue;
        }
        if a == "--only" {
            let Some(v) = args.get(i + 1) else {
                eprintln!("--only 缺少工坊 ID");
                return 2;
            };
            only = Some(v.trim().to_string());
            i += 2;
            continue;
        }
        if let Some(v) = a.strip_prefix("--only=") {
            only = Some(v.trim().to_string());
            i += 1;
            continue;
        }
        positional.push(a.clone());
        i += 1;
    }
    let Some((dir_arg, rest)) = positional.split_first() else {
        eprintln!("用法: download <addons目录> <工坊链接|ID> [--only <子ID>] [--dry-run]");
        return 2;
    };
    let input = rest.join(" ");
    if input.trim().is_empty() {
        eprintln!("缺少工坊链接或 ID");
        return 2;
    }
    let dir = match resolve_dir(dir_arg) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{}", e);
            return 2;
        }
    };
    let groups = match workshop::resolve_links(&input, Some(&dir)) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("解析失败: {}", e);
            return 2;
        }
    };
    let mut targets: Vec<WorkshopItem> = Vec::new();
    for g in &groups {
        for it in g.downloadable() {
            if let Some(o) = &only {
                if &it.id != o {
                    continue;
                }
            }
            targets.push(it.clone());
        }
    }
    for g in &groups {
        if let Some(err) = &g.error {
            eprintln!("组 {} 解析失败: {}", g.root_id, err);
        }
    }
    if let Some(o) = &only {
        if targets.is_empty() {
            eprintln!("解析结果中没有可下载的子项 {}", o);
            return 1;
        }
    }
    if targets.is_empty() {
        for g in &groups {
            for it in &g.items {
                if let Some(r) = &it.reason {
                    println!("跳过 {} {}: {}", it.id, it.title, r);
                }
            }
        }
        eprintln!("没有可下载的文件");
        return 1;
    }
    println!("将下载 {} 个文件:", targets.len());
    for it in &targets {
        println!(
            "  {} #{} ({}) {} -> {}",
            it.title,
            it.id,
            it.filename,
            util::human_size(it.size),
            dir.join(format!("{}.vpk", it.id)).display()
        );
    }
    if dry {
        println!("--dry-run: 不下载");
        return 0;
    }
    let cancel = AtomicBool::new(false);
    let mut ok = 0usize;
    let mut failed = 0usize;
    for it in &targets {
        println!("下载 {} ({}) …", it.title, it.id);
        let mut last_pct = 251u32;
        let res = workshop::download_and_install(&dir, it, &cancel, |done, total| {
            let pct = if total > 0 { (done * 100 / total) as u32 } else { 0 };
            if pct / 10 != last_pct / 10 {
                last_pct = pct;
                println!("  {}% ({}/{})", pct, util::human_size(done), util::human_size(total));
            }
        });
        match res {
            Ok(path) => {
                ok += 1;
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(it.size);
                // Newly downloaded mods are enabled in the library state.
                if let Some(key) = path.file_name().map(|s| s.to_string_lossy().into_owned()) {
                    let mut st = crate::library::load(&dir);
                    if !st.addons.contains_key(&key) {
                        st.set_enabled(&key, true);
                        let _ = crate::library::save(&dir, &st);
                    }
                }
                println!("已安装: {} ({})", path.display(), util::human_size(size));
            }
            Err(e) => {
                failed += 1;
                eprintln!("下载失败 {} ({}): {}", it.title, it.id, e);
            }
        }
    }
    println!("完成: 成功 {}，失败 {}", ok, failed);
    if failed == 0 {
        0
    } else {
        1
    }
}

fn cmd_push(args: &[String]) -> u8 {
    let positional: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let Some((lib_arg, game_arg)) = positional.first().zip(positional.get(1)) else {
        eprintln!("用法: push <模组库目录> <游戏addons目录>");
        return 2;
    };
    let library = PathBuf::from(lib_arg.as_str());
    if !library.is_dir() {
        eprintln!("模组库目录不存在: {}", library.display());
        return 2;
    }
    let game = config::normalize_addons_dir(Path::new(game_arg.as_str()));
    let mut state = crate::library::load(&library);
    match crate::library::push(&library, &game, &mut state) {
        Ok(out) => {
            println!(
                "推送完成: 已启用 {} 个（符号链接 {}，硬链接 {}，复制 {}），移除旧链接 {}",
                out.exposed(),
                out.linked,
                out.hardlinked,
                out.copied,
                out.removed
            );
            for f in &out.failed {
                eprintln!("失败: {}", f);
            }
            if out.failed.is_empty() {
                0
            } else {
                1
            }
        }
        Err(e) => {
            eprintln!("推送失败: {}", e);
            1
        }
    }
}

fn cmd_conflicts(args: &[String]) -> u8 {
    let all = args.iter().any(|a| a == "--all");
    let positional: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let Some(lib_arg) = positional.first() else {
        eprintln!("用法: conflicts <模组库目录> [--all]");
        return 2;
    };
    let library = PathBuf::from(lib_arg.as_str());
    if !library.is_dir() {
        eprintln!("模组库目录不存在: {}", library.display());
        return 2;
    }
    let addons = scan_blocking(&library);
    let state = crate::library::load(&library);
    let active: Vec<&Addon> = addons
        .iter()
        .filter(|a| a.error.is_none() && !a.files.is_empty() && (all || state.is_enabled(&a.key)))
        .collect();
    let cfg = config::load_config().conflict_config();
    let candidates: Vec<crate::conflict::Candidate> = active
        .iter()
        .map(|a| crate::conflict::Candidate {
            key: a.key.as_str(),
            vpk: a.path.as_path(),
            files: a.files.as_slice(),
        })
        .collect();
    let idx = crate::conflict::analyze(&candidates, &cfg);
    let files: usize = idx.conflicts.iter().map(|c| c.total_paths).sum();
    println!("模组库: {}", library.display());
    println!(
        "参与检测 {} 个 mod（共 {} 个 VPK）：发现 {} 组冲突，共 {} 个内容不同/无法比较的文件；另有 {} 个同名同内容文件已忽略",
        active.len(),
        addons.len(),
        idx.conflicts.len(),
        files,
        idx.identical_total
    );
    for c in &idx.conflicts {
        let sev = match c.severity {
            3 => "高",
            2 => "中",
            _ => "低",
        };
        println!(
            "[{}] {} · {} 个冲突文件（内容不同 {}，无法比较 {}；另有 {} 个同名同内容）",
            sev,
            c.keys.join(", "),
            c.total_paths,
            c.paths.iter().filter(|p| p.status == crate::conflict::ContentStatus::Different).count(),
            c.paths.iter().filter(|p| p.status == crate::conflict::ContentStatus::Unreadable).count(),
            c.identical_paths
        );
        for p in &c.paths {
            println!("    [{}] {}", p.status.label(), p.path);
        }
        if c.total_paths > c.paths.len() {
            println!("    … 还有 {} 个未列出", c.total_paths - c.paths.len());
        }
    }
    0
}
