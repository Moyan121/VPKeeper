# VPKeeper

《求生之路 2》(Left 4 Dead 2) 的 mod 管理器，Rust + egui 编写的单文件绿色程序，免安装。

它把 VPK 统一收进独立的**模组库**文件夹，不再直接把 mod 堆在游戏的 `left4dead2/addons` 里：勾选启用后，点一下「推送到游戏」即可在游戏 `addons` 中生成链接并写入 `addonlist.txt`，删改、禁用、回滚都更安全。

## 下载

- 最新版：<https://github.com/Moyan121/VPKeeper/releases/latest/download/VPKeeper.exe>
- 更新清单：<https://github.com/Moyan121/VPKeeper/releases/latest/download/latest.json>

程序内置检查更新（启动时自动检查，也可在「设置 → 关于」手动检查），发现新版会提示并打开下载链接；下载后覆盖原来的 `VPKeeper.exe` 即可。

## 功能

- **模组库 + 推送**：VPK、`.meta`、预览图集中存放；启用 / 禁用只改库状态，推送到游戏时才在 `addons` 下创建 `l4d2mm_link_N.vpk`（依次尝试符号链接 → 硬链接 → 复制）并更新 `addonlist.txt`，不碰原有非托管 mod。
- **导入与迁移**：拖入或选择 `.vpk` 导入；一键把游戏 `addons` 里散装的 mod 迁移进模组库（原位置替换为链接）。
- **创意工坊下载**：粘贴工坊物品 / 合集链接或 ID，自动解析合集子项与「必需物品」，支持多任务并发下载、进度显示与取消，下载后校验 VPK 并生成 `.meta`、封面。
- **工坊更新检查**：批量查询 Steam 公开接口，按大小与更新时间判断是否有新版，可一键更新全部。
- **冲突检测**：找出多个启用 mod 中内容不同的同名文件，支持文本对比、忽略规则与按 mod 忽略。
- **分类与筛选**：按 VPK 内容与标签自动归类（地图 / 人物 / 武器 / 其他），支持搜索、排序、列表 / 卡片视图。
- **预览图**：本地 VPK 内嵌的 `addonimage` 会自动提取为封面。
- **外观**：多种深浅主题与字体、字号、缩放设置；设置自动保存。
- **下载加速**：可选优选 Steam 下载 IP、固定 IP、调整并发数。

## 使用要点

1. 首次启动会先询问模组库位置（推荐 `文档\L4D2-Mods`，也可另选文件夹）；之后可在右上角「选择模组库…」更换（不要选游戏的 `addons`）。
2. 选新模组库文件夹时，若旧库里有文件会询问是否迁移：选「迁移到新位置」会把文件移到新目录（同名文件保留新位置版本）并自动重新推送游戏链接；选「仅切换，不迁移」则只换目录、旧文件不动。
3. 游戏 `addons` 目录自动探测，失败时在「设置 → 目录」手动指定。
4. 列表左侧勾选 = 启用 / 禁用；默认手动推送，点「推送到游戏」（`Ctrl+P`）后生效，也可在设置里改为自动推送。
5. 删除会把文件移入回收站，可从回收站还原。

## 命令行

```
vpkeeper [--settings]                    启动图形界面（--settings 启动时打开设置）
vpkeeper [--download <工坊链接|ID>]      启动图形界面并自动解析该链接
vpkeeper [--conflicts]                   启动图形界面并打开冲突检测
vpkeeper scan <目录>                     扫描并列出 VPK
vpkeeper check-updates <目录> [--dry-run]
vpkeeper update <目录> <文件名|工坊ID> [--dry-run]
vpkeeper link-info <工坊链接|ID> [...]    解析物品 / 合集 / 必需物品
vpkeeper download <模组库> <链接|ID> [--only <子ID>] [--dry-run]
vpkeeper push <模组库> <游戏addons目录>
vpkeeper conflicts <模组库> [--all]
vpkeeper ip-test [--operator 电信|移动|联通] [--fixed <IP>]
```

## 构建

需要 Rust 工具链（Windows GNU 目标，`rustup target add x86_64-pc-windows-gnu`）。

```text
cargo test
cargo build --release
copy target\release\vpkeeper.exe dist\VPKeeper.exe
```

`build.rs` 会用 `windres` 把 `assets/app.rc`（图标 + 版本信息）编进 exe；找不到 `windres` 时只跳过图标。

## 发布

```text
set GITHUB_TOKEN=ghp_xxx   # classic token，勾选 repo
.\deploy-github.ps1 -Notes "本次更新说明"
```

自动完成：测试 → 编译 → 生成 `latest.json` → 创建 / 复用 `v<版本>` Release → 上传 `VPKeeper.exe` 与 `latest.json` → 校验远端。

## 致谢

模组库与推送模式、部分工坊解析思路参考 [FireAxe Next](https://github.com/HadwinOFE/Fireaxe-Next) 与 LytVPK。
