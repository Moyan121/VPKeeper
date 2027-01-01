//! egui desktop UI: addon list, filters, details, workshop update check + download.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use eframe::egui;
use egui::{Align, Align2, Color32, Layout, RichText, Vec2};

use crate::appupdate;
use crate::category::Category;
use crate::config;
use crate::conflict::{self, ConflictIndex};
use crate::ipselect;
use crate::library::{self, LibraryState};
use crate::model::{self, Addon, ScanEvent, UpdateState};
use crate::steam;
use crate::textdiff;
use crate::update::{self, CheckSummary};
use crate::util;
use crate::workshop::{self, GroupKind, LocalState, WorkshopGroup, WorkshopItem};

const ROW_H: f32 = 76.0;

/// Row height scales with the user's font size so larger text never clips.
fn row_h() -> f32 {
    ROW_H + 52.0 * (font_scale() - 1.0).max(0.0)
}

/// Thumbnail box, enlarged modestly when the font is enlarged.
fn thumb_size() -> Vec2 {
    let k = font_scale().clamp(1.0, 1.5);
    Vec2::new((96.0 * k).round(), (60.0 * k).round())
}

// Style presets, each with a dark and a light palette. "default" keeps stock egui visuals;
// every other preset is drawn from a Palette. The active pair is tracked in globals so the
// colour helpers stay cheap to call from anywhere.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StyleKind {
    Default,
    Custom,
    Nord,
    Oled,
    Dracula,
    Paper,
    Material,
    Fluent,
}

const STYLE_OPTIONS: [(&str, &str, &str); 8] = [
    ("default", "默认", "egui 原生配色、2px 圆角、普通按钮"),
    ("custom", "定制", "蓝色主按钮、5px 圆角"),
    ("nord", "极光", "北欧冷灰蓝 + 冰蓝强调色"),
    ("oled", "纯黑", "纯黑背景 + 高对比文字"),
    ("dracula", "紫夜", "紫黑底 + 紫罗兰强调色"),
    ("paper", "暖棕", "咖啡暖色底 + 琥珀强调色"),
    ("material", "Material", "Material Design 3：淡紫主色、大圆角、胶囊按钮、圆形勾选徽章"),
    ("fluent", "Fluent", "Windows 11 Fluent：Mica 灰底、蓝色强调、4px 小圆角、细描边"),
];

static STYLE_CODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static LIGHT_THEME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Windows accent colour read from the registry (0xAABBGGRR); 0 = unavailable.
static SYS_ACCENT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn style_from_id(id: &str) -> StyleKind {
    match id {
        "custom" => StyleKind::Custom,
        "nord" => StyleKind::Nord,
        "oled" => StyleKind::Oled,
        "dracula" => StyleKind::Dracula,
        "paper" => StyleKind::Paper,
        "material" => StyleKind::Material,
        "fluent" => StyleKind::Fluent,
        _ => StyleKind::Default,
    }
}

fn style_kind() -> StyleKind {
    match STYLE_CODE.load(Ordering::Relaxed) {
        1 => StyleKind::Custom,
        2 => StyleKind::Nord,
        3 => StyleKind::Oled,
        4 => StyleKind::Dracula,
        5 => StyleKind::Paper,
        6 => StyleKind::Material,
        7 => StyleKind::Fluent,
        _ => StyleKind::Default,
    }
}

fn set_style_kind(kind: StyleKind) {
    let code = match kind {
        StyleKind::Default => 0,
        StyleKind::Custom => 1,
        StyleKind::Nord => 2,
        StyleKind::Oled => 3,
        StyleKind::Dracula => 4,
        StyleKind::Paper => 5,
        StyleKind::Material => 6,
        StyleKind::Fluent => 7,
    };
    STYLE_CODE.store(code, Ordering::Relaxed);
}

/// True for every preset that paints its own surfaces (everything except stock egui).
fn styled_theme() -> bool {
    style_kind() != StyleKind::Default
}

/// Whether the active look is light (follows the OS when the preference is "system").
fn light_theme() -> bool {
    LIGHT_THEME.load(Ordering::Relaxed)
}

#[derive(Clone, Copy)]
struct Palette {
    text: Color32,
    weak: Color32,
    ok: Color32,
    warn: Color32,
    err: Color32,
    accent: Color32,
    accent_fill: Color32,
    on_accent: Color32,
    danger: Color32,
    panel: Color32,
    window: Color32,
    extreme: Color32,
    faint: Color32,
    code: Color32,
    win_stroke: Color32,
    sep: Color32,
    sel_bg: Color32,
    btn: Color32,
    btn_hover: Color32,
    btn_active: Color32,
    btn_stroke: Color32,
    hover_stroke: Color32,
    fg_inactive: Color32,
    fg_hover: Color32,
    fg_active: Color32,
}

fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn palette_for(kind: StyleKind, light: bool) -> Palette {
    let mut p = match (kind, light) {
        (StyleKind::Default, true) => Palette {
            text: Color32::from_gray(60),
            weak: Color32::from_gray(110),
            ok: rgb(28, 128, 54),
            warn: rgb(178, 98, 0),
            err: rgb(198, 40, 36),
            accent: rgb(24, 104, 214),
            accent_fill: rgb(24, 104, 214),
            on_accent: Color32::WHITE,
            danger: rgb(198, 40, 36),
            panel: Color32::from_gray(248),
            window: Color32::WHITE,
            extreme: Color32::from_gray(235),
            faint: Color32::from_gray(240),
            code: Color32::from_gray(238),
            win_stroke: Color32::from_gray(200),
            sep: Color32::from_gray(210),
            sel_bg: rgb(198, 220, 255),
            btn: Color32::from_gray(228),
            btn_hover: Color32::from_gray(214),
            btn_active: Color32::from_gray(202),
            btn_stroke: Color32::from_gray(190),
            hover_stroke: Color32::from_gray(138),
            fg_inactive: Color32::from_gray(40),
            fg_hover: Color32::from_gray(16),
            fg_active: Color32::from_gray(12),
        },
        (StyleKind::Default, false) => Palette {
            text: Color32::from_gray(140),
            weak: Color32::from_gray(110),
            ok: rgb(110, 190, 110),
            warn: rgb(255, 143, 0),
            err: rgb(255, 0, 0),
            accent: rgb(90, 170, 255),
            accent_fill: rgb(90, 170, 255),
            on_accent: Color32::WHITE,
            danger: rgb(255, 0, 0),
            panel: Color32::from_gray(27),
            window: Color32::from_gray(32),
            extreme: Color32::from_gray(18),
            faint: Color32::from_gray(36),
            code: Color32::from_gray(40),
            win_stroke: Color32::from_gray(60),
            sep: Color32::from_gray(50),
            sel_bg: rgb(36, 82, 160),
            btn: Color32::from_gray(50),
            btn_hover: Color32::from_gray(64),
            btn_active: Color32::from_gray(74),
            btn_stroke: Color32::from_gray(64),
            hover_stroke: Color32::from_gray(96),
            fg_inactive: Color32::from_gray(214),
            fg_hover: Color32::WHITE,
            fg_active: Color32::WHITE,
        },
        (StyleKind::Custom, true) => Palette {
            text: rgb(32, 36, 44),
            weak: rgb(104, 112, 126),
            ok: rgb(30, 126, 60),
            warn: rgb(172, 96, 0),
            err: rgb(190, 44, 40),
            accent: rgb(34, 100, 214),
            accent_fill: rgb(58, 122, 232),
            on_accent: Color32::WHITE,
            danger: rgb(170, 52, 46),
            panel: rgb(240, 242, 245),
            window: rgb(250, 251, 252),
            extreme: rgb(228, 231, 236),
            faint: rgb(232, 235, 240),
            code: rgb(234, 237, 241),
            win_stroke: rgb(196, 201, 210),
            sep: rgb(206, 210, 218),
            sel_bg: rgb(198, 220, 255),
            btn: rgb(228, 231, 236),
            btn_hover: rgb(214, 219, 227),
            btn_active: rgb(202, 208, 218),
            btn_stroke: rgb(190, 195, 205),
            hover_stroke: rgb(138, 146, 160),
            fg_inactive: rgb(40, 46, 56),
            fg_hover: rgb(16, 20, 26),
            fg_active: rgb(12, 16, 22),
        },
        (StyleKind::Custom, false) => Palette {
            text: rgb(232, 235, 241),
            weak: rgb(158, 166, 180),
            ok: rgb(120, 200, 132),
            warn: rgb(255, 186, 86),
            err: rgb(242, 140, 130),
            accent: rgb(126, 174, 255),
            accent_fill: rgb(58, 122, 232),
            on_accent: Color32::WHITE,
            danger: rgb(170, 52, 46),
            panel: rgb(24, 26, 30),
            window: rgb(30, 32, 38),
            extreme: rgb(16, 18, 21),
            faint: rgb(34, 37, 43),
            code: rgb(38, 42, 50),
            win_stroke: rgb(56, 60, 70),
            sep: rgb(50, 54, 62),
            sel_bg: rgb(36, 82, 160),
            btn: rgb(50, 54, 62),
            btn_hover: rgb(64, 70, 82),
            btn_active: rgb(74, 82, 96),
            btn_stroke: rgb(64, 69, 80),
            hover_stroke: rgb(96, 104, 120),
            fg_inactive: rgb(214, 218, 226),
            fg_hover: Color32::WHITE,
            fg_active: Color32::WHITE,
        },
        (StyleKind::Nord, true) => Palette {
            text: rgb(46, 52, 64),
            weak: rgb(95, 107, 125),
            ok: rgb(63, 125, 82),
            warn: rgb(168, 114, 28),
            err: rgb(190, 60, 70),
            accent: rgb(52, 112, 150),
            accent_fill: rgb(94, 129, 172),
            on_accent: Color32::WHITE,
            danger: rgb(191, 97, 106),
            panel: rgb(236, 239, 244),
            window: rgb(245, 247, 250),
            extreme: rgb(227, 232, 238),
            faint: rgb(229, 233, 240),
            code: rgb(229, 233, 240),
            win_stroke: rgb(194, 202, 214),
            sep: rgb(205, 212, 222),
            // Blue-tinted so selected rows differ from the hover overlay.
            sel_bg: rgb(190, 207, 221),
            btn: rgb(223, 229, 238),
            btn_hover: rgb(210, 218, 230),
            btn_active: rgb(194, 204, 219),
            btn_stroke: rgb(185, 195, 209),
            hover_stroke: rgb(94, 129, 172),
            fg_inactive: rgb(52, 64, 79),
            fg_hover: rgb(31, 39, 51),
            fg_active: rgb(19, 26, 36),
        },
        (StyleKind::Nord, false) => Palette {
            text: rgb(236, 239, 244),
            weak: rgb(168, 176, 190),
            ok: rgb(163, 190, 140),
            warn: rgb(235, 203, 139),
            err: rgb(224, 130, 135),
            accent: rgb(136, 192, 208),
            accent_fill: rgb(94, 129, 172),
            on_accent: Color32::WHITE,
            danger: rgb(191, 97, 106),
            panel: rgb(46, 52, 64),
            window: rgb(59, 66, 82),
            extreme: rgb(39, 44, 54),
            faint: rgb(52, 59, 72),
            code: rgb(59, 66, 82),
            win_stroke: rgb(76, 86, 106),
            sep: rgb(67, 76, 94),
            // Frost-tinted so selected rows differ from the grey hover overlay.
            sel_bg: rgb(69, 88, 102),
            btn: rgb(59, 66, 82),
            btn_hover: rgb(67, 76, 94),
            btn_active: rgb(76, 86, 106),
            btn_stroke: rgb(76, 86, 106),
            hover_stroke: rgb(136, 192, 208),
            fg_inactive: rgb(216, 222, 233),
            fg_hover: rgb(236, 239, 244),
            fg_active: rgb(236, 239, 244),
        },
        (StyleKind::Oled, true) => Palette {
            text: rgb(13, 13, 15),
            weak: rgb(92, 92, 102),
            ok: rgb(18, 131, 58),
            warn: rgb(168, 101, 0),
            err: rgb(198, 40, 40),
            accent: rgb(10, 88, 194),
            accent_fill: rgb(11, 95, 209),
            on_accent: Color32::WHITE,
            danger: rgb(198, 40, 40),
            panel: Color32::WHITE,
            window: Color32::WHITE,
            extreme: rgb(240, 240, 242),
            faint: rgb(244, 244, 246),
            code: rgb(242, 242, 244),
            win_stroke: rgb(184, 184, 191),
            sep: rgb(217, 217, 222),
            sel_bg: rgb(207, 226, 255),
            btn: rgb(241, 241, 243),
            btn_hover: rgb(227, 227, 231),
            btn_active: rgb(210, 210, 216),
            btn_stroke: rgb(184, 184, 191),
            hover_stroke: rgb(11, 95, 209),
            fg_inactive: rgb(22, 22, 26),
            fg_hover: Color32::BLACK,
            fg_active: Color32::BLACK,
        },
        (StyleKind::Oled, false) => Palette {
            text: rgb(242, 244, 247),
            weak: rgb(154, 161, 171),
            ok: rgb(57, 211, 83),
            warn: rgb(255, 176, 32),
            err: rgb(255, 92, 92),
            accent: rgb(78, 161, 255),
            accent_fill: rgb(31, 111, 235),
            on_accent: Color32::WHITE,
            danger: rgb(217, 58, 58),
            panel: Color32::BLACK,
            window: rgb(11, 11, 13),
            extreme: Color32::BLACK,
            faint: rgb(16, 16, 19),
            code: rgb(20, 20, 24),
            win_stroke: rgb(44, 44, 49),
            // Pure-black panel needs a visible separator; #34343c reads without glowing.
            sep: rgb(52, 52, 60),
            sel_bg: rgb(18, 58, 107),
            btn: rgb(22, 22, 26),
            btn_hover: rgb(35, 35, 41),
            btn_active: rgb(46, 46, 54),
            btn_stroke: rgb(52, 52, 59),
            hover_stroke: rgb(78, 161, 255),
            fg_inactive: rgb(230, 232, 236),
            fg_hover: Color32::WHITE,
            fg_active: Color32::WHITE,
        },
        (StyleKind::Dracula, true) => Palette {
            text: rgb(43, 39, 64),
            weak: rgb(111, 104, 133),
            ok: rgb(31, 138, 76),
            warn: rgb(179, 106, 0),
            err: rgb(197, 48, 48),
            accent: rgb(107, 63, 212),
            accent_fill: rgb(107, 63, 212),
            on_accent: Color32::WHITE,
            danger: rgb(197, 48, 48),
            panel: rgb(246, 244, 251),
            window: Color32::WHITE,
            extreme: rgb(236, 232, 245),
            faint: rgb(239, 236, 246),
            code: rgb(236, 232, 245),
            win_stroke: rgb(212, 205, 230),
            sep: rgb(222, 216, 236),
            // Purple-tinted so selected rows differ from the hover overlay.
            sel_bg: rgb(206, 188, 240),
            btn: rgb(236, 231, 247),
            btn_hover: rgb(224, 216, 242),
            btn_active: rgb(210, 200, 234),
            btn_stroke: rgb(198, 189, 220),
            hover_stroke: rgb(107, 63, 212),
            fg_inactive: rgb(58, 51, 82),
            fg_hover: rgb(30, 26, 46),
            fg_active: rgb(20, 16, 32),
        },
        (StyleKind::Dracula, false) => Palette {
            text: rgb(248, 248, 242),
            weak: rgb(164, 169, 196),
            ok: rgb(91, 227, 126),
            warn: rgb(255, 184, 108),
            err: rgb(255, 85, 85),
            accent: rgb(189, 147, 249),
            // Official bright purple fill; near-bg dark text (8.6:1 on #bd93f9 vs 2.4:1 for white).
            accent_fill: rgb(189, 147, 249),
            on_accent: rgb(40, 42, 54),
            danger: rgb(217, 75, 82),
            panel: rgb(30, 31, 41),
            window: rgb(40, 42, 54),
            extreme: rgb(22, 23, 30),
            faint: rgb(40, 42, 54),
            code: rgb(52, 55, 70),
            win_stroke: rgb(68, 71, 90),
            sep: rgb(56, 59, 74),
            // Purple-tinted so selected rows differ from the grey hover overlay.
            sel_bg: rgb(70, 60, 93),
            btn: rgb(52, 55, 70),
            btn_hover: rgb(68, 71, 90),
            btn_active: rgb(77, 81, 102),
            btn_stroke: rgb(75, 79, 99),
            hover_stroke: rgb(189, 147, 249),
            fg_inactive: rgb(230, 231, 239),
            fg_hover: Color32::WHITE,
            fg_active: Color32::WHITE,
        },
        (StyleKind::Paper, true) => Palette {
            text: rgb(53, 43, 33),
            weak: rgb(122, 107, 89),
            ok: rgb(47, 125, 63),
            warn: rgb(156, 98, 0),
            err: rgb(179, 58, 47),
            accent: rgb(138, 90, 34),
            accent_fill: rgb(162, 100, 42),
            on_accent: Color32::WHITE,
            danger: rgb(168, 58, 47),
            panel: rgb(243, 237, 227),
            window: rgb(251, 247, 240),
            extreme: rgb(233, 224, 210),
            faint: rgb(239, 231, 218),
            code: rgb(236, 227, 213),
            win_stroke: rgb(207, 194, 175),
            sep: rgb(217, 205, 187),
            // Amber-tinted so selected rows differ from the hover overlay.
            sel_bg: rgb(216, 198, 170),
            btn: rgb(237, 228, 213),
            btn_hover: rgb(225, 213, 193),
            btn_active: rgb(210, 195, 171),
            btn_stroke: rgb(195, 179, 157),
            hover_stroke: rgb(138, 90, 34),
            fg_inactive: rgb(67, 55, 42),
            fg_hover: rgb(42, 33, 24),
            fg_active: rgb(29, 22, 15),
        },
        (StyleKind::Paper, false) => Palette {
            text: rgb(240, 230, 216),
            weak: rgb(179, 165, 144),
            ok: rgb(159, 207, 142),
            warn: rgb(230, 181, 102),
            err: rgb(239, 128, 114),
            accent: rgb(224, 180, 117),
            accent_fill: rgb(201, 138, 60),
            on_accent: rgb(27, 20, 14),
            danger: rgb(176, 69, 59),
            panel: rgb(31, 26, 22),
            window: rgb(40, 34, 28),
            extreme: rgb(22, 18, 15),
            faint: rgb(39, 32, 25),
            code: rgb(46, 38, 32),
            win_stroke: rgb(68, 57, 47),
            sep: rgb(58, 48, 39),
            sel_bg: rgb(90, 67, 39),
            btn: rgb(45, 38, 32),
            btn_hover: rgb(58, 49, 40),
            btn_active: rgb(70, 59, 48),
            btn_stroke: rgb(74, 62, 51),
            hover_stroke: rgb(224, 180, 117),
            fg_inactive: rgb(232, 220, 203),
            fg_hover: rgb(255, 248, 239),
            fg_active: rgb(255, 250, 242),
        },
        // Material Design 3 baseline scheme (seed #6750A4): tonal surfaces, pill controls,
        // purple primary. Light = primary #6750A4 on white, dark = #D0BCFF with dark on-colour.
        (StyleKind::Material, true) => Palette {
            text: rgb(29, 27, 32),
            weak: rgb(73, 69, 79),
            ok: rgb(20, 108, 46),
            warn: rgb(122, 89, 0),
            err: rgb(179, 38, 30),
            accent: rgb(103, 80, 164),
            accent_fill: rgb(103, 80, 164),
            on_accent: Color32::WHITE,
            danger: rgb(179, 38, 30),
            panel: rgb(243, 237, 247),
            window: rgb(254, 247, 255),
            extreme: rgb(230, 224, 233),
            faint: rgb(236, 230, 240),
            code: rgb(236, 230, 240),
            win_stroke: rgb(202, 196, 208),
            sep: rgb(210, 204, 216),
            sel_bg: rgb(232, 222, 248),
            btn: rgb(234, 224, 245),
            btn_hover: rgb(224, 213, 238),
            btn_active: rgb(214, 202, 232),
            btn_stroke: rgb(234, 224, 245),
            hover_stroke: rgb(224, 213, 238),
            fg_inactive: rgb(29, 27, 32),
            fg_hover: rgb(29, 27, 32),
            fg_active: rgb(29, 27, 32),
        },
        (StyleKind::Material, false) => Palette {
            text: rgb(230, 224, 233),
            weak: rgb(202, 196, 208),
            ok: rgb(109, 213, 140),
            warn: rgb(255, 185, 81),
            err: rgb(242, 184, 181),
            accent: rgb(208, 188, 255),
            accent_fill: rgb(208, 188, 255),
            on_accent: rgb(56, 30, 114),
            danger: rgb(190, 56, 50),
            panel: rgb(20, 18, 24),
            window: rgb(33, 31, 38),
            extreme: rgb(43, 41, 48),
            faint: rgb(29, 27, 32),
            code: rgb(43, 41, 48),
            win_stroke: rgb(73, 69, 79),
            sep: rgb(64, 61, 70),
            sel_bg: rgb(74, 68, 88),
            btn: rgb(54, 52, 59),
            btn_hover: rgb(66, 64, 72),
            btn_active: rgb(78, 76, 86),
            btn_stroke: rgb(54, 52, 59),
            hover_stroke: rgb(66, 64, 72),
            fg_inactive: rgb(230, 224, 233),
            fg_hover: rgb(242, 238, 246),
            fg_active: Color32::WHITE,
        },
        // Windows 11 Fluent Design: Mica-like layered greys, system accent colour
        // (#0078D4 light / #4CC2FF dark), 4px control corners, hairline card strokes.
        (StyleKind::Fluent, true) => Palette {
            text: rgb(26, 26, 26),
            weak: rgb(93, 93, 93),
            ok: rgb(15, 123, 15),
            warn: rgb(157, 93, 0),
            err: rgb(196, 43, 28),
            accent: rgb(0, 120, 212),
            accent_fill: rgb(0, 120, 212),
            on_accent: Color32::WHITE,
            danger: rgb(196, 43, 28),
            panel: rgb(243, 243, 243),
            window: rgb(249, 249, 249),
            extreme: Color32::WHITE,
            faint: rgb(243, 243, 243),
            code: rgb(245, 245, 245),
            win_stroke: rgb(216, 216, 216),
            sep: rgb(229, 229, 229),
            sel_bg: rgb(204, 232, 255),
            btn: rgb(253, 253, 253),
            btn_hover: rgb(246, 246, 246),
            btn_active: rgb(238, 238, 238),
            btn_stroke: rgb(229, 229, 229),
            hover_stroke: rgb(201, 201, 201),
            fg_inactive: rgb(26, 26, 26),
            fg_hover: rgb(0, 0, 0),
            fg_active: rgb(0, 0, 0),
        },
        (StyleKind::Fluent, false) => Palette {
            text: rgb(240, 240, 240),
            weak: rgb(160, 160, 160),
            ok: rgb(108, 203, 95),
            warn: rgb(255, 201, 52),
            err: rgb(255, 99, 106),
            accent: rgb(76, 194, 255),
            accent_fill: rgb(76, 194, 255),
            on_accent: rgb(0, 0, 0),
            danger: rgb(196, 43, 28),
            panel: rgb(32, 32, 32),
            window: rgb(43, 43, 43),
            extreme: rgb(58, 58, 58),
            faint: rgb(37, 37, 37),
            code: rgb(43, 43, 43),
            win_stroke: rgb(84, 84, 84),
            sep: rgb(74, 74, 74),
            sel_bg: rgb(32, 91, 142),
            btn: rgb(58, 58, 58),
            btn_hover: rgb(67, 67, 67),
            btn_active: rgb(76, 76, 76),
            btn_stroke: rgb(84, 84, 84),
            hover_stroke: rgb(103, 103, 103),
            fg_inactive: rgb(240, 240, 240),
            fg_hover: rgb(255, 255, 255),
            fg_active: rgb(255, 255, 255),
        },
    };
    if kind == StyleKind::Fluent {
        apply_system_accent(&mut p, light);
    }
    p
}

/// Read the user's Windows accent colour (HKCU\...\Explorer\Accent, stored as 0xAABBGGRR)
/// into SYS_ACCENT. `AccentColor` is the canonical value but some Windows builds only set
/// `AccentColorMenu`; 0 = unavailable (falls back to the built-in Fluent blue).
#[cfg(windows)]
fn detect_system_accent() {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent\0"
        .encode_utf16()
        .collect();
    let mut data: u32 = 0;
    for value in ["AccentColor", "AccentColorMenu"] {
        let value: Vec<u16> = format!("{value}\0").encode_utf16().collect();
        let mut size = 4u32;
        let ok = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut data as *mut u32).cast(),
                &mut size,
            ) == 0
        };
        if ok && data != 0 {
            SYS_ACCENT.store(data, Ordering::Relaxed);
            return;
        }
    }
    SYS_ACCENT.store(0, Ordering::Relaxed);
}

#[cfg(not(windows))]
fn detect_system_accent() {}

/// The cached Windows accent colour, if one was read from the registry.
fn system_accent_color() -> Option<Color32> {
    let v = SYS_ACCENT.load(Ordering::Relaxed);
    if v == 0 {
        return None;
    }
    Some(rgb(
        (v & 0xFF) as u8,
        ((v >> 8) & 0xFF) as u8,
        ((v >> 16) & 0xFF) as u8,
    ))
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let ch = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    rgb(ch(a.r(), b.r()), ch(a.g(), b.g()), ch(a.b(), b.b()))
}

fn lighten(c: Color32, t: f32) -> Color32 {
    mix(c, Color32::WHITE, t)
}

fn rel_luminance(c: Color32) -> f32 {
    (0.299 * c.r() as f32 + 0.587 * c.g() as f32 + 0.114 * c.b() as f32) / 255.0
}

/// Recolour the Fluent palette with the user's Windows accent colour (when available).
/// Light mode uses the accent as-is with white text (black for very light accents); dark
/// mode lifts it 40% toward white like Win11's lighter dark-mode shade, and picks the
/// on-colour by luminance. The selection tint follows the accent, so the whole theme
/// tracks whatever the user picked in Windows settings.
fn apply_system_accent(p: &mut Palette, light: bool) {
    let Some(ac) = system_accent_color() else {
        return;
    };
    let (acc, on) = if light {
        let on = if rel_luminance(ac) > 0.82 {
            Color32::BLACK
        } else {
            Color32::WHITE
        };
        (ac, on)
    } else {
        let lifted = lighten(ac, 0.40);
        let on = if rel_luminance(lifted) > 0.55 {
            Color32::BLACK
        } else {
            Color32::WHITE
        };
        (lifted, on)
    };
    p.accent = acc;
    p.accent_fill = acc;
    p.on_accent = on;
    let base = if light { p.window } else { p.panel };
    p.sel_bg = mix(base, acc, if light { 0.22 } else { 0.50 });
}

fn palette() -> Palette {
    palette_for(style_kind(), light_theme())
}

fn color_text() -> Color32 {
    palette().text
}

fn color_weak() -> Color32 {
    palette().weak
}

fn color_ok() -> Color32 {
    palette().ok
}

fn color_warn() -> Color32 {
    palette().warn
}

fn color_err() -> Color32 {
    palette().err
}

fn color_blue() -> Color32 {
    palette().accent
}

/// Main action button: accent fill in every styled preset, plain egui button in the stock one.
fn primary_button(text: &str) -> egui::Button<'static> {
    if styled_theme() {
        let p = palette();
        egui::Button::new(RichText::new(text.to_string()).color(p.on_accent).strong())
            .fill(p.accent_fill)
    } else {
        egui::Button::new(text.to_string())
    }
}

/// Destructive action button: red fill in every styled preset, plain egui button in the stock one.
fn danger_button(text: &str) -> egui::Button<'static> {
    if styled_theme() {
        let p = palette();
        egui::Button::new(RichText::new(text.to_string()).color(Color32::WHITE).strong())
            .fill(p.danger)
    } else {
        egui::Button::new(text.to_string())
    }
}

/// Apply the selected theme: lighting preference ("system" / "light" / "dark") and style id.
/// Both the dark and the light variant of the selected style are installed, so egui can switch
/// between them when following the OS theme.
fn apply_theme(ctx: &egui::Context, mode: &str, style: &str) {
    detect_system_accent();
    let kind = style_from_id(style);
    set_style_kind(kind);
    let pref = match mode {
        "light" => egui::ThemePreference::Light,
        "dark" => egui::ThemePreference::Dark,
        _ => egui::ThemePreference::System,
    };
    ctx.set_theme(pref);
    // Reset both variants first so switching style never leaks colours from the other one.
    ctx.set_visuals_of(egui::Theme::Dark, egui::Visuals::dark());
    ctx.set_visuals_of(egui::Theme::Light, egui::Visuals::light());
    ctx.all_styles_mut(|s| s.spacing = egui::Spacing::default());
    if kind != StyleKind::Default {
        // Build each variant with the matching palette state: the colour helpers read
        // LIGHT_THEME, so otherwise the light visuals would pick dark-theme (near-white)
        // text such as `noninteractive.fg_stroke` and labels would vanish on light panels.
        LIGHT_THEME.store(false, Ordering::Relaxed);
        ctx.set_visuals_of(
            egui::Theme::Dark,
            palette_visuals(&palette_for(kind, false), true),
        );
        LIGHT_THEME.store(true, Ordering::Relaxed);
        ctx.set_visuals_of(
            egui::Theme::Light,
            palette_visuals(&palette_for(kind, true), false),
        );
        // Material gets roomier pill buttons; the other presets keep the compact padding.
        let pad = if kind == StyleKind::Material {
            Vec2::new(14.0, 6.0)
        } else {
            Vec2::new(10.0, 5.0)
        };
        ctx.all_styles_mut(|s| {
            s.spacing.item_spacing = Vec2::new(8.0, 6.0);
            s.spacing.button_padding = pad;
            s.spacing.menu_margin = egui::Margin::same(6.0);
        });
    }
    LIGHT_THEME.store(ctx.theme() == egui::Theme::Light, Ordering::Relaxed);
}

/// Keep egui's `interact_size.y` equal to the real control height in the styled themes.
///
/// Styled presets give buttons more vertical padding than egui's stock theme, so controls are
/// taller than the default 18px interact height. Horizontal rows take their height from
/// `interact_size.y`, and a ComboBox wraps itself in its own `ui.horizontal` whose 18px-high
/// child then gets centred inside the taller row - combo boxes drift out of line with the
/// buttons next to them, and text edits are centred in the taller remaining space. Raising
/// `interact_size.y` to the real control height makes every control in a row share one top
/// edge. Needs fonts to exist, so it runs from `App::update` rather than `apply_theme`
/// (which is also called before the first frame). The stock theme keeps egui's defaults.
fn sync_control_height(ctx: &egui::Context) {
    if !styled_theme() {
        return;
    }
    let style = ctx.style();
    let pad_y = style.spacing.button_padding.y;
    let row_h = style
        .text_styles
        .get(&egui::TextStyle::Button)
        .map(|f| ctx.fonts(|fonts| fonts.row_height(f)))
        .unwrap_or(15.0);
    let want = (row_h + 2.0 * pad_y).max(18.0);
    if (style.spacing.interact_size.y - want).abs() > 0.01 {
        drop(style);
        ctx.all_styles_mut(|s| s.spacing.interact_size.y = want);
    }
}

/// Single-line text edit whose height matches buttons / combo boxes in the styled presets.
///
/// egui sizes buttons as `text height + 2 * button_padding.y`, while `TextEdit` always
/// uses a fixed 2px vertical margin. The stock theme has `button_padding.y == 2` so they
/// line up by accident; every styled preset uses 5 (or 6 for Material) and the input
/// would sit 6-8px shorter than the control next to it. Grow the edit's vertical margin
/// to the active button padding so inputs, buttons, combo boxes and selectable labels in
/// the same row share one height.
fn singleline_edit<'a>(ui: &egui::Ui, text: &'a mut dyn egui::TextBuffer) -> egui::TextEdit<'a> {
    let edit = egui::TextEdit::singleline(text);
    if styled_theme() {
        let py = ui.spacing().button_padding.y.max(2.0);
        edit.margin(egui::Margin::symmetric(6.0, py))
    } else {
        edit
    }
}

/// The small "✕" clear button sitting next to a text edit. Styled presets keep the normal
/// button height so it lines up with the input and the action buttons beside it; the stock
/// theme keeps egui's compact variant.
fn clear_button() -> egui::Button<'static> {
    if styled_theme() {
        egui::Button::new("✕")
    } else {
        egui::Button::new("✕").small()
    }
}

/// Build egui visuals for one palette variant (same geometry for every styled preset).
fn palette_visuals(p: &Palette, dark: bool) -> egui::Visuals {
    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.panel_fill = p.panel;
    v.window_fill = p.window;
    v.extreme_bg_color = p.extreme;
    v.faint_bg_color = p.faint;
    v.code_bg_color = p.code;
    v.window_stroke = egui::Stroke::new(1.0_f32, p.win_stroke);
    // Material 3 shape scale: 16dp windows, 12dp cards/rows, pill controls (radius >= half
    // the control height). Fluent (Win11): 8px overlays, 4px cards/controls. The remaining
    // presets share the compact 5px/10px corners.
    let (win_r, menu_r, card_r, ctl_r) = match style_kind() {
        StyleKind::Material => (16.0_f32, 8.0_f32, 12.0_f32, 15.0_f32),
        StyleKind::Fluent => (8.0_f32, 8.0_f32, 4.0_f32, 4.0_f32),
        _ => (10.0_f32, 6.0_f32, 5.0_f32, 5.0_f32),
    };
    v.window_rounding = egui::Rounding::same(win_r);
    v.menu_rounding = egui::Rounding::same(menu_r);
    v.selection.bg_fill = p.sel_bg;
    v.selection.stroke = egui::Stroke::new(1.0_f32, p.accent);
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.err;
    let w = &mut v.widgets;
    w.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, p.text);
    w.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, p.sep);
    w.noninteractive.bg_fill = p.panel;
    w.noninteractive.weak_bg_fill = p.panel;
    w.noninteractive.rounding = egui::Rounding::same(card_r);
    w.inactive.weak_bg_fill = p.btn;
    w.inactive.bg_fill = p.btn;
    w.inactive.bg_stroke = egui::Stroke::new(1.0_f32, p.btn_stroke);
    w.inactive.fg_stroke = egui::Stroke::new(1.0_f32, p.fg_inactive);
    w.inactive.rounding = egui::Rounding::same(ctl_r);
    // State layers (M3/Fluent spec): hover/press as translucent overlays instead of
    // pre-mixed solid shades, so highlights read correctly over every surface they sit
    // on (panel rows, cards, popup menus) - roughly 8% for hover and 14% for pressed.
    // NOTE: `from_white_alpha`/`from_black_alpha` treat their u8 as a *linear* alpha and
    // convert the premultiplied rgb to sRGB, which massively over-brightens white overlays
    // (alpha 18 renders as rgb 75). Use raw premultiplied rgba instead.
    let (hov, act) = if dark {
        (
            Color32::from_rgba_premultiplied(18, 18, 18, 18),
            Color32::from_rgba_premultiplied(36, 36, 36, 36),
        )
    } else {
        (
            Color32::from_rgba_premultiplied(22, 22, 22, 22),
            Color32::from_rgba_premultiplied(34, 34, 34, 34),
        )
    };
    w.hovered.weak_bg_fill = hov;
    w.hovered.bg_fill = hov;
    w.hovered.bg_stroke = egui::Stroke::new(1.0_f32, p.hover_stroke);
    w.hovered.fg_stroke = egui::Stroke::new(1.0_f32, p.fg_hover);
    w.hovered.rounding = egui::Rounding::same(ctl_r);
    w.hovered.expansion = 0.0;
    w.active.weak_bg_fill = act;
    w.active.bg_fill = act;
    w.active.bg_stroke = egui::Stroke::new(1.0_f32, p.accent);
    w.active.fg_stroke = egui::Stroke::new(1.0_f32, p.fg_active);
    w.active.rounding = egui::Rounding::same(ctl_r);
    w.active.expansion = 0.0;
    w.open.weak_bg_fill = hov;
    w.open.bg_fill = hov;
    w.open.rounding = egui::Rounding::same(ctl_r);
    v
}

/// Show a configured font path by its system display name, falling back to the file name.
fn font_display_name(path: &Path, fonts: &[(String, PathBuf)]) -> String {
    if let Some((name, _)) = fonts.iter().find(|(_, p)| same_path(path, p)) {
        return name.clone();
    }
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b || a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

fn truncate_text(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    Scan,
    Check,
    Update,
    Import,
    Push,
    Migrate,
    /// Moving the library folder to a new location.
    MoveLibrary,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Enabled,
    Pushed,
    Disabled,
    Workshop,
    Updates,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortBy {
    Name,
    Size,
    Modified,
    Status,
}

impl SortBy {
    fn label(self) -> &'static str {
        match self {
            SortBy::Name => "按名称",
            SortBy::Size => "按大小",
            SortBy::Modified => "按修改时间",
            SortBy::Status => "按更新状态",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ViewMode {
    List,
    Grid,
}

impl ViewMode {
    fn as_str(self) -> &'static str {
        match self {
            ViewMode::List => "list",
            ViewMode::Grid => "grid",
        }
    }

    fn from_str(s: &str) -> ViewMode {
        match s.trim().to_ascii_lowercase().as_str() {
            "grid" => ViewMode::Grid,
            _ => ViewMode::List,
        }
    }
}

enum Msg {
    ScanProgress { gen: u64, done: usize, total: usize },
    Scanned { gen: u64, addon: Box<Addon> },
    ScanDone { gen: u64, total: usize, failed: usize },
    Checked(Box<Addon>),
    CheckDone(CheckSummary),
    UpdateProgress { key: String, done: u64, total: u64 },
    Updated { key: String, addon: Box<Addon>, result: Result<(), String> },
    UpdateBatchDone { ok: usize, failed: usize, first_error: Option<String> },
    Imported { ok: usize, errors: Vec<String>, imported: Vec<String> },
    Pushed { result: Result<library::PushOutcome, String>, state: Box<LibraryState> },
    Migrated { result: Result<library::MigrateOutcome, String>, state: Box<LibraryState> },
    LibraryMoved {
        from: PathBuf,
        to: PathBuf,
        result: Result<library::MoveOutcome, String>,
    },
    LinkParsed { gen: u64, result: Result<Vec<WorkshopGroup>, String> },
    ThumbReady,
    DlProgress { id: String, done: u64, total: u64 },
    DlItemDone { id: String, result: Result<String, String> },
    DlBatchDone,
    IpTested(Result<ipselect::Selection, String>),
    AppUpdateChecked(Result<appupdate::CheckOutcome, String>),
}

#[derive(Clone)]
enum DlStatus {
    Idle,
    Queued,
    Downloading { done: u64, total: u64 },
    Done(String),
    Failed(String),
}

struct DlItemView {
    item: WorkshopItem,
    status: DlStatus,
    tex: Option<(egui::TextureId, Vec2)>,
    tex_tried: bool,
}

struct DlGroupView {
    root_id: String,
    title: String,
    url: String,
    kind: GroupKind,
    error: Option<String>,
    required_error: Option<String>,
    items: Vec<DlItemView>,
}

enum DlAction {
    Parse,
    OpenWorkshop(String),
    Download(Vec<WorkshopItem>),
    Cancel,
    OpenFolder,
}

fn dl_matches(item: &WorkshopItem, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    item.title.to_lowercase().contains(needle)
        || item.id.contains(needle)
        || item.filename.to_lowercase().contains(needle)
}

fn view_from_group(g: WorkshopGroup) -> DlGroupView {
    DlGroupView {
        root_id: g.root_id,
        title: g.title,
        url: g.url,
        kind: g.kind,
        error: g.error,
        required_error: g.required_error,
        items: g
            .items
            .into_iter()
            .map(|item| DlItemView {
                item,
                status: DlStatus::Idle,
                tex: None,
                tex_tried: false,
            })
            .collect(),
    }
}

enum RowAction {
    Select,
    Toggle(bool),
    OpenWorkshop(String),
    OpenFolder,
    CopyText(String),
    SetCategory(Option<Category>),
    Delete,
}

enum DetailAction {
    Toggle(bool),
    Delete,
    Update,
    CheckAll,
    OpenWorkshop(String),
    OpenFolder,
    SetCategory(Option<Category>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Appearance,
    Download,
    Folders,
    About,
}

#[derive(Clone)]
struct Toast {
    text: String,
    color: Color32,
    until: std::time::Instant,
}

struct TexEntry {
    handle: egui::TextureHandle,
    stamp: (u64, i64),
}

/// State of the side-by-side text diff window for one conflicting internal file.
struct DiffState {
    file: String,
    /// Addon keys in the conflict group (ComboBox choices).
    keys: Vec<String>,
    left: usize,
    right: usize,
    /// Pair `(left, right)` the cached rows were computed for.
    pair: (usize, usize),
    left_error: Option<String>,
    right_error: Option<String>,
    rows: Vec<textdiff::DiffRow>,
    diff_rows: usize,
}

/// Window/taskbar icon decoded from the same artwork that is embedded in the exe resource.
fn load_app_icon() -> Option<std::sync::Arc<egui::IconData>> {
    let bytes = include_bytes!("../assets/icon.png");
    let img = image::load_from_memory(bytes).ok()?.resize_exact(128, 128, image::imageops::FilterType::Lanczos3);
    let rgba = img.to_rgba8();
    Some(std::sync::Arc::new(egui::IconData {
        rgba: rgba.into_raw(),
        width: 128,
        height: 128,
    }))
}

pub fn run() -> Result<(), String> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("VPKeeper")
        .with_app_id("vpkeeper")
        .with_inner_size([1280.0, 820.0])
        .with_min_inner_size([980.0, 620.0]);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "VPKeeper",
        options,
        Box::new(|cc| {
            let cfg = config::load_config();
            setup_fonts(&cc.egui_ctx, cfg.font_path.as_deref().map(Path::new));
            apply_text_size(&cc.egui_ctx, cfg.font_size());
            cc.egui_ctx.set_zoom_factor(cfg.ui_scale());
            apply_theme(&cc.egui_ctx, cfg.theme_mode(), cfg.theme_style());
            Ok(Box::new(App::new(cfg)))
        }),
    )
    .map_err(|e| format!("无法创建窗口: {}", e))
}

/// Text-size multiplier relative to egui's default 12.5pt body text.
static FONT_SCALE_BITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000);

fn font_scale() -> f32 {
    f32::from_bits(FONT_SCALE_BITS.load(Ordering::Relaxed))
}

/// Scale a hard-coded font size by the user's "字体大小" setting.
fn fsz(size: f32) -> f32 {
    (size * font_scale() * 10.0).round() / 10.0
}

/// Install fonts: `custom` (if any) first for Proportional, then egui defaults, then a system CJK fallback.
fn setup_fonts(ctx: &egui::Context, custom: Option<&Path>) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = [
        "C:/Windows/Fonts/msyh.ttc",
        "C:/Windows/Fonts/msyh.ttf",
        "C:/Windows/Fonts/simhei.ttf",
        "C:/Windows/Fonts/Deng.ttf",
        "C:/Windows/Fonts/simsun.ttc",
        "C:/Windows/Fonts/msjh.ttc",
        "C:/Windows/Fonts/simkai.ttf",
    ];
    let mut has_cjk = false;
    for path in candidates {
        let Ok(bytes) = std::fs::read(path) else { continue };
        if bytes.is_empty() {
            continue;
        }
        fonts.font_data.insert("cjk".to_owned(), egui::FontData::from_owned(bytes));
        has_cjk = true;
        break;
    }
    let mut custom_ok = false;
    if let Some(p) = custom {
        if let Ok(bytes) = std::fs::read(p) {
            if !bytes.is_empty() {
                fonts
                    .font_data
                    .insert("custom".to_owned(), egui::FontData::from_owned(bytes));
                custom_ok = true;
            }
        }
    }
    let prop = fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default();
    if custom_ok {
        prop.insert(0, "custom".to_owned());
    }
    if has_cjk {
        prop.push("cjk".to_owned());
    }
    let mono = fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default();
    if custom_ok {
        mono.push("custom".to_owned());
    }
    if has_cjk {
        mono.push("cjk".to_owned());
    }
    ctx.set_fonts(fonts);
}

/// Apply the base text size: rebuild egui text styles and update the multiplier used by `fsz()`.
fn apply_text_size(ctx: &egui::Context, body: f32) {
    let body = body.clamp(config::MIN_FONT_SIZE, config::MAX_FONT_SIZE);
    FONT_SCALE_BITS.store(
        (body / config::DEFAULT_FONT_SIZE).to_bits(),
        Ordering::Relaxed,
    );
    use egui::{FontFamily, FontId, TextStyle};
    let mut styles = std::collections::BTreeMap::new();
    styles.insert(TextStyle::Small, FontId::new(body * 0.72, FontFamily::Proportional));
    styles.insert(TextStyle::Body, FontId::new(body, FontFamily::Proportional));
    styles.insert(TextStyle::Button, FontId::new(body, FontFamily::Proportional));
    styles.insert(TextStyle::Heading, FontId::new(body * 1.44, FontFamily::Proportional));
    styles.insert(TextStyle::Monospace, FontId::new(body * 0.96, FontFamily::Monospace));
    ctx.all_styles_mut(|style| style.text_styles = styles.clone());
}

/// Make sure the file is a font egui (ab_glyph) can load, so a bad pick cannot panic the app.
fn validate_font_file(path: &Path) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("无法读取字体文件: {}", e))?;
    if bytes.is_empty() {
        return Err("字体文件为空".to_string());
    }
    ab_glyph::FontVec::try_from_vec_and_index(bytes, 0)
        .map(|_| ())
        .map_err(|e| format!("不是有效的 TTF/OTF/TTC 字体: {}", e))
}

/// Value of a `--flag value` or `--flag=value` argument.
fn arg_value(flag: &str) -> Option<String> {
    let prefix = format!("{}=", flag);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == flag {
            return args.next();
        }
        if let Some(rest) = a.strip_prefix(&prefix) {
            return Some(rest.to_string());
        }
    }
    None
}

fn load_cached_thumb(ctx: &egui::Context, textures: &mut HashMap<(PathBuf, u32), TexEntry>, id: &str) -> Option<Option<(egui::TextureId, Vec2)>> {
    let path = config::thumbs_dir().join(format!("{}.img", id));
    if !path.is_file() {
        return None;
    }
    let tex = load_texture(ctx, textures, &path, 192, 108);
    Some(tex)
}

/// A newly picked library folder waiting for the 「迁移还是仅切换」 answer.
#[derive(Clone)]
struct PendingLibrary {
    from: PathBuf,
    to: PathBuf,
    source: library::DirStats,
    target: library::DirStats,
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
    }
}

struct App {
    dir: Option<PathBuf>,
    addons: Vec<Addon>,
    selected: Option<String>,
    search: String,
    filter: Filter,
    category_filter: Option<Category>,
    sort: SortBy,
    sort_asc: bool,
    view: ViewMode,
    sys_fonts: Vec<(String, PathBuf)>,
    font_filter: String,
    textures: HashMap<(PathBuf, u32), TexEntry>,
    op: Option<Op>,
    status: String,
    scan_gen: u64,
    scan_done: usize,
    scan_total: usize,
    check_done: usize,
    update_total: usize,
    update_finished: usize,
    batch_ok: usize,
    batch_failed: usize,
    update_errors: Vec<String>,
    update_progress: HashMap<String, (u64, u64)>,
    cancel: Arc<AtomicBool>,
    confirm_delete: Option<String>,
    /// Confirmation dialog before removing the push from the game folder.
    confirm_unpush: bool,
    /// First launch: ask where the mod library should be stored.
    first_run: bool,
    /// Newly chosen library folder, waiting for the migrate / switch-only decision.
    pending_library: Option<PendingLibrary>,
    /// Re-push enabled addons once a library move's rescan finishes.
    push_after_scan: bool,
    alert: Option<(String, String)>,
    cfg: config::Config,
    show_settings: bool,
    settings_tab: SettingsTab,
    settings_msg: Option<(String, bool)>,
    ip_testing: bool,
    ip_error: Option<String>,
    ip_fixed_input: String,
    show_dl: bool,
    dl_input: String,
    dl_groups: Vec<DlGroupView>,
    dl_error: Option<String>,
    dl_only_dl: bool,
    dl_search: String,
    dl_focus_once: bool,
    dl_parsing: bool,
    dl_parse_gen: u64,
    dl_thumbs_pending: usize,
    dl_running: bool,
    dl_total: usize,
    dl_finished: usize,
    dl_ok: usize,
    dl_failed: usize,
    dl_errors: Vec<String>,
    dl_cancel: Arc<AtomicBool>,
    focus_search: bool,
    toast: Option<Toast>,
    conflicts: ConflictIndex,
    conflicts_dirty: bool,
    show_conflicts: bool,
    /// Ignore-rules editor dialog (opened from the conflict window).
    show_conflict_rules: bool,
    conflict_rules_buf: String,
    /// Addon key whose conflict-ignore dialog is open.
    conflict_ignore_key: Option<String>,
    /// Side-by-side text comparison window.
    conflict_diff: Option<DiffState>,
    /// Game `left4dead2/addons` folder that push writes into (links + addonlist.txt).
    game_dir: Option<PathBuf>,
    /// State of the mod library (`self.dir`): enabled flags, last push record.
    lib_state: LibraryState,
    /// Whether the game folder currently matches the library's enabled set.
    push_synced: bool,
    /// Library addon key -> link file name for mods currently exposed in the game folder.
    pushed_keys: HashMap<String, String>,
    /// Right-hand detail panel folded away via the divider arrow.
    detail_collapsed: bool,
    push_state_dirty: bool,
    /// Set after a library change; auto-push runs once the app is idle.
    auto_push_pending: bool,
    scan_after_push: bool,
    /// Version check state for the running VPKeeper.exe.
    upd_checking: bool,
    /// True when the in-flight check was started manually (shows toasts/alerts).
    upd_manual_check: bool,
    upd_result: Option<Result<appupdate::CheckOutcome, String>>,
    upd_dialog: bool,
    /// Set when opening the download link in the browser failed.
    upd_open_error: Option<String>,
    upd_auto_started: bool,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

impl App {
    fn new(mut cfg: config::Config) -> Self {
        let (tx, rx) = mpsc::channel();
        let same = |a: &Path, b: &Path| -> bool {
            match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
                (Ok(x), Ok(y)) => x == y,
                _ => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
            }
        };
        // First launch (no config yet): don't silently pick a folder — ask the user where the
        // mod library should live. Afterwards: configured path, otherwise `<Documents>\L4D2-Mods`.
        let first_run = !config::config_path().exists() && cfg.library_dir.is_none();
        let dir = if first_run {
            None
        } else {
            cfg.library_dir
                .as_ref()
                .map(PathBuf::from)
                .filter(|p| p.is_dir())
                .or_else(|| {
                    let d = config::default_library_dir();
                    std::fs::create_dir_all(&d).ok().map(|_| d)
                })
        };
        // Game addons folder (push target): configured path, otherwise auto-detected.
        let game_dir = cfg
            .addons_dir
            .as_ref()
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .or_else(config::detect_addons_dir)
            .filter(|g| dir.as_deref().map(|d| !same(d, g)).unwrap_or(true));
        if let Some(d) = &dir {
            cfg.library_dir = Some(d.to_string_lossy().into_owned());
        }
        if let Some(g) = &game_dir {
            cfg.addons_dir = Some(g.to_string_lossy().into_owned());
        }
        if dir.is_some() {
            let _ = config::save_config(&cfg);
        }
        let lib_state = dir.as_ref().map(|d| library::load(d)).unwrap_or_default();
        let ip_fixed_initial = cfg.ip_fixed();
        let view = ViewMode::from_str(cfg.view_mode.as_deref().unwrap_or(""));
        let mut app = App {
            dir,
            addons: Vec::new(),
            selected: None,
            search: String::new(),
            filter: Filter::All,
            category_filter: None,
            sort: SortBy::Name,
            sort_asc: true,
            view,
            sys_fonts: Vec::new(),
            font_filter: String::new(),
            textures: HashMap::new(),
            op: None,
            status: String::new(),
            scan_gen: 0,
            scan_done: 0,
            scan_total: 0,
            check_done: 0,
            update_total: 0,
            update_finished: 0,
            batch_ok: 0,
            batch_failed: 0,
            update_errors: Vec::new(),
            update_progress: HashMap::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            confirm_delete: None,
            confirm_unpush: false,
            first_run,
            pending_library: None,
            push_after_scan: false,
            alert: None,
            cfg,
            show_settings: std::env::args().any(|a| a == "--settings"),
            settings_tab: SettingsTab::Appearance,
            settings_msg: None,
            ip_testing: false,
            ip_error: None,
            ip_fixed_input: ip_fixed_initial,
            show_dl: false,
            dl_input: String::new(),
            dl_groups: Vec::new(),
            dl_error: None,
            dl_only_dl: true,
            dl_search: String::new(),
            dl_focus_once: false,
            dl_parsing: false,
            dl_parse_gen: 0,
            dl_thumbs_pending: 0,
            dl_running: false,
            dl_total: 0,
            dl_finished: 0,
            dl_ok: 0,
            dl_failed: 0,
            dl_errors: Vec::new(),
            dl_cancel: Arc::new(AtomicBool::new(false)),
            focus_search: false,
            toast: None,
            conflicts: ConflictIndex::default(),
            conflicts_dirty: false,
            show_conflicts: std::env::args().any(|a| a == "--conflicts"),
            show_conflict_rules: false,
            conflict_rules_buf: String::new(),
            conflict_ignore_key: None,
            conflict_diff: None,
            game_dir,
            lib_state,
            push_synced: false,
            pushed_keys: HashMap::new(),
            detail_collapsed: false,
            push_state_dirty: true,
            auto_push_pending: false,
            scan_after_push: false,
            upd_checking: false,
            upd_manual_check: false,
            upd_result: None,
            upd_dialog: false,
            upd_open_error: None,
            upd_auto_started: false,
            tx,
            rx,
        };
        if let Some(link) = arg_value("--download") {
            app.show_dl = true;
            app.dl_input = link;
            app.start_parse();
        }
        if app.dir.is_some() {
            app.start_scan();
            // Bring the game folder in line with the library on startup when auto push is on.
            // A manual "移除推送" pauses auto push until the user pushes again.
            app.auto_push_pending = app.cfg.auto_push() && app.game_dir.is_some() && !app.lib_state.push_paused;
        } else if app.first_run {
            app.status = "首次使用：请先选择模组库保存位置".to_string();
        } else {
            app.status = "未设置模组库目录，请点击「选择模组库…」".to_string();
        }
        app
    }

    fn is_busy(&self) -> bool {
        self.op.is_some()
    }

    /// Apply the configured manual category override (if any) to a freshly built addon.
    fn apply_category_override(&self, a: &mut Addon) {
        if let Some(c) = self.cfg.category_override(&a.key) {
            a.category.effective = c;
            a.category.manual = true;
        }
    }

    /// Set (or clear, with `None`) the manual category of the addon at `idx`.
    fn set_category(&mut self, idx: usize, cat: Option<Category>) {
        let Some(key) = self.addons.get(idx).map(|a| a.key.clone()) else { return };
        match cat {
            Some(c) => {
                self.cfg.category_overrides.insert(key.clone(), c.id().to_string());
            }
            None => {
                self.cfg.category_overrides.remove(&key);
            }
        }
        self.save_settings();
        let mut toast_text = String::new();
        if let Some(a) = self.addons.get_mut(idx) {
            a.category.effective = cat.unwrap_or(a.category.inferred);
            a.category.manual = cat.is_some();
            toast_text = match cat {
                Some(c) => format!("已将「{}」分类为 {}", clip_chars(a.title.trim(), 28), c.label()),
                None => format!(
                    "「{}」已恢复自动分类：{}",
                    clip_chars(a.title.trim(), 28),
                    a.category.inferred.label()
                ),
            };
        }
        if !toast_text.is_empty() {
            self.toast(toast_text, color_ok());
        }
    }

    /// Recompute conflicts between enabled addons with the FireAxe-style rules: built-in and
    /// user ignore rules, per-addon opt-outs / ignored files, and content comparison.
    fn refresh_conflicts(&mut self) {
        let cfg = self.cfg.conflict_config();
        let idx = {
            let candidates: Vec<conflict::Candidate> = self
                .addons
                .iter()
                .filter(|a| a.enabled && !a.files.is_empty())
                .map(|a| conflict::Candidate {
                    key: a.key.as_str(),
                    vpk: a.path.as_path(),
                    files: a.files.as_slice(),
                })
                .collect();
            conflict::analyze(&candidates, &cfg)
        };
        self.conflicts = idx;
        self.conflicts_dirty = false;
    }

    fn counts(&self) -> (usize, usize, usize, usize) {
        let total = self.addons.len();
        let enabled = self.addons.iter().filter(|a| a.enabled).count();
        let workshop = self.addons.iter().filter(|a| a.is_workshop()).count();
        let updates = self.addons.iter().filter(|a| a.update.is_available()).count();
        (total, enabled, workshop, updates)
    }

    fn start_scan(&mut self) {
        let Some(dir) = self.dir.clone() else { return };
        self.scan_gen += 1;
        let gen = self.scan_gen;
        self.op = Some(Op::Scan);
        self.addons.clear();
        self.conflicts = ConflictIndex::default();
        self.conflicts_dirty = false;
        self.update_progress.clear();
        self.check_done = 0;
        self.scan_done = 0;
        self.scan_total = 0;
        self.status = "正在扫描模组库…".to_string();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            model::scan_addons(&dir, |ev| match ev {
                ScanEvent::Progress { done, total } => {
                    let _ = tx.send(Msg::ScanProgress { gen, done, total });
                }
                ScanEvent::Addon(a) => {
                    let _ = tx.send(Msg::Scanned { gen, addon: a });
                }
                ScanEvent::Finished { total, failed } => {
                    let _ = tx.send(Msg::ScanDone { gen, total, failed });
                }
            });
        });
    }

    fn pick_library_dir(&mut self) {
        if self.is_busy() {
            return;
        }
        let Some(folder) = rfd::FileDialog::new()
            .set_title("选择模组库文件夹（存放 VPK，不要选游戏的 addons）")
            .pick_folder()
        else {
            return;
        };
        self.library_folder_chosen(folder);
    }

    /// Handle a folder picked for the mod library. On first launch it is adopted directly;
    /// later, when the current library still holds files, the user is asked whether to
    /// migrate them to the new folder.
    fn library_folder_chosen(&mut self, folder: PathBuf) {
        if self.first_run {
            if !self.ensure_library_target(&folder) {
                return;
            }
            self.first_run = false;
            self.switch_library_dir(folder, false);
            self.toast("已设置模组库位置", color_ok());
            return;
        }
        if !self.check_library_target(&folder) {
            return;
        }
        if self.dir.as_deref().map(|d| paths_equal(d, &folder)).unwrap_or(false) {
            self.toast("已经是当前模组库", color_ok());
            return;
        }
        let Some(old) = self.dir.clone() else {
            self.switch_library_dir(folder, false);
            return;
        };
        let source = library::dir_stats(&old);
        if source.files > 0 {
            let target = library::dir_stats(&folder);
            self.pending_library = Some(PendingLibrary {
                from: old,
                to: folder,
                source,
                target,
            });
        } else {
            self.switch_library_dir(folder, false);
        }
    }

    /// A library folder must exist and must not be the game's `addons` folder.
    fn check_library_target(&mut self, dir: &Path) -> bool {
        if !dir.is_dir() {
            self.alert = Some(("目录无效".to_string(), format!("不是有效目录: {}", dir.display())));
            return false;
        }
        if let Some(g) = &self.game_dir {
            if paths_equal(g, dir) {
                self.alert = Some((
                    "目录冲突".to_string(),
                    "模组库不能和游戏的 addons 目录相同：请另选一个文件夹作为模组库（例如 D:\\L4D2-Mods）。".to_string(),
                ));
                return false;
            }
        }
        true
    }

    /// Like [`Self::check_library_target`], but creates the folder first (default location).
    fn ensure_library_target(&mut self, dir: &Path) -> bool {
        if let Err(e) = std::fs::create_dir_all(dir) {
            self.alert = Some((
                "目录无效".to_string(),
                format!("无法创建文件夹 {}: {}", dir.display(), e),
            ));
            return false;
        }
        self.check_library_target(dir)
    }

    /// Point the app at `dir` (saving the config and rescanning). With `repush_links` the
    /// enabled addons are pushed again once the scan finishes, so game links left dangling
    /// by moving the library are re-created at the new location.
    fn switch_library_dir(&mut self, dir: PathBuf, repush_links: bool) {
        let _ = std::fs::create_dir_all(&dir);
        self.dir = Some(dir.clone());
        self.cfg.library_dir = Some(dir.to_string_lossy().into_owned());
        self.lib_state = library::load(&dir);
        self.selected = None;
        self.auto_push_pending = false;
        self.push_synced = false;
        self.push_state_dirty = true;
        if let Err(e) = config::save_config(&self.cfg) {
            self.status = format!("保存配置失败: {}", e);
        }
        let has_pushed = self.lib_state.last_push.is_some() && !self.lib_state.push_paused;
        self.push_after_scan = repush_links && self.game_dir.is_some() && has_pushed;
        self.start_scan();
    }

    fn start_library_move(&mut self, from: PathBuf, to: PathBuf) {
        if self.op.is_some() || self.dl_running {
            return;
        }
        self.op = Some(Op::MoveLibrary);
        self.status = "正在迁移模组库…".to_string();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = library::move_library(&from, &to);
            let _ = tx.send(Msg::LibraryMoved { from, to, result });
        });
    }

    fn pick_game_dir(&mut self) {
        if self.is_busy() {
            return;
        }
        let Some(folder) = rfd::FileDialog::new()
            .set_title("选择 Left 4 Dead 2 的 addons 目录（或游戏根目录）")
            .pick_folder()
        else {
            return;
        };
        self.set_game_dir(config::normalize_addons_dir(&folder));
    }

    fn set_game_dir(&mut self, dir: PathBuf) {
        if !dir.is_dir() {
            self.alert = Some(("目录无效".to_string(), format!("不是有效目录: {}", dir.display())));
            return;
        }
        if let Some(l) = &self.dir {
            let same = match (std::fs::canonicalize(l), std::fs::canonicalize(&dir)) {
                (Ok(x), Ok(y)) => x == y,
                _ => l.to_string_lossy().eq_ignore_ascii_case(&dir.to_string_lossy()),
            };
            if same {
                self.alert = Some((
                    "目录冲突".to_string(),
                    "游戏 addons 目录不能和模组库相同：请选择 Left 4 Dead 2/left4dead2/addons。".to_string(),
                ));
                return;
            }
        }
        self.game_dir = Some(dir.clone());
        self.cfg.addons_dir = Some(dir.to_string_lossy().into_owned());
        if let Err(e) = config::save_config(&self.cfg) {
            self.status = format!("保存配置失败: {}", e);
        }
        self.push_state_dirty = true;
        self.request_push();
        self.toast("已设置游戏 addons 目录", color_ok());
    }

    /// Auto-detect the game's addons folder and use it as push target (returns true when found).
    fn auto_detect_game_dir(&mut self) -> bool {
        match config::detect_addons_dir() {
            Some(g) => {
                self.set_game_dir(g);
                true
            }
            None => false,
        }
    }

    /// Queue a push after the next idle moment when auto push is enabled.
    /// Manual "移除推送" pauses auto push until the next explicit push.
    /// Freshly installed addons must never be hidden by an active filter or search:
    /// reset to 「全部」with no category / search and report whether anything was cleared.
    fn reveal_installed_addons(&mut self) -> bool {
        let had = self.filter != Filter::All
            || self.category_filter.is_some()
            || !self.search.trim().is_empty();
        if had {
            self.filter = Filter::All;
            self.category_filter = None;
            self.search.clear();
        }
        had
    }

    fn request_push(&mut self) {
        if self.cfg.auto_push()
            && !self.lib_state.push_paused
            && self.game_dir.is_some()
            && self.dir.is_some()
        {
            self.auto_push_pending = true;
        }
    }

    fn refresh_push_state(&mut self) {
        self.push_synced = match (&self.dir, &self.game_dir) {
            (Some(lib), Some(game)) => library::in_sync(lib, game, &self.lib_state),
            _ => false,
        };
        self.pushed_keys = match (&self.dir, &self.game_dir) {
            (Some(lib), Some(game)) => library::pushed_keys(lib, game, &self.lib_state)
                .into_iter()
                .collect(),
            _ => HashMap::new(),
        };
        self.push_state_dirty = false;
    }

    fn start_push(&mut self) {
        if self.op.is_some() {
            return;
        }
        let (Some(lib), Some(game)) = (self.dir.clone(), self.game_dir.clone()) else {
            return;
        };
        // An explicit push always lifts a previous "移除推送" pause.
        if self.lib_state.push_paused {
            self.lib_state.push_paused = false;
            let _ = library::save(&lib, &self.lib_state);
        }
        let mut state = self.lib_state.clone();
        self.op = Some(Op::Push);
        self.status = "正在推送到游戏 addons…".to_string();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = library::push(&lib, &game, &mut state);
            let _ = tx.send(Msg::Pushed {
                result,
                state: Box::new(state),
            });
        });
    }

    fn start_migrate(&mut self) {
        if self.op.is_some() {
            return;
        }
        let (Some(lib), Some(game)) = (self.dir.clone(), self.game_dir.clone()) else {
            return;
        };
        let mut state = self.lib_state.clone();
        self.op = Some(Op::Migrate);
        self.status = "正在把游戏 addons 里的 mod 迁移到模组库…".to_string();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = library::migrate_from_game(&game, &lib, &mut state);
            let _ = tx.send(Msg::Migrated {
                result,
                state: Box::new(state),
            });
        });
    }

    /// Remove all links / addonlist entries this tool manages from the game addons folder.
    fn unpush_now(&mut self) {
        let Some(game) = self.game_dir.clone() else { return };
        match library::unpush(&game) {
            Ok(removed) => {
                self.lib_state.last_push = None;
                // Auto-push may still be enabled in the settings: remember the user's
                // intent so the links do not silently come back on the next toggle
                // or restart. The next explicit push clears the flag.
                self.lib_state.push_paused = true;
                if let Some(lib) = &self.dir {
                    let _ = library::save(lib, &self.lib_state);
                }
                self.push_state_dirty = true;
                self.status = format!("已从游戏 addons 移除 {} 个推送链接，自动推送已暂停", removed);
                self.toast("已移除推送并暂停自动推送；点「推送到游戏」可恢复", color_ok());
            }
            Err(e) => {
                self.alert = Some(("移除推送失败".to_string(), e));
            }
        }
    }

    fn start_import_dialog(&mut self) {
        if self.is_busy() {
            return;
        }
        if self.dir.is_none() {
            self.status = "请先选择模组库目录".to_string();
            return;
        }
        let Some(files) = rfd::FileDialog::new()
            .set_title("选择要导入到模组库的 .vpk 文件")
            .add_filter("VPK 模组", &["vpk"])
            .pick_files()
        else {
            return;
        };
        if files.is_empty() {
            return;
        }
        self.start_import_files(files);
    }

    fn start_import_files(&mut self, files: Vec<PathBuf>) {
        if self.is_busy() {
            return;
        }
        let Some(dir) = self.dir.clone() else {
            self.alert = Some((
                "无法导入".to_string(),
                "请先在主界面选择模组库目录。".to_string(),
            ));
            return;
        };
        let files: Vec<PathBuf> = files
            .into_iter()
            .filter(|f| {
                f.extension()
                    .map(|e| e.eq_ignore_ascii_case("vpk"))
                    .unwrap_or(false)
            })
            .collect();
        if files.is_empty() {
            self.status = "没有找到 .vpk 文件".to_string();
            return;
        }
        self.op = Some(Op::Import);
        self.status = format!("正在导入 {} 个文件到模组库…", files.len());
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let mut ok = 0usize;
            let mut imported: Vec<String> = Vec::new();
            let mut errors = Vec::new();
            for f in &files {
                match model::import_vpk(&dir, f) {
                    Ok(dst) => {
                        ok += 1;
                        if let Some(name) = dst.file_name() {
                            imported.push(name.to_string_lossy().into_owned());
                        }
                    }
                    Err(e) => errors.push(format!(
                        "{}: {}",
                        f.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
                        e
                    )),
                }
            }
            let _ = tx.send(Msg::Imported { ok, errors, imported });
        });
    }

    fn start_check(&mut self) {
        if self.is_busy() {
            return;
        }
        if self.addons.iter().all(|a| a.workshop_id.is_none()) {
            self.alert = Some((
                "无法检查更新".to_string(),
                "没有识别到工坊来源的 mod（需要 .meta 文件或纯数字文件名）。".to_string(),
            ));
            return;
        }
        self.op = Some(Op::Check);
        self.check_done = 0;
        self.status = "正在检查工坊更新…".to_string();
        let tx = self.tx.clone();
        let snapshot = self.addons.clone();
        std::thread::spawn(move || {
            let mut list = snapshot;
            let summary = update::check_updates_with(&mut list, |a| {
                let _ = tx.send(Msg::Checked(Box::new(a.clone())));
            });
            let _ = tx.send(Msg::CheckDone(summary));
        });
    }

    fn start_update_one(&mut self, key: String) {
        if self.is_busy() {
            return;
        }
        let Some(dir) = self.dir.clone() else { return };
        let Some(addon) = self.addons.iter().find(|a| a.key == key).cloned() else { return };
        if !addon.update.is_available() {
            self.alert = Some((
                "无法更新".to_string(),
                "该 mod 当前没有可用的更新，请先点击「检查更新」。".to_string(),
            ));
            return;
        }
        self.start_updates(vec![addon], dir);
    }

    fn start_update_all(&mut self) {
        if self.is_busy() {
            return;
        }
        let Some(dir) = self.dir.clone() else { return };
        let targets: Vec<Addon> = self
            .addons
            .iter()
            .filter(|a| a.update.is_available())
            .cloned()
            .collect();
        if targets.is_empty() {
            return;
        }
        self.start_updates(targets, dir);
    }

    fn start_updates(&mut self, targets: Vec<Addon>, dir: PathBuf) {
        self.op = Some(Op::Update);
        self.cancel.store(false, Ordering::Relaxed);
        self.update_total = targets.len();
        self.update_finished = 0;
        self.batch_ok = 0;
        self.batch_failed = 0;
        self.update_errors.clear();
        self.status = format!("开始更新 {} 个 mod…", targets.len());
        let tx = self.tx.clone();
        let cancel = self.cancel.clone();
        std::thread::spawn(move || {
            let temp = dir.join("temp");
            let mut ok = 0usize;
            let mut failed = 0usize;
            let mut first_error: Option<String> = None;
            for mut addon in targets {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let key = addon.key.clone();
                let tx2 = tx.clone();
                let key_progress = key.clone();
                let res = update::perform_update(&mut addon, &temp, &cancel, move |done, total| {
                    let _ = tx2.send(Msg::UpdateProgress {
                        key: key_progress.clone(),
                        done,
                        total,
                    });
                });
                match &res {
                    Ok(()) => ok += 1,
                    Err(e) => {
                        failed += 1;
                        if first_error.is_none() {
                            first_error = Some(format!("{}: {}", addon.key, e));
                        }
                    }
                }
                let _ = tx.send(Msg::Updated {
                    key,
                    addon: Box::new(addon),
                    result: res,
                });
            }
            let _ = tx.send(Msg::UpdateBatchDone { ok, failed, first_error });
        });
    }

    /// Enable/disable inside the library state only; the game folder is updated by push.
    fn toggle_addon(&mut self, idx: usize, enable: bool) {
        let Some(dir) = self.dir.clone() else { return };
        let Some(addon) = self.addons.get(idx).cloned() else { return };
        let prev = self.lib_state.is_enabled(&addon.key);
        self.lib_state.set_enabled(&addon.key, enable);
        if let Err(e) = library::save(&dir, &self.lib_state) {
            self.lib_state.set_enabled(&addon.key, prev);
            self.alert = Some(("操作失败".to_string(), format!("保存模组库状态失败: {}", e)));
            return;
        }
        if let Some(a) = self.addons.get_mut(idx) {
            a.enabled = enable;
        }
        self.conflicts_dirty = true;
        self.push_state_dirty = true;
        let will_push = self.cfg.auto_push() && self.game_dir.is_some();
        self.request_push();
        let suffix = if self.game_dir.is_none() {
            "未设置游戏 addons 目录，尚未推送"
        } else if will_push {
            "正在推送到游戏…"
        } else {
            "待推送（点击「推送到游戏」生效）"
        };
        self.status = format!(
            "已{} {}（{}）",
            if enable { "启用" } else { "禁用" },
            addon.title,
            suffix
        );
        self.toast(
            format!(
                "已{}「{}」，{}",
                if enable { "启用" } else { "禁用" },
                clip_chars(addon.title.trim(), 36),
                suffix
            ),
            color_ok(),
        );
    }

    fn apply_detail_action(&mut self, key: String, action: DetailAction) {
        match action {
            DetailAction::Toggle(en) => {
                if let Some(idx) = self.addons.iter().position(|a| a.key == key) {
                    self.toggle_addon(idx, en);
                }
            }
            DetailAction::Delete => {
                self.confirm_delete = Some(key);
            }
            DetailAction::Update => self.start_update_one(key),
            DetailAction::CheckAll => self.start_check(),
            DetailAction::OpenWorkshop(id) => util::open_url(&util::workshop_url(&id)),
            DetailAction::OpenFolder => {
                if let Some(a) = self.addons.iter().find(|a| a.key == key) {
                    if let Some(dir) = a.path.parent() {
                        util::open_folder(dir, Some(&a.path));
                    }
                }
            }
            DetailAction::SetCategory(cat) => {
                if let Some(idx) = self.addons.iter().position(|a| a.key == key) {
                    self.set_category(idx, cat);
                }
            }
        }
    }

    fn start_parse(&mut self) {
        if self.dl_parsing || self.dl_running {
            return;
        }
        let input = self.dl_input.trim().to_string();
        if input.is_empty() {
            self.dl_error = Some("请输入创意工坊链接或 ID".to_string());
            return;
        }
        self.dl_parse_gen += 1;
        let gen = self.dl_parse_gen;
        self.dl_parsing = true;
        self.dl_error = None;
        self.dl_groups.clear();
        self.dl_thumbs_pending = 0;
        self.status = "正在解析创意工坊链接…".to_string();
        let dir = self.dir.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = workshop::resolve_links(&input, dir.as_deref());
            let _ = tx.send(Msg::LinkParsed { gen, result });
        });
    }

    fn spawn_thumb_downloads(&mut self) {
        let dir = config::thumbs_dir();
        let mut queue: Vec<(String, String)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for g in &self.dl_groups {
            for it in &g.items {
                if it.item.preview_url.is_empty() || !seen.insert(it.item.id.clone()) {
                    continue;
                }
                let path = dir.join(format!("{}.img", it.item.id));
                let cached = std::fs::metadata(&path).map(|m| m.len() > 0).unwrap_or(false);
                if !cached {
                    queue.push((it.item.id.clone(), it.item.preview_url.clone()));
                }
            }
        }
        self.dl_thumbs_pending = queue.len();
        if queue.is_empty() {
            return;
        }
        let queue = Arc::new(std::sync::Mutex::new(queue.into_iter()));
        let workers = 4.min(self.dl_thumbs_pending);
        for _ in 0..workers {
            let q = queue.clone();
            let tx = self.tx.clone();
            let dir = dir.clone();
            std::thread::spawn(move || loop {
                let next = match q.lock() {
                    Ok(mut guard) => guard.next(),
                    Err(_) => None,
                };
                let Some((id, url)) = next else { break };
                if let Ok(bytes) = steam::http_get_bytes(&url, 2 * 1024 * 1024) {
                    if !bytes.is_empty() {
                        let _ = std::fs::create_dir_all(&dir);
                        let _ = std::fs::write(dir.join(format!("{}.img", id)), &bytes);
                    }
                }
                let _ = tx.send(Msg::ThumbReady);
            });
        }
    }

    fn start_download(&mut self, items: Vec<WorkshopItem>) {
        if self.dl_running {
            return;
        }
        let Some(dir) = self.dir.clone() else {
            self.alert = Some((
                "无法下载".to_string(),
                "请先在主界面选择模组库目录。".to_string(),
            ));
            return;
        };
        if matches!(self.op, Some(Op::Update) | Some(Op::Import)) {
            self.status = "当前有更新/导入任务在进行，请稍后再下载".to_string();
            return;
        }
        let items: Vec<WorkshopItem> = items.into_iter().filter(|i| i.downloadable).collect();
        if items.is_empty() {
            return;
        }
        self.dl_running = true;
        self.dl_cancel.store(false, Ordering::Relaxed);
        self.dl_total = items.len();
        self.dl_finished = 0;
        self.dl_ok = 0;
        self.dl_failed = 0;
        self.dl_errors.clear();
        let ids: HashSet<String> = items.iter().map(|i| i.id.clone()).collect();
        for g in &mut self.dl_groups {
            for it in &mut g.items {
                if ids.contains(&it.item.id) && it.item.downloadable {
                    it.status = DlStatus::Queued;
                }
            }
        }
        let workers = self.cfg.max_concurrent_downloads();
        self.status = format!(
            "开始从创意工坊下载 {} 个物品（同时下载 {} 个）…",
            items.len(),
            workers.min(items.len())
        );
        let tx = self.tx.clone();
        let cancel = self.dl_cancel.clone();
        std::thread::spawn(move || {
            // Bounded pool (LytVPK style): up to `workers` items download at once, the rest wait
            // in a queue. Progress/finish messages are keyed by workshop id, so out-of-order
            // completions update the right card.
            let cancel_worker = cancel.clone();
            let tx_worker = tx.clone();
            workshop::run_download_pool(items, workers, &cancel, move |item| {
                let id = item.id.clone();
                let id_prog = id.clone();
                let tx_prog = tx_worker.clone();
                let res = workshop::download_and_install(&dir, &item, &cancel_worker, move |done, total| {
                    let _ = tx_prog.send(Msg::DlProgress {
                        id: id_prog.clone(),
                        done,
                        total,
                    });
                });
                let _ = tx_worker.send(Msg::DlItemDone {
                    id,
                    result: res.map(|p| p.to_string_lossy().into_owned()),
                });
            });
            let _ = tx.send(Msg::DlBatchDone);
        });
    }

    fn apply_dl_action(&mut self, act: DlAction) {
        match act {
            DlAction::Parse => self.start_parse(),
            DlAction::OpenWorkshop(url) => util::open_url(&url),
            DlAction::Download(items) => self.start_download(items),
            DlAction::Cancel => {
                self.dl_cancel.store(true, Ordering::Relaxed);
                self.status = "正在取消下载…".to_string();
            }
            DlAction::OpenFolder => {
                if let Some(d) = &self.dir {
                    util::open_folder(d, None);
                }
            }
        }
    }

    fn drain_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::ScanProgress { gen, done, total } => {
                    if gen == self.scan_gen {
                        self.scan_done = done;
                        self.scan_total = total;
                    }
                }
                Msg::Scanned { gen, addon } => {
                    if gen == self.scan_gen {
                        let mut a = *addon;
                        // Enabled flags come from the library state, never from the folder layout.
                        a.enabled = self.lib_state.is_enabled(&a.key);
                        self.apply_category_override(&mut a);
                        self.addons.push(a);
                    }
                }
                Msg::ScanDone { gen, total, failed, .. } => {
                    if gen != self.scan_gen {
                        continue;
                    }
                    if self.op == Some(Op::Scan) {
                        self.op = None;
                    }
                    if let Some(sel) = &self.selected {
                        if !self.addons.iter().any(|a| &a.key == sel) {
                            self.selected = None;
                        }
                    }
                    // Drop state entries whose VPK disappeared from the library folder.
                    if let Some(dir) = &self.dir {
                        let before = self.lib_state.addons.len();
                        self.lib_state.retain_existing(dir);
                        if self.lib_state.addons.len() != before {
                            let _ = library::save(dir, &self.lib_state);
                        }
                    }
                    let enabled = self.addons.iter().filter(|a| a.enabled).count();
                    let workshop = self.addons.iter().filter(|a| a.is_workshop()).count();
                    self.status = format!(
                        "扫描完成: {} 个 mod（启用 {}，工坊来源 {}，解析失败 {}）",
                        total, enabled, workshop, failed
                    );
                    self.conflicts_dirty = true;
                    self.push_state_dirty = true;
                    if self.push_after_scan {
                        self.push_after_scan = false;
                        if self.game_dir.is_some()
                            && self.dir.is_some()
                            && !self.lib_state.push_paused
                            && !self.cfg.auto_push()
                        {
                            // Links left by the old library location are dangling now:
                            // re-point them without waiting for a manual push.
                            self.start_push();
                        } else if self.game_dir.is_some() && !self.lib_state.push_paused {
                            self.request_push();
                        }
                    }
                }
                Msg::Checked(addon) => {
                    let a = *addon;
                    if let Some(pos) = self.addons.iter().position(|x| x.key == a.key) {
                        self.addons[pos] = a;
                    }
                    self.check_done += 1;
                }
                Msg::CheckDone(s) => {
                    if self.op == Some(Op::Check) {
                        self.op = None;
                    }
                    self.status = format!(
                        "更新检查完成: 已检查 {} 个，有更新 {}，不可用 {}，失败 {}{}",
                        s.checked,
                        s.updates,
                        s.unavailable,
                        s.failed,
                        s.first_error.map(|e| format!("（{}）", e)).unwrap_or_default()
                    );
                }
                Msg::UpdateProgress { key, done, total } => {
                    self.update_progress.insert(key, (done, total));
                }
                Msg::Updated { key, addon, result } => {
                    self.update_progress.remove(&key);
                    self.update_finished += 1;
                    let mut new_addon = *addon;
                    if result.is_ok() {
                        model::refresh_index(&mut new_addon);
                    }
                    self.apply_category_override(&mut new_addon);
                    self.conflicts_dirty = true;
                    self.push_state_dirty = true;
                    let prev_preview = self
                        .addons
                        .iter()
                        .find(|x| x.key == key)
                        .and_then(|x| x.preview_path.clone());
                    let new_preview = new_addon.preview_path.clone();
                    if let Some(pos) = self.addons.iter().position(|x| x.key == key) {
                        self.addons[pos] = new_addon;
                    }
                    for p in [prev_preview, new_preview].into_iter().flatten() {
                        self.textures.retain(|(path, _), _| path != &p);
                    }
                    match result {
                        Ok(()) => {
                            self.batch_ok += 1;
                            self.status = format!(
                                "已更新 {}/{}: {}",
                                self.update_finished.min(self.update_total),
                                self.update_total,
                                key
                            );
                        }
                        Err(e) => {
                            self.batch_failed += 1;
                            self.update_errors.push(format!("{}: {}", key, e));
                            self.status = format!("更新失败 {}: {}", key, e);
                        }
                    }
                }
                Msg::UpdateBatchDone { first_error, .. } => {
                    if self.op == Some(Op::Update) {
                        self.op = None;
                    }
                    let ok = self.batch_ok;
                    let failed = self.batch_failed;
                    let mut errs = std::mem::take(&mut self.update_errors);
                    if errs.is_empty() {
                        if let Some(e) = first_error {
                            errs.push(e);
                        }
                    }
                    let cancelled = self.cancel.load(Ordering::Relaxed);
                    self.cancel.store(false, Ordering::Relaxed);
                    if ok > 0 {
                        // Updated files changed size/mtime: a copied push must be refreshed.
                        self.push_state_dirty = true;
                        self.request_push();
                    }
                    self.status = if cancelled {
                        format!("已取消更新（成功 {}，失败 {}）", ok, failed)
                    } else if failed == 0 {
                        format!("更新完成: 成功 {} 个", ok)
                    } else {
                        format!("更新结束: 成功 {}，失败 {}", ok, failed)
                    };
                    if !errs.is_empty() {
                        let mut msg = errs.join("\n");
                        if msg.chars().count() > 900 {
                            msg = format!("{}…", msg.chars().take(900).collect::<String>());
                        }
                        self.alert = Some(("部分更新失败".to_string(), msg));
                    }
                }
                Msg::LinkParsed { gen, result } => {
                    if gen != self.dl_parse_gen {
                        continue;
                    }
                    self.dl_parsing = false;
                    match result {
                        Ok(groups) if groups.is_empty() => {
                            self.dl_error = Some("未解析到任何创意工坊物品".to_string());
                            self.status = "解析完成，但没有可用物品".to_string();
                        }
                        Ok(groups) => {
                            let total: usize = groups.iter().map(|g| g.items.len()).sum();
                            let ok: usize = groups.iter().map(|g| g.downloadable_count()).sum();
                            let installed: usize = groups
                                .iter()
                                .flat_map(|g| g.items.iter())
                                .filter(|i| i.is_installed())
                                .count();
                            self.dl_error = None;
                            self.dl_groups = groups.into_iter().map(view_from_group).collect();
                            self.status = format!(
                                "解析完成: {} 组，{} 个条目（可下载 {}，本地已安装 {}）",
                                self.dl_groups.len(),
                                total,
                                ok,
                                installed
                            );
                            self.spawn_thumb_downloads();
                        }
                        Err(e) => {
                            self.dl_error = Some(e.clone());
                            self.status = format!("解析失败: {}", e);
                        }
                    }
                }
                Msg::ThumbReady => {
                    self.dl_thumbs_pending = self.dl_thumbs_pending.saturating_sub(1);
                }
                Msg::DlProgress { id, done, total } => {
                    for g in &mut self.dl_groups {
                        for it in &mut g.items {
                            if it.item.id == id
                                && matches!(it.status, DlStatus::Queued | DlStatus::Downloading { .. })
                            {
                                it.status = DlStatus::Downloading { done, total };
                            }
                        }
                    }
                }
                Msg::DlItemDone { id, result } => {
                    self.dl_finished += 1;
                    // A freshly downloaded addon defaults to enabled in the library; replacing an
                    // existing copy keeps whatever enabled state it already had.
                    let new_local = match &result {
                        Ok(path) => {
                            let key = Path::new(path)
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            if !key.is_empty() && !self.lib_state.addons.contains_key(&key) {
                                self.lib_state.set_enabled(&key, true);
                                if let Some(dir) = &self.dir {
                                    let _ = library::save(dir, &self.lib_state);
                                }
                            }
                            Some(if self.lib_state.is_enabled(&key) {
                                LocalState::Enabled
                            } else {
                                LocalState::Disabled
                            })
                        }
                        Err(_) => None,
                    };
                    let mut marked = false;
                    for g in &mut self.dl_groups {
                        if marked {
                            break;
                        }
                        for it in &mut g.items {
                            if it.item.id == id
                                && matches!(it.status, DlStatus::Queued | DlStatus::Downloading { .. })
                            {
                                it.status = match &result {
                                    Ok(path) => DlStatus::Done(path.clone()),
                                    Err(e) => DlStatus::Failed(e.clone()),
                                };
                                if let Some(local) = new_local {
                                    if it.item.local == LocalState::None {
                                        it.item.local = local;
                                    }
                                }
                                marked = true;
                                break;
                            }
                        }
                    }
                    if result.is_ok() {
                        self.push_state_dirty = true;
                    }
                    match &result {
                        Ok(_) => {
                            self.dl_ok += 1;
                            self.status = format!(
                                "已下载 {}/{}: #{}",
                                self.dl_finished.min(self.dl_total),
                                self.dl_total,
                                id
                            );
                        }
                        Err(e) => {
                            self.dl_failed += 1;
                            self.dl_errors.push(format!("#{}: {}", id, e));
                            self.status = format!("下载失败 #{}: {}", id, e);
                        }
                    }
                }
                Msg::DlBatchDone => {
                    self.dl_running = false;
                    let cancelled = self.dl_cancel.swap(false, Ordering::Relaxed);
                    for g in &mut self.dl_groups {
                        for it in &mut g.items {
                            if matches!(it.status, DlStatus::Queued | DlStatus::Downloading { .. }) {
                                it.status = DlStatus::Idle;
                            }
                        }
                    }
                    let ok = self.dl_ok;
                    let failed = self.dl_failed;
                    self.status = if cancelled {
                        format!("已取消下载（成功 {}，失败 {}）", ok, failed)
                    } else if failed == 0 {
                        format!("工坊下载完成: 成功 {} 个，已安装到模组库", ok)
                    } else {
                        format!("工坊下载结束: 成功 {}，失败 {}", ok, failed)
                    };
                    if ok > 0 {
                        self.push_state_dirty = true;
                        self.request_push();
                        let cleared = self.reveal_installed_addons();
                        self.toast(
                            if cleared {
                                format!("已下载并安装 {} 个 mod 到模组库（已清除筛选以显示新 Mod）", ok)
                            } else {
                                format!("已下载并安装 {} 个 mod 到模组库", ok)
                            },
                            color_ok(),
                        );
                        self.start_scan();
                    }
                }
                Msg::Imported { ok, errors, imported } => {
                    if self.op == Some(Op::Import) {
                        self.op = None;
                    }
                    if ok > 0 {
                        for key in &imported {
                            self.lib_state.set_enabled(key, true);
                        }
                        if let Some(dir) = &self.dir {
                            let _ = library::save(dir, &self.lib_state);
                        }
                        self.push_state_dirty = true;
                        self.request_push();
                        self.status = if errors.is_empty() {
                            format!("已导入 {} 个 mod 到模组库", ok)
                        } else {
                            format!(
                                "已导入 {} 个 mod，{} 个失败: {}",
                                ok,
                                errors.len(),
                                errors.first().cloned().unwrap_or_default()
                            )
                        };
                        let cleared = self.reveal_installed_addons();
                        self.toast(
                            format!(
                                "已导入 {} 个 mod 到模组库{}",
                                ok,
                                if cleared { "（已清除筛选以显示新 Mod）" } else { "" }
                            ),
                            color_ok(),
                        );
                        self.start_scan();
                    } else {
                        self.alert = Some(("导入失败".to_string(), errors.join("\n")));
                        self.status = "导入失败".to_string();
                    }
                }
                Msg::Pushed { result, state } => {
                    if self.op == Some(Op::Push) {
                        self.op = None;
                    }
                    self.lib_state = *state;
                    self.push_state_dirty = true;
                    match result {
                        Ok(out) => {
                            let mode = if out.copied > 0 && out.linked == 0 && out.hardlinked == 0 {
                                "（无创建链接的权限，已改为复制文件）".to_string()
                            } else if out.copied > 0 {
                                format!("（{} 个退回复制模式）", out.copied)
                            } else if out.linked == 0 && out.hardlinked > 0 {
                                "（硬链接模式）".to_string()
                            } else if out.linked > 0 && out.hardlinked > 0 && out.copied == 0 {
                                format!("（符号链接 {}，硬链接 {}）", out.linked, out.hardlinked)
                            } else {
                                String::new()
                            };
                            self.status = format!("已推送 {} 个 mod 到游戏 addons{}", out.exposed(), mode);
                            self.toast(format!("已推送 {} 个 mod 到游戏 addons{}", out.exposed(), mode), color_ok());
                            if !out.failed.is_empty() {
                                self.alert = Some(("部分 mod 推送失败".to_string(), out.failed.join("\n")));
                            }
                        }
                        Err(e) => {
                            self.status = format!("推送失败: {}", e);
                            self.alert = Some(("推送失败".to_string(), e));
                        }
                    }
                    if self.scan_after_push {
                        self.scan_after_push = false;
                        self.start_scan();
                    }
                }
                Msg::Migrated { result, state } => {
                    if self.op == Some(Op::Migrate) {
                        self.op = None;
                    }
                    self.lib_state = *state;
                    self.push_state_dirty = true;
                    match result {
                        Ok(out) => {
                            self.status = format!(
                                "已迁移 {} 个 mod 到模组库（跳过同名 {} 个）",
                                out.moved, out.skipped
                            );
                            self.toast(format!("已迁移 {} 个 mod 到模组库，正在重新推送…", out.moved), color_ok());
                            self.reveal_installed_addons();
                            if !out.failed.is_empty() {
                                self.alert = Some(("部分 mod 迁移失败".to_string(), out.failed.join("\n")));
                            }
                            // Migrated mods must be linked back right away so the game keeps working.
                            self.scan_after_push = true;
                            self.start_push();
                        }
                        Err(e) => {
                            self.status = format!("迁移失败: {}", e);
                            self.alert = Some(("迁移失败".to_string(), e));
                        }
                    }
                }
                Msg::LibraryMoved { from, to, result } => {
                    if self.op == Some(Op::MoveLibrary) {
                        self.op = None;
                    }
                    match result {
                        Ok(out) => {
                            let skipped = out.skipped;
                            self.switch_library_dir(to.clone(), true);
                            self.status = format!(
                                "已迁移模组库到 {}（{} 个文件，约 {}{}）",
                                to.display(),
                                out.moved,
                                util::human_size(out.bytes),
                                if skipped > 0 {
                                    format!("；旧目录保留 {} 个同名文件", skipped)
                                } else {
                                    String::new()
                                }
                            );
                            self.toast(format!("模组库已迁移到 {}", to.display()), color_ok());
                            if skipped > 0 {
                                self.alert = Some((
                                    "部分同名文件未迁移".to_string(),
                                    format!(
                                        "新位置已有同名文件，以下 {} 个文件保留在新位置，旧目录 {} 中仍留有对应文件：\n{}",
                                        skipped,
                                        from.display(),
                                        out.skipped_names.join("\n")
                                    ),
                                ));
                            }
                        }
                        Err(e) => {
                            self.status = format!("迁移失败: {}", e);
                            self.alert = Some((
                                "迁移失败".to_string(),
                                format!("{}\n模组库仍在原位置：{}", e, from.display()),
                            ));
                            self.push_state_dirty = true;
                        }
                    }
                }
                Msg::IpTested(result) => {
                    self.ip_testing = false;
                    match result {
                        Ok(sel) => {
                            self.ip_error = None;
                            self.status = format!(
                                "优选 IP 完成: {}（{}）{:.2} MB/s",
                                sel.ip, sel.category, sel.speed_mbps
                            );
                        }
                        Err(e) => {
                            self.ip_error = Some(e.clone());
                            self.status = format!("优选 IP 失败: {}", e);
                        }
                    }
                }
                Msg::AppUpdateChecked(res) => {
                    self.upd_checking = false;
                    let manual = self.upd_manual_check;
                    self.upd_manual_check = false;
                    match &res {
                        Ok(outcome) if outcome.newer => {
                            self.upd_dialog = true;
                            self.upd_open_error = None;
                        }
                        Ok(_) => {
                            if manual {
                                self.toast(
                                    format!(
                                        "当前已是最新版本 v{}",
                                        env!("CARGO_PKG_VERSION")
                                    ),
                                    color_ok(),
                                );
                            }
                        }
                        Err(e) => {
                            if manual {
                                self.alert = Some(("检查更新失败".to_string(), e.clone()));
                            }
                        }
                    }
                    self.upd_result = Some(res);
                }
            }
        }
    }

    fn visible_indices(&self) -> Vec<usize> {
        let needle = self.search.trim().to_lowercase();
        let cat_filter = self.category_filter;
        let mut v: Vec<usize> = self
            .addons
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                if let Some(c) = cat_filter {
                    if a.category.effective != c {
                        return false;
                    }
                }
                let ok = match self.filter {
                    Filter::All => true,
                    Filter::Enabled => a.enabled,
                    Filter::Pushed => self.pushed_keys.contains_key(&a.key),
                    Filter::Disabled => !a.enabled,
                    Filter::Workshop => a.is_workshop(),
                    Filter::Updates => a.update.is_available(),
                };
                if !ok {
                    return false;
                }
                if needle.is_empty() {
                    return true;
                }
                let hay = format!(
                    "{} {} {} {} {}",
                    a.title,
                    a.author,
                    a.key,
                    a.workshop_id.as_deref().unwrap_or(""),
                    a.category.effective.label()
                )
                .to_lowercase();
                hay.contains(&needle) || a.tags.iter().any(|t| t.to_lowercase().contains(&needle))
            })
            .map(|(i, _)| i)
            .collect();
        let name_of = |a: &Addon| a.title.to_lowercase();
        match self.sort {
            SortBy::Name => v.sort_by(|&a, &b| name_of(&self.addons[a]).cmp(&name_of(&self.addons[b]))),
            SortBy::Size => v.sort_by(|&a, &b| self.addons[a].size.cmp(&self.addons[b].size)),
            SortBy::Modified => {
                v.sort_by(|&a, &b| self.addons[a].modified_ts.cmp(&self.addons[b].modified_ts))
            }
            SortBy::Status => v.sort_by(|&a, &b| {
                status_rank(&self.addons[a])
                    .cmp(&status_rank(&self.addons[b]))
                    .then_with(|| name_of(&self.addons[a]).cmp(&name_of(&self.addons[b])))
            }),
        }
        if !self.sort_asc {
            v.reverse();
        }
        v
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let no_focus = ctx.memory(|m| m.focused().is_none());
        let (ctrl_f, ctrl_r, space, ctrl_1, ctrl_2, ctrl_p) = ctx.input(|i| {
            (
                i.modifiers.ctrl && i.key_pressed(egui::Key::F),
                i.modifiers.ctrl && i.key_pressed(egui::Key::R),
                i.key_pressed(egui::Key::Space) && !i.modifiers.any(),
                i.modifiers.ctrl && i.key_pressed(egui::Key::Num1),
                i.modifiers.ctrl && i.key_pressed(egui::Key::Num2),
                i.modifiers.ctrl && i.key_pressed(egui::Key::P),
            )
        });
        if ctrl_p && no_focus && !self.is_busy() && self.dir.is_some() && self.game_dir.is_some() {
            self.start_push();
        }
        if ctrl_1 || ctrl_2 {
            let want = if ctrl_2 { ViewMode::Grid } else { ViewMode::List };
            if self.view != want {
                self.view = want;
                self.cfg.view_mode = Some(want.as_str().to_string());
                self.save_settings();
            }
        }
        if ctrl_f {
            self.focus_search = true;
        }
        if ctrl_r && !self.is_busy() && self.dir.is_some() {
            self.start_scan();
        }
        if space && no_focus && !self.is_busy() {
            if let Some(idx) = self
                .selected
                .as_ref()
                .and_then(|k| self.addons.iter().position(|a| &a.key == k))
            {
                let en = !self.addons[idx].enabled;
                self.toggle_addon(idx, en);
            }
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if dropped.is_empty() {
            return;
        }
        if self.is_busy() {
            self.status = "当前有任务在进行，稍后再导入".to_string();
            return;
        }
        let vpk: Vec<PathBuf> = dropped
            .into_iter()
            .filter(|p| {
                p.extension()
                    .map(|e| e.eq_ignore_ascii_case("vpk"))
                    .unwrap_or(false)
            })
            .collect();
        if vpk.is_empty() {
            self.toast("只支持拖入 .vpk 文件", color_warn());
            return;
        }
        self.start_import_files(vpk);
    }

    fn show_toast(&mut self, ctx: &egui::Context) {
        let Some(t) = self.toast.clone() else { return };
        if std::time::Instant::now() >= t.until {
            self.toast = None;
            return;
        }
        egui::Area::new(egui::Id::new("toast"))
            .order(egui::Order::Tooltip)
            .interactable(false)
            .anchor(Align2::CENTER_BOTTOM, [0.0, -52.0])
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .inner_margin(egui::Margin::symmetric(16.0, 8.0))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(&t.text)
                                .color(t.color)
                                .size(fsz(13.0)),
                        );
                    });
            });
    }

    fn show_drop_overlay(&mut self, ctx: &egui::Context) {
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if !hovering {
            return;
        }
        let r = ctx.screen_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("drop_overlay"),
        ));
        painter.rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(0, 92, 128, 205));
        painter.text(
            r.center(),
            Align2::CENTER_CENTER,
            "松开鼠标，把 .vpk 导入模组库",
            egui::FontId::proportional(fsz(24.0)),
            Color32::WHITE,
        );
    }

    fn draw_top(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.add_space(8.0);
            let busy = self.is_busy();
            let has_dir = self.dir.is_some();
            let full_path = self
                .dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let dir_name = self
                .dir
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "未设置模组库".to_string());
            let mut do_pick = false;
            let mut do_refresh = false;
            let mut do_open = false;
            let mut do_import = false;
            let mut do_dl = false;
            let mut do_settings = false;
            let mut do_push = false;
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .button("设置")
                        .on_hover_text("字体、界面缩放、字体大小、下载加速")
                        .clicked()
                    {
                        do_settings = true;
                    }
                    if ui
                        .add_enabled(!busy, egui::Button::new("导入 MOD…"))
                        .on_hover_text("选择一个或多个 .vpk 导入（也可以把文件直接拖进窗口）")
                        .clicked()
                    {
                        do_import = true;
                    }
                    if ui
                        .add_enabled(!busy, egui::Button::new("从工坊下载"))
                        .on_hover_text("粘贴创意工坊链接或 ID，解析后下载并安装到模组库")
                        .clicked()
                    {
                        do_dl = true;
                    }
                    ui.separator();
                    if ui
                        .add_enabled(!busy && has_dir, egui::Button::new("刷新"))
                        .on_hover_text("重新扫描模组库（Ctrl+R）")
                        .clicked()
                    {
                        do_refresh = true;
                    }
                    if ui
                        .add_enabled(has_dir, egui::Button::new("打开目录"))
                        .on_hover_text("在资源管理器中打开模组库目录")
                        .clicked()
                    {
                        do_open = true;
                    }
                    if ui
                        .add_enabled(!busy, egui::Button::new("选择模组库…"))
                        .on_hover_text("选择模组库文件夹（VPK 存在这里，不直接放进游戏 addons）")
                        .clicked()
                    {
                        do_pick = true;
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add_space(2.0);
                        if has_dir {
                            ui.label(
                                RichText::new(dir_name)
                                    .size(fsz(15.0))
                                    .color(color_text()),
                            )
                            .on_hover_text(full_path.clone());
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&full_path)
                                        .color(color_weak())
                                        .size(fsz(12.0)),
                                )
                                .truncate(),
                            );
                        } else {
                            ui.label(
                                RichText::new(dir_name)
                                    .size(fsz(15.0))
                                    .color(color_warn()),
                            );
                        }
                    });
                });
            });
            ui.add_space(6.0);

            let (_total, enabled_count, workshop, updates) = self.counts();
            let can_check = !busy && workshop > 0;
            let can_update = !busy && updates > 0 && has_dir;
            let updating = self.op == Some(Op::Update);
            let busy_text: Option<String> = match self.op {
                Some(Op::Scan) => Some(if self.scan_total > 0 {
                    format!("正在扫描模组库… {}/{}", self.scan_done, self.scan_total)
                } else {
                    "正在扫描模组库…".to_string()
                }),
                Some(Op::Check) => Some(format!("正在检查更新… 已处理 {}", self.check_done)),
                Some(Op::Update) => Some(format!(
                    "正在更新… {}/{}",
                    self.update_finished.min(self.update_total),
                    self.update_total
                )),
                Some(Op::Import) => Some("正在导入 mod…".to_string()),
                Some(Op::Push) => Some("正在推送到游戏…".to_string()),
                Some(Op::Migrate) => Some("正在迁移 mod…".to_string()),
                Some(Op::MoveLibrary) => Some("正在迁移模组库…".to_string()),
                None => None,
            };
            let mut do_check = false;
            let mut do_update_all = false;
            let mut do_cancel = false;
            let mut do_conflicts = false;
            let mut do_unpush = false;
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(t) = busy_text {
                        ui.label(RichText::new(t).color(color_weak()).size(fsz(12.0)));
                        ui.spinner();
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        // ---- push to game ----
                        let has_game = self.game_dir.is_some();
                        let can_push = !busy && has_dir && has_game;
                        let push_label = if !has_game {
                            "推送到游戏（未设置游戏目录）".to_string()
                        } else if self.push_synced {
                            "推送到游戏".to_string()
                        } else {
                            format!("推送到游戏 ({})", enabled_count)
                        };
                        let push_resp = if can_push && !self.push_synced {
                            ui.add(primary_button(&push_label))
                        } else {
                            ui.add_enabled(can_push, egui::Button::new(&push_label))
                        };
                        if push_resp
                            .on_hover_text(
                                "把已启用的 mod 链接进游戏 addons 并更新 addonlist.txt（Ctrl+P）",
                            )
                            .clicked()
                        {
                            do_push = true;
                        }
                        if has_game {
                            let pushed_n = self
                                .game_dir
                                .as_ref()
                                .map(|g| library::list_managed(g).len())
                                .unwrap_or(0);
                            if pushed_n > 0 {
                                if ui
                                    .add_enabled(!busy && has_dir, egui::Button::new("移除推送"))
                                    .on_hover_text(format!(
                                        "删除本工具推送的 {} 个链接并清理 addonlist.txt 对应条目",
                                        pushed_n
                                    ))
                                    .clicked()
                                {
                                    do_unpush = true;
                                }
                            }
                        }
                        if has_dir && has_game {
                            if self.push_synced {
                                let rec = self.lib_state.last_push.as_ref();
                                let mode = rec.map(|r| push_mode_text(r)).unwrap_or_default();
                                let hover = format!(
                                    "游戏 addons 已与模组库一致\n推送方式：{}\n{}",
                                    mode,
                                    self.game_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_default()
                                );
                                ui.label(
                                    RichText::new("● 已同步")
                                        .color(color_ok())
                                        .size(fsz(12.0)),
                                )
                                .on_hover_text(hover);
                                if let Some(n) = rec.map(|r| r.copied).filter(|n| *n > 0) {
                                    ui.label(
                                        RichText::new(format!("复制副本 {}", n))
                                            .color(color_warn())
                                            .size(fsz(12.0)),
                                    )
                                    .on_hover_text(format!(
                                        "{} 个 mod 只能以复制方式推送（权限不足）\n库内更新后需重新推送才生效",
                                        n
                                    ));
                                }
                            } else if self.lib_state.push_paused {
                                ui.label(
                                    RichText::new("● 自动推送已暂停")
                                        .color(color_warn())
                                        .size(fsz(12.0)),
                                )
                                .on_hover_text(
                                    "已手动移除推送，自动推送已暂停\n点「推送到游戏」或重新勾选自动推送可恢复",
                                );
                            } else {
                                ui.label(
                                    RichText::new("● 有未推送的更改")
                                        .color(color_warn())
                                        .size(fsz(12.0)),
                                )
                                .on_hover_text("启用/禁用或更新后需推送才生效\n可在「设置 → 目录」检查游戏 addons 路径");
                            }
                        } else if has_dir && !has_game {
                            ui.label(
                                RichText::new("未设置游戏 addons 目录（设置 → 目录）")
                                    .color(color_warn())
                                    .size(fsz(12.0)),
                            );
                        }
                        ui.separator();
                        if has_dir {
                            ui.label(
                                RichText::new("工坊更新")
                                    .color(color_weak())
                                    .size(fsz(12.0)),
                            );
                        }
                        if ui
                            .add_enabled(can_check, egui::Button::new("检查更新"))
                            .on_hover_text("通过 Steam 公开接口检查工坊来源 mod 是否有新版本")
                            .clicked()
                        {
                            do_check = true;
                        }
                        let upd_label = format!("全部更新 ({})", updates);
                        let upd = if can_update {
                            ui.add(primary_button(&upd_label))
                        } else {
                            ui.add_enabled(false, egui::Button::new(&upd_label))
                        };
                        if upd
                            .on_hover_text("下载并替换所有有更新的 mod")
                            .clicked()
                        {
                            do_update_all = true;
                        }
                        if updating && ui.button("取消").clicked() {
                            do_cancel = true;
                        }
                        ui.separator();
                        let conflict_n = self.conflicts.conflicts.len();
                        let cf_label = if conflict_n > 0 {
                            RichText::new(format!("冲突检测 ({})", conflict_n)).color(color_warn())
                        } else {
                            RichText::new("冲突检测")
                        };
                        if ui
                            .add_enabled(has_dir, egui::Button::new(cf_label))
                            .on_hover_text("检查已启用 mod 之间的文件重叠（同一游戏路径被多个 mod 包含）")
                            .clicked()
                        {
                            do_conflicts = true;
                        }
                    });
                });
            });
            ui.add_space(8.0);

            if do_pick {
                self.pick_library_dir();
            }
            if do_push {
                self.start_push();
            }
            if do_unpush {
                self.confirm_unpush = true;
            }
            if do_refresh {
                self.start_scan();
            }
            if do_open {
                if let Some(d) = &self.dir {
                    util::open_folder(d, None);
                }
            }
            if do_import {
                self.start_import_dialog();
            }
            if do_dl {
                self.show_dl = true;
                self.dl_focus_once = true;
            }
            if do_settings {
                self.show_settings = true;
                self.settings_msg = None;
            }
            if do_check {
                self.start_check();
            }
            if do_update_all {
                self.start_update_all();
            }
            if do_cancel {
                self.cancel.store(true, Ordering::Relaxed);
                self.status = "正在取消更新…".to_string();
            }
            if do_conflicts {
                self.show_conflicts = true;
            }
        });
    }

    fn draw_list_panel(&mut self, ctx: &egui::Context) {
        // The detail panel (when open) is a right-hand side panel; the list always fills the rest.
        let rect = egui::CentralPanel::default()
            .show(ctx, |ui| self.draw_list_contents(ui))
            .response
            .rect;
        self.draw_detail_toggle(ctx, rect.right(), rect.center().y);
    }

    /// Small arrow sitting on the divider that folds / unfolds the detail panel.
    fn draw_detail_toggle(&mut self, ctx: &egui::Context, edge_x: f32, mid_y: f32) {
        if self.dir.is_none() {
            return;
        }
        let collapsed = self.detail_collapsed;
        let (icon, tip) = if collapsed {
            ("‹", "展开详情面板（点击任意 mod 也会自动展开）")
        } else {
            ("›", "收起详情面板（点左侧 mod 时会自动弹出）")
        };
        let mut clicked = false;
        // Snug little tab on the divider; nudged inward so it never clips the window edge while folded.
        let (w, h) = (11.0, 26.0);
        let x = if collapsed { edge_x - w - 6.0 } else { edge_x - w - 2.0 };
        egui::Area::new(egui::Id::new("detail_toggle"))
            .order(egui::Order::Middle)
            .fixed_pos(egui::pos2(x, mid_y - h * 0.5))
            .show(ctx, |ui| {
                ui.spacing_mut().button_padding = egui::vec2(1.0, 1.0);
                let fill = if collapsed {
                    color_ok()
                } else {
                    ui.visuals().widgets.inactive.bg_fill
                };
                let text_color = if collapsed { Color32::from_rgb(16, 22, 18) } else { color_text() };
                let btn = egui::Button::new(RichText::new(icon).size(fsz(12.0)).strong().color(text_color))
                    .min_size(egui::vec2(w, h))
                    .fill(fill);
                if ui.add(btn).on_hover_text(tip).clicked() {
                    clicked = true;
                }
            });
        if clicked {
            self.detail_collapsed = !self.detail_collapsed;
        }
    }

    fn draw_list_contents(&mut self, ui: &mut egui::Ui) {
        if self.dir.is_some() {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        // Right-aligned controls first; the search box then fills the remaining width,
                        // so the toolbar can never overflow the panel (which would grow it frame by frame).
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let before = self.view;
                            ui.selectable_value(&mut self.view, ViewMode::Grid, "卡片")
                                .on_hover_text("卡片网格视图（Ctrl+2）");
                            ui.selectable_value(&mut self.view, ViewMode::List, "列表")
                                .on_hover_text("列表视图（Ctrl+1）");
                            if self.view != before {
                                self.cfg.view_mode = Some(self.view.as_str().to_string());
                                self.save_settings();
                            }
                            ui.separator();
                            if ui
                                .button(if self.sort_asc { "↑" } else { "↓" })
                                .on_hover_text("切换升序 / 降序")
                                .clicked()
                            {
                                self.sort_asc = !self.sort_asc;
                            }
                            egui::ComboBox::from_id_salt("sort_by")
                                .selected_text(self.sort.label())
                                .width(96.0)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut self.sort, SortBy::Name, "按名称");
                                    ui.selectable_value(&mut self.sort, SortBy::Size, "按大小");
                                    ui.selectable_value(&mut self.sort, SortBy::Modified, "按修改时间");
                                    ui.selectable_value(&mut self.sort, SortBy::Status, "按更新状态");
                                });
                            let has_q = !self.search.is_empty();
                            if has_q
                                && ui
                                    .add(clear_button())
                                    .on_hover_text("清空搜索")
                                    .clicked()
                            {
                                self.search.clear();
                            }
                            let edit_w = ui.available_width().max(60.0);
                            let te = ui.add(
                                singleline_edit(ui, &mut self.search)
                                    .hint_text("搜索 标题 / 作者 / 标签 / 工坊 ID（Ctrl+F）")
                                    .desired_width(edit_w),
                            );
                            if self.focus_search {
                                te.request_focus();
                                self.focus_search = false;
                            }
                        });
                    });
                    let (total, enabled, workshop, updates) = self.counts();
                    let pushed = self
                        .addons
                        .iter()
                        .filter(|a| self.pushed_keys.contains_key(&a.key))
                        .count();
                    let mut cat_counts: Vec<(Category, usize)> =
                        Category::ALL.iter().map(|c| (*c, 0usize)).collect();
                    for a in &self.addons {
                        if let Some(slot) = cat_counts.iter_mut().find(|(c, _)| *c == a.category.effective) {
                            slot.1 += 1;
                        }
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.selectable_value(&mut self.filter, Filter::All, format!("全部 {}", total));
                        ui.selectable_value(&mut self.filter, Filter::Enabled, format!("已启用 {}", enabled));
                        if self.game_dir.is_some() {
                            ui.selectable_value(&mut self.filter, Filter::Pushed, format!("已推送 {}", pushed))
                                .on_hover_text(
                                    "当前已推送到游戏 addons 的 mod\n列表/卡片里勾选框为绿色勾 = 已推送",
                                );
                        }
                        ui.selectable_value(
                            &mut self.filter,
                            Filter::Disabled,
                            format!("已禁用 {}", total.saturating_sub(enabled)),
                        );
                        ui.selectable_value(&mut self.filter, Filter::Workshop, format!("工坊 {}", workshop));
                        ui.selectable_value(&mut self.filter, Filter::Updates, format!("有更新 {}", updates));
                        ui.separator();
                        let cat_text = match self.category_filter {
                            Some(c) => format!("分类: {}", c.label()),
                            None => "分类: 全部".to_string(),
                        };
                        egui::ComboBox::from_id_salt("cat_filter")
                            .selected_text(cat_text)
                            .width(112.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.category_filter,
                                    None,
                                    format!("全部分类 ({})", total),
                                );
                                ui.separator();
                                for (c, n) in &cat_counts {
                                    ui.selectable_value(
                                        &mut self.category_filter,
                                        Some(*c),
                                        format!("{} ({})", c.label(), n),
                                    );
                                }
                            });
                    });
                    ui.separator();
                }

                if self.dir.is_none() {
                    ui.add_space(80.0);
                    ui.vertical_centered(|ui| {
                        ui.heading("未设置模组库目录");
                        ui.add_space(6.0);
                        ui.label("点击右上角「选择模组库…」，选择一个存放 VPK 的文件夹（不要选游戏的 addons）。");
                    });
                    return;
                }

                let visible = self.visible_indices();
                if visible.is_empty() {
                    ui.add_space(50.0);
                    ui.vertical_centered(|ui| {
                        if self.op == Some(Op::Scan) {
                            ui.spinner();
                            ui.label(format!("正在扫描模组库… {}/{}", self.scan_done, self.scan_total));
                        } else if self.addons.is_empty() {
                            ui.label("模组库里没有 .vpk：点「导入 MOD…」或把 .vpk 拖进窗口（游戏 addons 可在「设置 → 目录」一键迁移）");
                        } else {
                            ui.label("没有符合筛选条件的 mod");
                        }
                    });
                    return;
                }

                let busy = self.is_busy();
                let selected_key = self.selected.clone();
                let progress_snapshot = self.update_progress.clone();
                let addons = &self.addons;
                let textures = &mut self.textures;
                let conflict_sevs = &self.conflicts.max_sev;
                let pushed_keys = &self.pushed_keys;
                let ctx2 = ui.ctx().clone();
                let mut pending: Option<(usize, RowAction)> = None;

                if self.view == ViewMode::Grid {
                    draw_grid_view(
                        ui,
                        addons,
                        textures,
                        pushed_keys,
                        &visible,
                        &selected_key,
                        &progress_snapshot,
                        busy,
                        conflict_sevs,
                        &mut pending,
                    );
                } else {
                    let rh = row_h();
                    let thumb = thumb_size();
                    let tex_w = (104.0 * font_scale().clamp(1.0, 1.5)).ceil() as u32;
                    let tex_h = (64.0 * font_scale().clamp(1.0, 1.5)).ceil() as u32;
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show_rows(ui, rh, visible.len(), |ui, range| {
                            for &idx in &visible[range] {
                                let Some(a) = addons.get(idx) else { continue };
                                let selected = selected_key.as_deref() == Some(a.key.as_str());
                                let progress = progress_snapshot.get(&a.key).copied();
                                let tex = a
                                    .preview_path
                                    .as_deref()
                                    .and_then(|p| load_texture(&ctx2, textures, p, tex_w, tex_h));

                                let row_w = ui.available_width();
                                let (rect, resp) = ui.allocate_exact_size(Vec2::new(row_w, rh), egui::Sense::click());
                                let enabled_now = a.enabled;
                                let pushed_now = pushed_keys.contains_key(&a.key);
                                let bg_rect = rect.shrink2(Vec2::new(0.0, 1.5));
                                let painter = ui.painter();
                                let row_rad = ui.visuals().widgets.noninteractive.rounding.nw;
                                if selected {
                                    painter.rect_filled(bg_rect, row_rad, ui.visuals().selection.bg_fill);
                                } else if resp.hovered() {
                                    painter.rect_filled(bg_rect, row_rad, ui.visuals().widgets.hovered.weak_bg_fill);
                                }
                                if resp.clicked() {
                                    pending = Some((idx, RowAction::Select));
                                }
                                addon_context_menu(&resp, a, enabled_now, busy, idx, &mut pending);

                                let inner = rect.shrink2(Vec2::new(10.0, 8.0));
                                ui.scope_builder(
                                    egui::UiBuilder::new()
                                        .max_rect(inner)
                                        .layout(Layout::left_to_right(Align::Center)),
                                    |ui| {
                                        ui.spacing_mut().item_spacing = Vec2::new(10.0, 0.0);
                                        if let Some(en) =
                                            push_checkbox(ui, enabled_now, pushed_now, !busy, None)
                                        {
                                            pending = Some((idx, RowAction::Toggle(en)));
                                        }

                                        ui.allocate_ui_with_layout(
                                            thumb,
                                            Layout::centered_and_justified(egui::Direction::TopDown),
                                            |ui| {
                                                if let Some((id, size)) = tex {
                                                    let scaled = fit_size(size, thumb);
                                                    let mut img = egui::Image::new(
                                                        egui::load::SizedTexture::new(id, scaled),
                                                    );
                                                    if !enabled_now {
                                                        img = img.tint(Color32::from_gray(120));
                                                    }
                                                    ui.add(img);
                                                } else {
                                                    let (r, _) =
                                                        ui.allocate_exact_size(thumb, egui::Sense::hover());
                                                    ui.painter().rect_filled(r, 4.0, ui.visuals().extreme_bg_color);
                                                    ui.painter().text(
                                                        r.center(),
                                                        Align2::CENTER_CENTER,
                                                        "VPK",
                                                        egui::FontId::proportional(fsz(13.0)),
                                                        color_weak(),
                                                    );
                                                }
                                            },
                                        );

                                        let text_size = Vec2::new(ui.available_width().max(80.0), inner.height());
                                        ui.allocate_ui_with_layout(
                                            text_size,
                                            Layout::top_down(Align::Min),
                                            |ui| {
                                                ui.spacing_mut().item_spacing.y = 3.0;
                                                let weak = color_weak();

                                                let title_text = if enabled_now {
                                                    RichText::new(&a.title).size(fsz(15.0)).color(color_text())
                                                } else {
                                                    RichText::new(&a.title).size(fsz(15.0)).color(color_weak())
                                                };
                                                ui.add(egui::Label::new(title_text).truncate());

                                                let line2 = util::human_size(a.size);
                                                ui.add(
                                                    egui::Label::new(RichText::new(line2).size(fsz(12.5)).color(weak))
                                                        .truncate(),
                                                );

                                                let csev = conflict_sevs.get(&a.key).copied();
                                let (line3, line3_color) = status_line(a, enabled_now, progress, weak, csev);
                                                ui.add(
                                                    egui::Label::new(RichText::new(line3).size(fsz(12.0)).color(line3_color))
                                                        .truncate(),
                                                );
                                            },
                                        );
                                    },
                                );
                            }
                        });
                }
                if let Some((idx, act)) = pending {
                    match act {
                        RowAction::Select => {
                            if let Some(a) = self.addons.get(idx) {
                                self.selected = Some(a.key.clone());
                                // Selecting a mod always brings the detail panel back out.
                                self.detail_collapsed = false;
                            }
                        }
                        RowAction::Toggle(en) => self.toggle_addon(idx, en),
                        RowAction::OpenWorkshop(id) => util::open_url(&util::workshop_url(&id)),
                        RowAction::OpenFolder => {
                            if let Some(a) = self.addons.get(idx) {
                                if let Some(dir) = a.path.parent() {
                                    util::open_folder(dir, Some(&a.path));
                                }
                            }
                        }
                        RowAction::CopyText(t) => {
                            ctx2.copy_text(t.clone());
                            self.toast(format!("已复制：{}", t), color_ok());
                        }
                        RowAction::SetCategory(c) => self.set_category(idx, c),
                        RowAction::Delete => {
                            if let Some(a) = self.addons.get(idx) {
                                self.confirm_delete = Some(a.key.clone());
                            }
                        }
                    }
                }
    }

    fn draw_detail_empty(&mut self, ui: &mut egui::Ui) {
        let (total, enabled, workshop, _updates) = self.counts();
        let disabled = total.saturating_sub(enabled);
        let busy = self.is_busy();
        let has_dir = self.dir.is_some();
        ui.add_space(60.0);
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new("在左侧选择一个 mod 查看详情")
                    .size(fsz(15.0))
                    .color(color_weak()),
            );
        });
        ui.add_space(16.0);
        let gap = 10.0;
        let card_w = ((ui.available_width() - gap * 3.0) / 4.0).clamp(66.0, 98.0);
        let cards_w = card_w * 4.0 + gap * 3.0;
        let pad = ((ui.available_width() - cards_w) / 2.0).max(0.0);
        ui.horizontal(|ui| {
            ui.add_space(pad);
            ui.spacing_mut().item_spacing.x = gap;
            stat_card(ui, "全部", total, color_text(), card_w);
            stat_card(ui, "已启用", enabled, color_ok(), card_w);
            stat_card(ui, "已禁用", disabled, color_weak(), card_w);
            stat_card(ui, "工坊来源", workshop, color_blue(), card_w);
        });
        ui.add_space(18.0);
        let pad2 = ((ui.available_width() - 320.0) / 2.0).max(0.0);
        ui.horizontal(|ui| {
            ui.add_space(pad2);
            ui.spacing_mut().item_spacing.x = 8.0;
            if ui
                .add_enabled(!busy && has_dir, egui::Button::new("从工坊下载"))
                .on_hover_text("粘贴创意工坊链接或 ID，解析后下载安装")
                .clicked()
            {
                self.show_dl = true;
                self.dl_focus_once = true;
            }
            if ui
                .add_enabled(!busy, egui::Button::new("导入 MOD…"))
                .on_hover_text("选择一个或多个 .vpk 导入（也可以直接拖进窗口）")
                .clicked()
            {
                self.start_import_dialog();
            }
            if ui
                .add_enabled(!busy && workshop > 0, egui::Button::new("检查更新"))
                .clicked()
            {
                self.start_check();
            }
        });
        ui.add_space(14.0);
        ui.vertical_centered(|ui| {
            ui.add(
                egui::Label::new(
                    RichText::new("拖入 .vpk 即可导入 · 右键更多操作 · Ctrl+F 搜索 · 空格切换启用")
                        .size(fsz(12.0))
                        .color(color_weak()),
                )
                .wrap(),
            );
        });
    }

    fn draw_detail_panel(&mut self, ctx: &egui::Context) {
        egui::SidePanel::right("detail_panel")
            .resizable(true)
            .default_width(360.0)
            .min_width(320.0)
            .max_width(560.0)
            .show(ctx, |ui| {
            let scanning = self.op == Some(Op::Scan);
            let Some(key) = self.selected.clone() else {
                self.draw_detail_empty(ui);
                return;
            };
            let found = self.addons.iter().find(|a| a.key == key).cloned();
            let Some(addon) = found else {
                if scanning {
                    ui.add_space(80.0);
                    ui.vertical_centered(|ui| {
                        ui.spinner();
                        ui.label(RichText::new("正在扫描模组库…").color(color_weak()));
                    });
                } else {
                    self.draw_detail_empty(ui);
                }
                return;
            };
            let busy = self.is_busy();
            // Snapshot before the scroll closure borrows `self.textures` mutably.
            let pushed_link: Option<String> = self.pushed_keys.get(&key).cloned();
            let has_game_dir = self.game_dir.is_some();
            let progress = self.update_progress.get(&key).copied();
            let mut action: Option<DetailAction> = None;
            let mut open_conflicts = false;
            // Conflicts involving this addon only matter while it is enabled.
            let my_conflicts: Vec<(u8, Vec<String>)> = if addon.enabled {
                self.conflicts
                    .conflicts
                    .iter()
                    .filter(|c| c.keys.iter().any(|k| k == &key))
                    .map(|c| (c.severity, c.keys.clone()))
                    .collect()
            } else {
                Vec::new()
            };
            let conflict_max_sev = my_conflicts.iter().map(|(s, _)| *s).max().unwrap_or(0);
            let my_conflict_files: usize = if addon.enabled {
                self.conflicts
                    .conflicts
                    .iter()
                    .filter(|c| c.keys.iter().any(|k| k == &key))
                    .map(|c| c.total_paths)
                    .sum()
            } else {
                0
            };
            let partner_names: Vec<String> = {
                let mut names: Vec<String> = Vec::new();
                for (_, keys) in &my_conflicts {
                    for k in keys {
                        if k == &key {
                            continue;
                        }
                        let name = self
                            .addons
                            .iter()
                            .find(|a| &a.key == k)
                            .map(|a| clip_chars(a.title.trim(), 24))
                            .unwrap_or_else(|| k.clone());
                        if !names.contains(&name) {
                            names.push(name);
                        }
                    }
                }
                names
            };

            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(10.0);
                    if let Some(p) = addon.preview_path.as_deref() {
                        if let Some((id, size)) = load_texture(ctx, &mut self.textures, p, 420, 260) {
                            let maxw = ui.available_width().min(430.0);
                            let scaled = fit_size(size, Vec2::new(maxw, 240.0));
                            ui.vertical_centered(|ui| {
                                ui.add(egui::Image::new(egui::load::SizedTexture::new(id, scaled)));
                            });
                            ui.add_space(8.0);
                        }
                    }

                    ui.add(
                        egui::Label::new(
                            RichText::new(&addon.title)
                                .size(fsz(19.0))
                                .color(color_text()),
                        )
                        .wrap(),
                    );
                    ui.horizontal_wrapped(|ui| {
                        let mut sub = String::new();
                        if !addon.author.trim().is_empty() {
                            sub.push_str(addon.author.trim());
                        }
                        if !addon.version.trim().is_empty() {
                            if !sub.is_empty() {
                                sub.push_str("  ·  ");
                            }
                            sub.push_str(&format!("v{}", addon.version.trim()));
                        }
                        if !sub.is_empty() {
                            ui.label(RichText::new(sub).color(color_weak()).size(fsz(13.0)));
                        }
                        let (st, col) = match (addon.enabled, pushed_link.is_some()) {
                            (true, true) => ("已启用 · 已推送", color_ok()),
                            (true, false) => ("已启用 · 未推送", color_blue()),
                            (false, true) => ("已禁用 · 游戏里仍有旧链接", color_warn()),
                            (false, false) => ("已禁用", color_weak()),
                        };
                        ui.label(
                            RichText::new(format!("● {}", st))
                                .color(col)
                                .size(fsz(12.0)),
                        );
                    });
                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if addon.enabled {
                            if ui
                                .add_enabled(!busy, egui::Button::new("禁用"))
                                .on_hover_text("禁用：从推送清单移除，推送后游戏不再加载（空格键）")
                                .clicked()
                            {
                                action = Some(DetailAction::Toggle(false));
                            }
                        } else if ui
                            .add_enabled(!busy, primary_button("启用"))
                            .on_hover_text("启用：加入推送清单，推送后游戏加载（空格键）")
                            .clicked()
                        {
                            action = Some(DetailAction::Toggle(true));
                        }
                        if let Some(id) = &addon.workshop_id {
                            if ui.button("打开工坊页面").clicked() {
                                action = Some(DetailAction::OpenWorkshop(id.clone()));
                            }
                        }
                        if ui.button("打开所在文件夹").clicked() {
                            action = Some(DetailAction::OpenFolder);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    !busy,
                                    egui::Button::new(RichText::new("删除").color(color_err())),
                                )
                                .on_hover_text("移到 Windows 系统回收站（可从回收站还原）")
                                .clicked()
                            {
                                action = Some(DetailAction::Delete);
                            }
                        });
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("分类").color(color_weak()).size(fsz(12.5)));
                        let cur_label = if addon.category.manual {
                            format!("{}（手动）", addon.category.effective.label())
                        } else {
                            format!("{}（自动）", addon.category.effective.label())
                        };
                        let mut cat_pick: Option<Option<Category>> = None;
                        egui::ComboBox::from_id_salt("detail_category")
                            .selected_text(cur_label)
                            .width(118.0)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        !addon.category.manual,
                                        format!("自动检测（{}）", addon.category.inferred.label()),
                                    )
                                    .clicked()
                                {
                                    cat_pick = Some(None);
                                }
                                ui.separator();
                                for c in Category::ALL {
                                    if ui
                                        .selectable_label(
                                            addon.category.manual && addon.category.effective == c,
                                            c.label(),
                                        )
                                        .clicked()
                                    {
                                        cat_pick = Some(Some(c));
                                    }
                                }
                            });
                        if let Some(p) = cat_pick {
                            action = Some(DetailAction::SetCategory(p));
                        }
                    });
                    ui.label(
                        RichText::new("按 VPK 内容与标签自动判断，可手动改")
                            .color(color_weak())
                            .size(fsz(11.5)),
                    );
                    ui.add_space(8.0);

                    if addon.enabled && !my_conflicts.is_empty() {
                        let sev_col = if conflict_max_sev >= 2 { color_err() } else { color_warn() };
                        egui::Frame::group(ui.style())
                            .inner_margin(egui::Margin::same(10.0))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "与 {} 组已启用 mod 存在文件冲突",
                                            my_conflicts.len()
                                        ))
                                        .color(sev_col)
                                        .size(fsz(13.0)),
                                    )
                                    .wrap(),
                                );
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!("{} 个内容不同的文件", my_conflict_files))
                                            .color(sev_col)
                                            .size(fsz(12.0)),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui.button("查看冲突").clicked() {
                                            open_conflicts = true;
                                        }
                                    });
                                });
                                if !partner_names.is_empty() {
                                    let shown = partner_names.iter().take(4).cloned().collect::<Vec<_>>().join("、");
                                    let more = if partner_names.len() > 4 {
                                        format!(" 等 {} 个", partner_names.len())
                                    } else {
                                        String::new()
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!("涉及: {}{}", shown, more))
                                                .color(color_weak())
                                                .size(fsz(12.0)),
                                        )
                                        .wrap(),
                                    );
                                }
                            });
                        ui.add_space(8.0);
                    }

                    egui::Frame::group(ui.style())
                        .inner_margin(egui::Margin::same(10.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            match &addon.update {
                                UpdateState::Unknown => {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("工坊更新")
                                                .size(fsz(13.0))
                                                .color(color_text()),
                                        );
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if addon.workshop_id.is_some()
                                                && ui
                                                    .add_enabled(!busy, egui::Button::new("立即检查"))
                                                    .on_hover_text("向 Steam 查询该 mod 是否有新版本")
                                                    .clicked()
                                            {
                                                action = Some(DetailAction::CheckAll);
                                            }
                                        });
                                    });
                                    ui.label(
                                        RichText::new(if addon.workshop_id.is_some() {
                                            "尚未检查：点「立即检查」查询最新版本"
                                        } else {
                                            "本地导入的 mod，没有工坊来源"
                                        })
                                        .color(color_weak())
                                        .size(fsz(12.0)),
                                    );
                                }
                                UpdateState::UpToDate => {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("工坊更新")
                                                .size(fsz(13.0))
                                                .color(color_text()),
                                        );
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            ui.label(
                                                RichText::new("已是最新版本")
                                                    .color(color_ok())
                                                    .size(fsz(12.5)),
                                            );
                                        });
                                    });
                                    if let Some(ts) = addon.meta.as_ref().and_then(update::baseline_ts) {
                                        ui.label(
                                            RichText::new(format!(
                                                "已安装版本时间: {}",
                                                util::pretty_time(ts)
                                            ))
                                            .color(color_weak())
                                            .size(fsz(12.0)),
                                        );
                                    }
                                }
                                UpdateState::Available(info) => {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("工坊更新")
                                                .size(fsz(13.0))
                                                .color(color_text()),
                                        );
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            ui.label(
                                                RichText::new("有新版本可下载")
                                                    .color(color_warn())
                                                    .size(fsz(12.5)),
                                            );
                                        });
                                    });
                                    ui.label(format!(
                                        "本地 {}  →  远端 {}",
                                        util::human_size(addon.size),
                                        util::human_size(info.remote_size)
                                    ));
                                    ui.label(
                                        RichText::new(format!(
                                            "远端更新时间: {}",
                                            util::pretty_time(info.remote_time_updated)
                                        ))
                                        .color(color_weak())
                                        .size(fsz(12.0)),
                                    );
                                    if !info.title.trim().is_empty() && info.title.trim() != addon.title {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format!("远端标题: {}", info.title.trim()))
                                                    .size(fsz(12.5)),
                                            )
                                            .wrap(),
                                        );
                                    }
                                    if !info.tags.is_empty() {
                                        ui.label(
                                            RichText::new(format!("远端标签: {}", info.tags.join(" / ")))
                                                .color(color_weak())
                                                .size(fsz(12.0)),
                                        );
                                    }
                                    if progress.is_none() {
                                        ui.add_space(6.0);
                                        if ui
                                            .add_enabled(!busy, primary_button("下载并更新"))
                                            .on_hover_text("从 Steam CDN 下载新版本并替换本地 VPK")
                                            .clicked()
                                        {
                                            action = Some(DetailAction::Update);
                                        }
                                    }
                                }
                                UpdateState::Unavailable => {
                                    ui.label(
                                        RichText::new("工坊更新")
                                            .size(fsz(13.0))
                                            .color(color_text()),
                                    );
                                    ui.label(
                                        RichText::new("工坊页面不可用（可能已下架或被删除）")
                                            .color(color_err()),
                                    );
                                }
                                UpdateState::Error(e) => {
                                    ui.label(
                                        RichText::new("工坊更新")
                                            .size(fsz(13.0))
                                            .color(color_text()),
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!("检查失败: {}", e)).color(color_err()),
                                        )
                                        .wrap(),
                                    );
                                }
                            }
                            if let Some((done, total)) = progress {
                                let frac = if total > 0 {
                                    (done as f32 / total as f32).clamp(0.0, 1.0)
                                } else {
                                    0.0
                                };
                                ui.add_space(6.0);
                                ui.add(
                                    egui::ProgressBar::new(frac)
                                        .text(format!(
                                            "{} / {}",
                                            util::human_size(done),
                                            util::human_size(total)
                                        ))
                                        .desired_width(ui.available_width()),
                                );
                            }
                        });
                    ui.add_space(10.0);

                    egui::Grid::new("detail_info")
                        .num_columns(2)
                        .spacing([14.0, 7.0])
                        .show(ui, |ui| {
                            info_row(ui, "文件名", &addon.key);
                            info_row(
                                ui,
                                "分类",
                                &format!(
                                    "{}{}",
                                    addon.category.effective.label(),
                                    if addon.category.manual { "（手动）" } else { "（自动检测）" }
                                ),
                            );
                            info_row(ui, "大小", &util::human_size(addon.size));
                            info_row(ui, "修改时间", &util::pretty_time(addon.modified_ts));
                            let push_text = if !has_game_dir {
                                "未设置游戏 addons 目录".to_string()
                            } else if let Some(link) = &pushed_link {
                                format!("已推送到游戏 addons（{}）", link)
                            } else if addon.enabled {
                                "未推送（点「推送到游戏」生效）".to_string()
                            } else {
                                "未推送".to_string()
                            };
                            info_row(ui, "推送状态", &push_text);
                            if let Some(id) = &addon.workshop_id {
                                let extra = if addon.workshop_id_from_filename() {
                                    "（按文件名识别）"
                                } else {
                                    ""
                                };
                                info_row(ui, "工坊 ID", &format!("{}{}", id, extra));
                            }
                            if !addon.version.trim().is_empty() {
                                info_row(ui, "版本", addon.version.trim());
                            }
                            if !addon.author.trim().is_empty() {
                                info_row(ui, "作者", addon.author.trim());
                            }
                            if !addon.tags.is_empty() {
                                info_row(ui, "标签", &addon.tags.join(" / "));
                            }
                        });
                    ui.add_space(6.0);
                    let full = addon.path.display().to_string();
                    let dir_text = addon
                        .path
                        .parent()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| full.clone());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("所在目录")
                                .color(color_weak())
                                .size(fsz(12.0)),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(&dir_text)
                                    .color(color_weak())
                                    .size(fsz(12.0)),
                            )
                            .truncate(),
                        )
                        .on_hover_text(full);
                    });

                    if let Some(err) = &addon.error {
                        ui.add_space(6.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("VPK 解析失败: {}", err))
                                    .color(color_err())
                                    .size(fsz(12.5)),
                            )
                            .wrap(),
                        );
                    }

                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("描述")
                            .size(fsz(13.0))
                            .color(color_text()),
                    );
                    ui.add_space(4.0);
                    let desc = clip_chars(&util::strip_bbcode(&addon.description), 8000);
                    egui::Frame::group(ui.style())
                        .inner_margin(egui::Margin::same(10.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            if desc.trim().is_empty() {
                                ui.label(RichText::new("（无描述）").color(color_weak()));
                            } else {
                                ui.add(
                                    egui::Label::new(RichText::new(desc).size(fsz(13.0)).color(color_text()))
                                        .wrap(),
                                );
                            }
                        });
                    ui.add_space(12.0);
                });

            if open_conflicts {
                self.show_conflicts = true;
            }
            if let Some(act) = action {
                self.apply_detail_action(key, act);
            }
        });
    }

    fn draw_status_bar(&mut self, ctx: &egui::Context) {
        let total = self.addons.len();
        let filtered = !self.search.trim().is_empty()
            || self.filter != Filter::All
            || self.category_filter.is_some();
        let visible = if self.dir.is_some() && filtered {
            self.visible_indices().len()
        } else {
            total
        };
        let (_, _, workshop, updates) = self.counts();
        let _ = workshop;
        let mut parts: Vec<String> = Vec::new();
        if filtered {
            parts.push(format!("当前显示 {} / {}", visible, total));
        }
        if updates > 0 {
            parts.push(format!("有更新 {} 个", updates));
        }
        let conflict_n = self.conflicts.conflicts.len();
        if conflict_n > 0 {
            parts.push(format!("冲突 {} 组", conflict_n));
        }
        let right_text = parts.join("  ·  ");
        let status = self.status.clone();
        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(right_text).color(color_weak()).size(fsz(12.0)));
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(status).color(color_weak()).size(fsz(12.5)),
                            )
                            .truncate(),
                        );
                    });
                });
            });
            ui.add_space(4.0);
        });
    }

    fn save_settings(&mut self) {
        if let Err(e) = config::save_config(&self.cfg) {
            self.settings_msg = Some((format!("保存设置失败: {}", e), true));
        }
    }

    fn toast(&mut self, text: impl Into<String>, color: Color32) {
        self.toast = Some(Toast {
            text: text.into(),
            color,
            until: std::time::Instant::now() + Duration::from_secs(3),
        });
    }

    fn spawn_ip_retest(&mut self) {
        if self.ip_testing {
            return;
        }
        self.ip_testing = true;
        self.ip_error = None;
        let tx = self.tx.clone();
        let operator = self.cfg.ip_operator();
        std::thread::spawn(move || {
            let res = ipselect::retest(&operator);
            let _ = tx.send(Msg::IpTested(res));
        });
    }

    /// Fetch `latest.json` in the background and compare against the running version.
    fn spawn_app_update_check(&mut self, manual: bool) {
        if self.upd_checking {
            return;
        }
        self.upd_checking = true;
        self.upd_manual_check = manual;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = appupdate::check(&appupdate::manifest_url());
            let _ = tx.send(Msg::AppUpdateChecked(res));
        });
    }

    /// Open the new build's public download link in the default browser.
    fn open_update_url(&mut self, url: &str) {
        match appupdate::open_url(url) {
            Ok(()) => self.upd_open_error = None,
            Err(e) => self.upd_open_error = Some(e),
        }
    }

    fn draw_settings(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        if self.sys_fonts.is_empty() {
            self.sys_fonts = util::system_fonts();
        }
        let sys_fonts = self.sys_fonts.clone();
        let mut open = true;
        let mut close = false;
        let mut font_changed = false;
        let mut size_changed = false;
        let mut scale_changed = false;
        let mut theme_changed = false;
        let mut pick_font = false;
        let mut chosen_font: Option<PathBuf> = None;
        let mut reset_font = false;
        let mut reset_scale = false;
        let mut reset_size = false;
        let mut reset_appearance = false;
        let mut ip_save = false;
        let mut ip_retest = false;
        let mut ip_auto_retest = false;
        let mut open_cfg_dir = false;
        let mut pick_library = false;
        let mut pick_game = false;
        let mut auto_detect_game = false;
        let mut auto_push_changed = false;
        let mut unpush_now = false;
        let mut migrate_now = false;
        let mut check_update_now = false;
        let mut auto_check_changed = false;
        let mut open_update_dialog = false;

        let scr = ctx.screen_rect();
        let dlg_w = 500.0_f32.min(scr.width() - 24.0).max(280.0);
        let max_h = (scr.height() - 90.0).max(180.0);
        let inner_w = dlg_w - 22.0;
        egui::Window::new("设置")
            .collapsible(false)
            .resizable(false)
            .default_width(dlg_w)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(inner_w);
                ui.set_max_width(inner_w);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.selectable_value(&mut self.settings_tab, SettingsTab::Appearance, "外观");
                    ui.selectable_value(&mut self.settings_tab, SettingsTab::Download, "下载");
                    ui.selectable_value(&mut self.settings_tab, SettingsTab::Folders, "目录");
                    ui.selectable_value(&mut self.settings_tab, SettingsTab::About, "关于");
                });
                ui.separator();
                ui.spacing_mut().slider_width = (dlg_w - 200.0).max(150.0);
                egui::ScrollArea::vertical()
                    .id_salt("settings_scroll")
                    .max_height((max_h - 118.0).max(140.0))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        match self.settings_tab {
                            SettingsTab::Appearance => {
                                // ---- theme ----
                                ui.label(RichText::new("主题").size(fsz(13.0)).color(color_text()));
                                let cur_mode = self.cfg.theme_mode().to_string();
                                let cur_style = self.cfg.theme_style().to_string();
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("明暗")
                                            .color(color_weak())
                                            .size(fsz(12.0)),
                                    );
                                    for (id, label, tip) in [
                                        ("system", "跟随系统", "随 Windows 的浅色 / 深色设置自动切换"),
                                        ("light", "浅色", "始终使用浅色配色"),
                                        ("dark", "深色", "始终使用深色配色"),
                                    ] {
                                        if ui
                                            .selectable_label(cur_mode == id, label)
                                            .on_hover_text(tip)
                                            .clicked()
                                            && cur_mode != id
                                        {
                                            self.cfg.theme_mode = Some(id.to_string());
                                            theme_changed = true;
                                        }
                                    }
                                });
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new("风格")
                                            .color(color_weak())
                                            .size(fsz(12.0)),
                                    );
                                    for (id, label, tip) in STYLE_OPTIONS {
                                        if ui
                                            .selectable_label(cur_style == id, label)
                                            .on_hover_text(tip)
                                            .clicked()
                                            && cur_style != id
                                        {
                                            self.cfg.theme_style = Some(id.to_string());
                                            self.cfg.theme = None;
                                            theme_changed = true;
                                        }
                                    }
                                });

                                ui.add_space(10.0);
                                ui.separator();

                                // ---- font ----
                                ui.label(RichText::new("字体").size(fsz(13.0)).color(color_text()));
                                let cur_font_display = self
                                    .cfg
                                    .font_path
                                    .as_deref()
                                    .map(|p| font_display_name(Path::new(p), &sys_fonts));
                                match &cur_font_display {
                                    Some(name) => {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format!("当前: {}", name))
                                                    .color(color_weak())
                                                    .size(fsz(12.5)),
                                            )
                                            .wrap(),
                                        );
                                    }
                                    None => {
                                        ui.label(
                                            RichText::new("当前: 系统默认中文字体")
                                                .color(color_weak())
                                                .size(fsz(12.5)),
                                        );
                                    }
                                }
                                ui.horizontal(|ui| {
                                    ui.add(
                                        singleline_edit(ui, &mut self.font_filter)
                                            .hint_text("筛选字体…")
                                            .desired_width(96.0),
                                    );
                                    let combo_label = cur_font_display
                                        .clone()
                                        .unwrap_or_else(|| "系统默认中文字体".to_string());
                                    let combo_w = ui.available_width().max(120.0);
                                    egui::ComboBox::from_id_salt("font_pick")
                                        .selected_text(truncate_text(&combo_label, 24))
                                        .width(combo_w)
                                        .height(320.0)
                                        .show_ui(ui, |ui| {
                                            let needle = self.font_filter.trim().to_lowercase();
                                            if needle.is_empty()
                                                && ui
                                                    .selectable_label(
                                                        self.cfg.font_path.is_none(),
                                                        "系统默认中文字体",
                                                    )
                                                    .clicked()
                                            {
                                                reset_font = true;
                                                ui.close_menu();
                                            }
                                            let mut shown = 0usize;
                                            for (name, path) in &sys_fonts {
                                                let fname = path
                                                    .file_name()
                                                    .map(|n| n.to_string_lossy().to_lowercase())
                                                    .unwrap_or_default();
                                                if !needle.is_empty()
                                                    && !name.to_lowercase().contains(&needle)
                                                    && !fname.contains(&needle)
                                                {
                                                    continue;
                                                }
                                                shown += 1;
                                                let is_cur = self
                                                    .cfg
                                                    .font_path
                                                    .as_deref()
                                                    .map(|p| same_path(Path::new(p), path))
                                                    .unwrap_or(false);
                                                if ui
                                                    .selectable_label(is_cur, name)
                                                    .on_hover_text(path.display().to_string())
                                                    .clicked()
                                                {
                                                    chosen_font = Some(path.clone());
                                                    ui.close_menu();
                                                }
                                            }
                                            if shown == 0 {
                                                ui.label(
                                                    RichText::new("没有匹配的系统字体")
                                                        .color(color_weak()),
                                                );
                                            }
                                        });
                                });
                                ui.horizontal(|ui| {
                                    if ui.button("从文件选择…").clicked() {
                                        pick_font = true;
                                    }
                                    if ui
                                        .add_enabled(
                                            self.cfg.font_path.is_some(),
                                            egui::Button::new("恢复默认字体"),
                                        )
                                        .clicked()
                                    {
                                        reset_font = true;
                                    }
                                    ui.label(
                                        RichText::new(format!(
                                            "已列出 {} 个系统字体",
                                            sys_fonts.len()
                                        ))
                                        .color(color_weak())
                                        .size(fsz(11.5)),
                                    );
                                });
                                ui.add(
                                    egui::Label::new(
                                        RichText::new("支持 .ttf / .otf / .ttc；缺字自动回退默认中文字体。")
                                            .color(color_weak())
                                            .size(fsz(11.5)),
                                    )
                                    .wrap(),
                                );
                                if let Some((msg, is_err)) = &self.settings_msg {
                                    let col = if *is_err { color_err() } else { color_ok() };
                                    ui.add(
                                        egui::Label::new(RichText::new(msg).color(col).size(fsz(12.0))).wrap(),
                                    );
                                }

                                ui.add_space(10.0);
                                ui.separator();

                                // ---- ui scale ----
                                ui.label(
                                    RichText::new("界面缩放").size(fsz(13.0)).color(color_text()),
                                );
                                let mut pct = (self.cfg.ui_scale() * 100.0).round();
                                ui.horizontal(|ui| {
                                    let resp = ui.add(
                                        egui::Slider::new(&mut pct, 70.0..=200.0)
                                            .step_by(5.0)
                                            .suffix("%"),
                                    );
                                    if resp.changed() {
                                        self.cfg.ui_scale = Some(
                                            (pct / 100.0).clamp(config::MIN_UI_SCALE, config::MAX_UI_SCALE),
                                        );
                                        scale_changed = true;
                                    }
                                    if ui
                                        .add_enabled(
                                            (self.cfg.ui_scale() - config::DEFAULT_UI_SCALE).abs() > 0.001,
                                            egui::Button::new("重置"),
                                        )
                                        .clicked()
                                    {
                                        reset_scale = true;
                                    }
                                });

                                ui.add_space(10.0);
                                ui.separator();

                                // ---- font size ----
                                ui.label(
                                    RichText::new("字体大小").size(fsz(13.0)).color(color_text()),
                                );
                                let mut fs = self.cfg.font_size();
                                ui.horizontal(|ui| {
                                    let resp = ui.add(
                                        egui::Slider::new(&mut fs, config::MIN_FONT_SIZE..=config::MAX_FONT_SIZE)
                                            .step_by(0.5)
                                            .suffix(" pt"),
                                    );
                                    if resp.changed() {
                                        self.cfg.font_size = Some(fs);
                                        size_changed = true;
                                    }
                                    if ui
                                        .add_enabled(
                                            (self.cfg.font_size() - config::DEFAULT_FONT_SIZE).abs() > 0.001,
                                            egui::Button::new("重置"),
                                        )
                                        .clicked()
                                    {
                                        reset_size = true;
                                    }
                                });

                                ui.add_space(10.0);
                                egui::Frame::group(ui.style())
                                    .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new("预览：VPKeeper — 求生之路 2 模组库 — The quick brown fox 0123456789")
                                                    .size(fsz(13.0))
                                                    .color(color_text()),
                                            )
                                            .wrap(),
                                        );
                                    });

                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    if ui
                                        .add_enabled(
                                            self.cfg.font_path.is_some()
                                                || self.cfg.theme_style() != "default"
                                                || self.cfg.theme_mode() != "system"
                                                || (self.cfg.ui_scale() - config::DEFAULT_UI_SCALE).abs() > 0.001
                                                || (self.cfg.font_size() - config::DEFAULT_FONT_SIZE).abs() > 0.001,
                                            egui::Button::new("恢复全部外观默认值"),
                                        )
                                        .clicked()
                                    {
                                        reset_appearance = true;
                                    }
                                });
                            }
                            SettingsTab::Download => {
                                // ---- download queue concurrency (LytVPK style) ----
                                ui.label(
                                    RichText::new("下载设置")
                                        .size(fsz(13.0))
                                        .color(color_text()),
                                );
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("同时下载任务数").size(fsz(12.5)));
                                    let cur_n = self.cfg.max_concurrent_downloads();
                                    let mut sel_n = cur_n;
                                    egui::ComboBox::from_id_salt("max_concurrent_downloads_combo")
                                        .width(86.0)
                                        .selected_text(format!("{} 个", cur_n))
                                        .show_ui(ui, |ui| {
                                            for n in config::MIN_CONCURRENT_DOWNLOADS
                                                ..=config::MAX_CONCURRENT_DOWNLOADS
                                            {
                                                ui.selectable_value(&mut sel_n, n as usize, format!("{} 个", n));
                                            }
                                        });
                                    if sel_n != cur_n {
                                        self.cfg.max_concurrent_downloads = Some(sel_n as u8);
                                        ip_save = true;
                                    }
                                });
                                ui.add(
                                    egui::Label::new(
                                        RichText::new("超出上限的任务排队等待；共享带宽，并非越大越快。")
                                            .color(color_weak())
                                            .size(fsz(11.5)),
                                    )
                                    .wrap(),
                                );
                                if self.dl_running {
                                    ui.label(
                                        RichText::new("下载进行中：新的设置将在下一批下载生效")
                                            .color(color_warn())
                                            .size(fsz(11.5)),
                                    );
                                }
                                ui.add_space(10.0);
                                // ---- workshop download acceleration (IP selection + parallel chunks) ----
                                ui.label(
                                    RichText::new("Steam CDN 下载加速")
                                        .size(fsz(13.0))
                                        .color(color_text()),
                                );
                                let mut opt_on = self.cfg.ip_optimize();
                                if ui
                                    .checkbox(&mut opt_on, "自动优选最快的 Steam CDN 节点")
                                    .changed()
                                {
                                    self.cfg.ip_optimize = Some(opt_on);
                                    ip_save = true;
                                    ipselect::invalidate();
                                    if opt_on && ipselect::valid_fixed_ip(&self.cfg.ip_fixed()).is_none() {
                                        ip_auto_retest = true;
                                    }
                                }
                                ui.add(
                                    egui::Label::new(
                                        RichText::new("自动测速优选 CDN 节点；大文件分块、最多 8 线程下载。")
                                            .color(color_weak())
                                            .size(fsz(11.5)),
                                    )
                                    .wrap(),
                                );
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("运营商").size(fsz(12.5)));
                                    let cur_op = self.cfg.ip_operator();
                                    let mut sel_op = cur_op.clone();
                                    egui::ComboBox::from_id_salt("ip_operator_combo")
                                        .width(120.0)
                                        .selected_text(if cur_op.is_empty() {
                                            "不指定".to_string()
                                        } else {
                                            cur_op.clone()
                                        })
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(&mut sel_op, String::new(), "不指定");
                                            for op in ipselect::OPERATORS {
                                                ui.selectable_value(&mut sel_op, op.to_string(), op);
                                            }
                                        });
                                    if sel_op != cur_op {
                                        self.cfg.ip_operator = if sel_op.is_empty() { None } else { Some(sel_op) };
                                        ip_save = true;
                                        ipselect::invalidate();
                                        if self.cfg.ip_optimize()
                                            && ipselect::valid_fixed_ip(&self.cfg.ip_fixed()).is_none()
                                        {
                                            ip_auto_retest = true;
                                        }
                                    }
                                });
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("固定 IP").size(fsz(12.5)));
                                    ui.add(
                                        singleline_edit(ui, &mut self.ip_fixed_input)
                                            .hint_text("留空 = 自动优选")
                                            .desired_width(170.0),
                                    );
                                });
                                // Persist the fixed-IP text as typed; invalid text simply means "auto" at download time.
                                let fixed_trim = self.ip_fixed_input.trim().to_string();
                                if self.cfg.ip_fixed() != fixed_trim {
                                    self.cfg.ip_fixed = if fixed_trim.is_empty() {
                                        None
                                    } else {
                                        Some(fixed_trim.clone())
                                    };
                                    ipselect::invalidate();
                                    ip_save = true;
                                }
                                if !fixed_trim.is_empty() && ipselect::valid_fixed_ip(&fixed_trim).is_none() {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new("固定 IP 格式不正确（需为 IPv4/IPv6），当前按自动优选处理")
                                                .color(color_warn())
                                                .size(fsz(11.5)),
                                        )
                                        .wrap(),
                                    );
                                }
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    let can_retest = !self.ip_testing
                                        && self.cfg.ip_optimize()
                                        && ipselect::valid_fixed_ip(&self.cfg.ip_fixed()).is_none();
                                    if ui
                                        .add_enabled(
                                            can_retest,
                                            egui::Button::new(if self.ip_testing {
                                                "正在测速…"
                                            } else {
                                                "重新测速"
                                            }),
                                        )
                                        .clicked()
                                    {
                                        ip_retest = true;
                                    }
                                    if self.ip_testing {
                                        ui.spinner();
                                    }
                                });
                                let status_text = if !self.cfg.ip_optimize() {
                                    "已关闭: 使用系统 DNS、单连接下载".to_string()
                                } else if let Some(ip) = ipselect::valid_fixed_ip(&self.cfg.ip_fixed()) {
                                    format!("固定使用: {}", ip)
                                } else if let Some(sel) = ipselect::cached() {
                                    format!(
                                        "当前最佳: {}（{}）{:.2} MB/s",
                                        sel.ip, sel.category, sel.speed_mbps
                                    )
                                } else if self.ip_testing {
                                    "正在获取 IP 池并测速…".to_string()
                                } else {
                                    "尚未测速（首次下载时自动选择）".to_string()
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(status_text)
                                            .color(if self.cfg.ip_optimize() { color_ok() } else { color_weak() })
                                            .size(fsz(12.0)),
                                    )
                                    .wrap(),
                                );
                                if let Some(err) = &self.ip_error {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!("测速失败: {}", err))
                                                .color(color_err())
                                                .size(fsz(11.5)),
                                        )
                                        .wrap(),
                                    );
                                } else if self.cfg.ip_optimize()
                                    && ipselect::valid_fixed_ip(&self.cfg.ip_fixed()).is_none()
                                    && !self.ip_testing
                                {
                                    if let Some(warn) = ipselect::pool_error() {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format!("IP 池提示: {}", warn))
                                                    .color(color_warn())
                                                    .size(fsz(11.5)),
                                            )
                                            .wrap(),
                                        );
                                    }
                                }
                            }
                            SettingsTab::Folders => {
                                ui.label(RichText::new("模组库").size(fsz(13.0)).color(color_text()));
                                ui.add(
                                    egui::Label::new(
                                        RichText::new("所有文件与启用状态都存在模组库；游戏 addons 里只放链接。")
                                            .color(color_weak())
                                            .size(fsz(11.5)),
                                    )
                                    .wrap(),
                                );
                                ui.add_space(4.0);
                                let lib_path = self
                                    .dir
                                    .as_ref()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_else(|| "未设置".to_string());
                                ui.add(
                                    egui::Label::new(RichText::new(lib_path).monospace().size(fsz(11.5))).wrap(),
                                );
                                ui.horizontal(|ui| {
                                    if ui
                                        .add_enabled(!self.is_busy(), egui::Button::new("更改模组库…"))
                                        .clicked()
                                    {
                                        pick_library = true;
                                    }
                                    if ui
                                        .add_enabled(self.dir.is_some(), egui::Button::new("打开"))
                                        .clicked()
                                    {
                                        if let Some(d) = &self.dir {
                                            util::open_folder(d, None);
                                        }
                                    }
                                });
                                ui.add_space(10.0);
                                ui.separator();

                                ui.label(
                                    RichText::new("游戏 addons 目录（推送目标）")
                                        .size(fsz(13.0))
                                        .color(color_text()),
                                );
                                let game_path = self
                                    .game_dir
                                    .as_ref()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_else(|| "未设置".to_string());
                                ui.add(
                                    egui::Label::new(RichText::new(game_path).monospace().size(fsz(11.5))).wrap(),
                                );
                                ui.horizontal(|ui| {
                                    if ui
                                        .add_enabled(!self.is_busy(), egui::Button::new("选择…"))
                                        .clicked()
                                    {
                                        pick_game = true;
                                    }
                                    if ui
                                        .add_enabled(!self.is_busy(), egui::Button::new("自动检测"))
                                        .clicked()
                                    {
                                        auto_detect_game = true;
                                    }
                                    if ui
                                        .add_enabled(self.game_dir.is_some(), egui::Button::new("打开"))
                                        .clicked()
                                    {
                                        if let Some(d) = &self.game_dir {
                                            util::open_folder(d, None);
                                        }
                                    }
                                });
                                ui.add_space(6.0);

                                let mut ap = self.cfg.auto_push();
                                if ui
                                    .checkbox(&mut ap, "启停后自动推送")
                                    .on_hover_text(
                                        "默认关闭：只改模组库，需点「推送到游戏」（Ctrl+P）才写入游戏；勾选后自动推送。移除推送会暂停自动推送。",
                                    )
                                    .changed()
                                {
                                    self.cfg.auto_push = Some(ap);
                                    auto_push_changed = true;
                                    if ap {
                                        // Explicitly turning auto push back on also lifts a
                                        // pause left by an earlier "移除推送".
                                        if self.lib_state.push_paused {
                                            self.lib_state.push_paused = false;
                                            if let Some(lib) = &self.dir {
                                                let _ = library::save(lib, &self.lib_state);
                                            }
                                            self.push_state_dirty = true;
                                        }
                                        self.request_push();
                                    }
                                }
                                ui.add(
                                    egui::Label::new(
                                        RichText::new("推送方式：符号链接 → 硬链接 → 复制。只管理 l4d2mm_link_*.vpk 与 addonlist.txt 中的同名条目。")
                                            .color(color_weak())
                                            .size(fsz(11.5)),
                                    )
                                    .wrap(),
                                );
                                ui.add_space(10.0);
                                ui.separator();

                                ui.label(RichText::new("工具").size(fsz(13.0)).color(color_text()));
                                let has_game = self.game_dir.is_some();
                                if ui
                                    .add_enabled(has_game && !self.is_busy(), egui::Button::new("移除已推送的链接"))
                                    .on_hover_text("删除 addons 中的 l4d2mm_link_*.vpk 与 addonlist.txt 对应条目，保留模组库文件；并暂停自动推送")
                                    .clicked()
                                {
                                    unpush_now = true;
                                }
                                if self.lib_state.push_paused {
                                    ui.label(
                                        RichText::new("自动推送已暂停：点「推送到游戏」恢复")
                                            .color(color_warn())
                                            .size(fsz(11.5)),
                                    );
                                }
                                ui.add_space(4.0);
                                let unmanaged = self
                                    .game_dir
                                    .as_ref()
                                    .map(|g| library::count_unmanaged_vpk(g))
                                    .unwrap_or(0);
                                let migrate_label =
                                    format!("把游戏 addons 里的 {} 个 mod 迁移到模组库…", unmanaged);
                                if ui
                                    .add_enabled(
                                        has_game && unmanaged > 0 && !self.is_busy() && self.dir.is_some(),
                                        egui::Button::new(migrate_label),
                                    )
                                    .on_hover_text(
                                        "把 addons 根目录的 .vpk（含 .meta、预览图）移入模组库并启用，原位置改为链接",
                                    )
                                    .clicked()
                                {
                                    migrate_now = true;
                                }
                                if has_game && unmanaged == 0 {
                                    ui.label(
                                        RichText::new("游戏 addons 里没有需要迁移的散装 .vpk")
                                            .color(color_weak())
                                            .size(fsz(11.5)),
                                    );
                                }
                            }
                            SettingsTab::About => {
                                ui.label(
                                    RichText::new(format!(
                                        "VPKeeper v{}",
                                        env!("CARGO_PKG_VERSION")
                                    ))
                                    .size(fsz(15.0))
                                    .color(color_text()),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(                                        "L4D2 模组库管理器：模组库集中存放 VPK，启用的 mod 链接进游戏 addons。支持分类、冲突检测、更新检查与工坊下载。")
                                            .color(color_weak())
                                            .size(fsz(12.0)),
                                    )
                                    .wrap(),
                                );
                                ui.add_space(10.0);
                                ui.separator();
                                ui.label(RichText::new("更新").size(fsz(13.0)).color(color_text()));
                                ui.horizontal(|ui| {
                                    let checking = self.upd_checking;
                                    if ui
                                        .add_enabled(
                                            !checking,
                                            egui::Button::new(if checking {
                                                "正在检查…"
                                            } else {
                                                "检查更新"
                                            }),
                                        )
                                        .clicked()
                                    {
                                        check_update_now = true;
                                    }
                                    let mut auto = self.cfg.auto_check_update();
                                    if ui
                                        .checkbox(&mut auto, "启动时自动检查")
                                        .on_hover_text("每次启动时静默检查新版本，有新版才弹窗提示")
                                        .changed()
                                    {
                                        self.cfg.auto_check_update = Some(auto);
                                        auto_check_changed = true;
                                    }
                                });
                                match &self.upd_result {
                                    Some(Ok(o)) if o.newer => {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(format!(
                                                    "发现新版本 v{}（当前 v{}）",
                                                    o.manifest.version.trim(),
                                                    o.current
                                                ))
                                                .color(color_blue())
                                                .size(fsz(12.0)),
                                            );
                                            if ui.button("查看更新").clicked() {
                                                open_update_dialog = true;
                                            }
                                        });
                                    }
                                    Some(Ok(o)) => {
                                        ui.label(
                                            RichText::new(format!(
                                                "已是最新版本（v{}）",
                                                o.current
                                            ))
                                            .color(color_weak())
                                            .size(fsz(12.0)),
                                        );
                                    }
                                    Some(Err(e)) => {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format!("检查失败: {}", e))
                                                    .color(color_err())
                                                    .size(fsz(12.0)),
                                            )
                                            .wrap(),
                                        );
                                    }
                                    None => {}
                                }
                                ui.add_space(10.0);
                                ui.separator();
                                ui.label(RichText::new("配置").size(fsz(13.0)).color(color_text()));
                                egui::Grid::new("about_paths")
                                    .num_columns(2)
                                    .spacing([12.0, 6.0])
                                    .show(ui, |ui| {
                                        ui.label(RichText::new("配置文件").color(color_weak()).size(fsz(12.0)));
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(config::config_path().display().to_string())
                                                    .monospace()
                                                    .size(fsz(11.5)),
                                            )
                                            .wrap(),
                                        );
                                        ui.end_row();
                                        ui.label(RichText::new("缩略图缓存").color(color_weak()).size(fsz(12.0)));
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(config::thumbs_dir().display().to_string())
                                                    .monospace()
                                                    .size(fsz(11.5)),
                                            )
                                            .wrap(),
                                        );
                                        ui.end_row();
                                        ui.label(RichText::new("模组库").color(color_weak()).size(fsz(12.0)));
                                        let d = self
                                            .dir
                                            .as_ref()
                                            .map(|p| p.display().to_string())
                                            .unwrap_or_else(|| "未设置".to_string());
                                        ui.add(
                                            egui::Label::new(RichText::new(d).monospace().size(fsz(11.5))).wrap(),
                                        );
                                        ui.end_row();
                                        ui.label(RichText::new("游戏 addons").color(color_weak()).size(fsz(12.0)));
                                        let g = self
                                            .game_dir
                                            .as_ref()
                                            .map(|p| p.display().to_string())
                                            .unwrap_or_else(|| "未设置".to_string());
                                        ui.add(
                                            egui::Label::new(RichText::new(g).monospace().size(fsz(11.5))).wrap(),
                                        );
                                        ui.end_row();
                                    });
                                ui.add_space(8.0);
                                if ui.button("打开配置目录").clicked() {
                                    open_cfg_dir = true;
                                }
                            }
                        }
                        ui.add_space(6.0);
                    });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(primary_button("完成")).clicked() {
                            close = true;
                        }
                    });
                });
            });

        if pick_font {
            if let Some(p) = rfd::FileDialog::new()
                .set_title("选择字体文件")
                .add_filter("字体文件", &["ttf", "otf", "ttc"])
                .pick_file()
            {
                chosen_font = Some(p);
            }
        }
        if let Some(p) = chosen_font {
            {
                match validate_font_file(&p) {
                    Ok(()) => {
                        let name = p
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| p.display().to_string());
                        self.cfg.font_path = Some(p.to_string_lossy().into_owned());
                        self.settings_msg = Some((format!("已应用字体: {}", name), false));
                        font_changed = true;
                    }
                    Err(e) => {
                        self.settings_msg = Some((format!("字体无效: {}", e), true));
                    }
                }
            }
        }
        if reset_font {
            self.cfg.font_path = None;
            self.settings_msg = Some(("已恢复默认字体".to_string(), false));
            font_changed = true;
        }
        if reset_scale {
            self.cfg.ui_scale = None;
            scale_changed = true;
        }
        if reset_size {
            self.cfg.font_size = None;
            size_changed = true;
        }
        if reset_appearance {
            self.cfg.font_path = None;
            self.cfg.theme = None;
            self.cfg.theme_mode = None;
            self.cfg.theme_style = None;
            self.cfg.ui_scale = None;
            self.cfg.font_size = None;
            self.settings_msg = Some(("已恢复全部外观默认值".to_string(), false));
            font_changed = true;
            size_changed = true;
            scale_changed = true;
            theme_changed = true;
        }
        if open_cfg_dir {
            util::open_folder(&config::config_dir(), None);
        }
        if auto_push_changed {
            self.save_settings();
            self.toast(
                if self.cfg.auto_push() {
                    "已开启：启停 mod 后自动推送到游戏"
                } else {
                    "已关闭自动推送：启停后需点击「推送到游戏」生效"
                },
                color_ok(),
            );
        }
        if pick_library {
            self.pick_library_dir();
        }
        if pick_game {
            self.pick_game_dir();
        }
        if auto_detect_game && !self.auto_detect_game_dir() {
            self.alert = Some((
                "未找到游戏目录".to_string(),
                "没有自动检测到 Left 4 Dead 2 的 addons 目录，请手动点击「选择…」。".to_string(),
            ));
        }
        if unpush_now {
            self.confirm_unpush = true;
        }
        if migrate_now {
            self.start_migrate();
        }
        if auto_check_changed {
            self.save_settings();
        }
        if check_update_now {
            self.spawn_app_update_check(true);
        }
        if open_update_dialog {
            self.upd_dialog = true;
            self.upd_open_error = None;
        }

        if font_changed {
            setup_fonts(ctx, self.cfg.font_path.as_deref().map(Path::new));
            ctx.request_repaint();
        }
        if size_changed {
            apply_text_size(ctx, self.cfg.font_size());
            ctx.request_repaint();
        }
        if scale_changed {
            ctx.set_zoom_factor(self.cfg.ui_scale());
            ctx.request_repaint();
        }
        if theme_changed {
            apply_theme(ctx, self.cfg.theme_mode(), self.cfg.theme_style());
            ctx.request_repaint();
        }
        if font_changed || size_changed || scale_changed || theme_changed || ip_save {
            self.save_settings();
        }
        if ip_retest || ip_auto_retest {
            self.spawn_ip_retest();
        }
        if close || !open {
            self.show_settings = false;
            self.settings_msg = None;
        }
    }

    fn draw_download(&mut self, ctx: &egui::Context) {
        if !self.show_dl {
            return;
        }
        let scr = ctx.screen_rect();
        let dlg_w = (scr.width() - 80.0).clamp(360.0, 920.0);
        let max_h = (scr.height() - 100.0).max(260.0);
        let list_h = (max_h - fsz(248.0)).max(140.0);
        let has_dir = self.dir.is_some();
        let op_block = matches!(self.op, Some(Op::Update) | Some(Op::Import));
        let mut open = true;
        let mut do_close = false;
        let mut actions: Vec<DlAction> = Vec::new();

        egui::Window::new("从创意工坊下载")
            .collapsible(false)
            .resizable(false)
            .default_width(dlg_w)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(dlg_w - 24.0);
                ui.set_max_width(dlg_w - 24.0);
                ui.add_space(2.0);

                let running = self.dl_running;
                let parsing = self.dl_parsing;
                let thumbs_pending = self.dl_thumbs_pending;
                let dl_error = self.dl_error.clone();

                ui.label(RichText::new("解析链接").size(fsz(14.0)));
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "粘贴工坊物品 / 合集链接或 ID，多个用空格、逗号或换行分隔。",
                        )
                        .color(color_weak())
                        .size(fsz(11.5)),
                    )
                    .wrap(),
                );
                ui.add_space(2.0);

                let busy = parsing || running;
                let mut enter = false;
                ui.horizontal(|ui| {
                    let has_text = !self.dl_input.is_empty();
                    let btn_w = 112.0 + if has_text { 34.0 } else { 0.0 };
                    let edit_w = (ui.available_width() - btn_w).max(120.0);
                    let te = ui.add(
                        singleline_edit(ui, &mut self.dl_input)
                            .hint_text("粘贴创意工坊链接或 ID，如 https://steamcommunity.com/sharedfiles/filedetails/?id=2399854060")
                            .desired_width(edit_w),
                    );
                    if self.dl_focus_once {
                        te.request_focus();
                        self.dl_focus_once = false;
                    }
                    if te.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        enter = true;
                    }
                    if has_text
                        && ui
                            .add(clear_button())
                            .on_hover_text("清空输入")
                            .clicked()
                    {
                        self.dl_input.clear();
                    }
                    let can_parse = !busy && !self.dl_input.trim().is_empty();
                    let parse_btn = if can_parse {
                        primary_button("解析")
                    } else {
                        egui::Button::new("解析")
                    };
                    let clicked = ui
                        .add_enabled(can_parse, parse_btn)
                        .on_hover_text("解析链接（Enter）")
                        .clicked();
                    if (clicked || enter) && can_parse {
                        actions.push(DlAction::Parse);
                    }
                });

                if parsing {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new("正在向 Steam 查询工坊信息…").color(color_weak()).size(fsz(12.0)));
                    });
                }
                if let Some(err) = &dl_error {
                    ui.add(
                        egui::Label::new(RichText::new(err).color(color_err()).size(fsz(12.5))).wrap(),
                    );
                }
                if !has_dir && !self.dl_groups.is_empty() {
                    ui.add(
                        egui::Label::new(
                            RichText::new("尚未设置模组库：可先解析，下载前需选择模组库。")
                                .color(color_warn())
                                .size(fsz(12.0)),
                        )
                        .wrap(),
                    );
                }

                if !self.dl_groups.is_empty() {
                    let group_n = self.dl_groups.len();
                    let total: usize = self.dl_groups.iter().map(|g| g.items.len()).sum();
                    let ok: usize = self
                        .dl_groups
                        .iter()
                        .flat_map(|g| g.items.iter())
                        .filter(|i| i.item.downloadable)
                        .count();
                    let installed: usize = self
                        .dl_groups
                        .iter()
                        .flat_map(|g| g.items.iter())
                        .filter(|i| i.item.is_installed())
                        .count();
                    let pre_only = self.dl_only_dl;
                    let pre_needle = self.dl_search.trim().to_lowercase();
                    let shown = self
                        .dl_groups
                        .iter()
                        .flat_map(|g| g.items.iter())
                        .filter(|it| !pre_only || it.item.downloadable)
                        .filter(|it| dl_matches(&it.item, &pre_needle))
                        .count();
                    let summary = format!(
                        "{} 组 · 共 {} 项 · 可下载 {} · 已安装 {} · 显示 {}",
                        group_n, total, ok, installed, shown
                    );
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add(
                                singleline_edit(ui, &mut self.dl_search)
                                    .hint_text("筛选标题 / ID / 文件名")
                                    .desired_width(170.0),
                            );
                            ui.checkbox(&mut self.dl_only_dl, "仅显示可下载")
                                .on_hover_text("隐藏不可下载的条目（合集封面、预览图等）");
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(summary).color(color_weak()).size(fsz(12.0)),
                                    )
                                    .truncate(),
                                );
                            });
                        });
                    });
                    ui.separator();
                } else if !parsing {
                    ui.add_space(10.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(
                                "解析后列出物品 / 合集子项 / 必需物品，可直接下载到模组库。",
                            )
                            .color(color_weak())
                            .size(fsz(12.5)),
                        );
                    });
                    ui.add_space(10.0);
                }

                if !self.dl_groups.is_empty() {
                    let only_dl = self.dl_only_dl;
                    let needle = self.dl_search.trim().to_lowercase();
                    let groups = &mut self.dl_groups;
                    let textures = &mut self.textures;
                    let k = font_scale().clamp(1.0, 1.8);
                    let thumb_box = Vec2::new((128.0 * k).round(), (72.0 * k).round());

                    egui::ScrollArea::vertical()
                        .id_salt("dl_scroll")
                        .max_height(list_h)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for g in groups.iter_mut() {
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui
                                            .button(RichText::new("复制链接").size(fsz(11.5)))
                                            .clicked()
                                        {
                                            ui.ctx().copy_text(g.url.clone());
                                        }
                                        if ui
                                            .button(RichText::new("打开工坊页").size(fsz(11.5)))
                                            .clicked()
                                        {
                                            actions.push(DlAction::OpenWorkshop(g.url.clone()));
                                        }
                                        if g.items.len() > 1 {
                                            let dl: Vec<WorkshopItem> = g
                                                .items
                                                .iter()
                                                .filter(|it| it.item.downloadable)
                                                .map(|it| it.item.clone())
                                                .collect();
                                            let n = dl.len();
                                            let any_pending = g.items.iter().any(|it| {
                                                it.item.downloadable
                                                    && !matches!(it.status, DlStatus::Done(_))
                                            });
                                            let can = has_dir && !running && !op_block && n > 0 && any_pending;
                                            let dl_size: u64 = dl.iter().map(|i| i.size).sum();
                                            let label = format!("下载全部 ({})", n);
                                            let btn = if can {
                                                primary_button(&label)
                                            } else {
                                                egui::Button::new(label)
                                            };
                                            let hover = match g.kind {
                                                GroupKind::Collection => format!(
                                                    "依次下载该合集里所有可下载的物品，合计约 {}",
                                                    util::human_size(dl_size)
                                                ),
                                                GroupKind::Item => format!(
                                                    "下载该物品及其必需物品，合计约 {}",
                                                    util::human_size(dl_size)
                                                ),
                                            };
                                            if ui
                                                .add_enabled(can, btn)
                                                .on_hover_text(hover)
                                                .clicked()
                                            {
                                                actions.push(DlAction::Download(dl));
                                            }
                                        }
                                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                            let (kind_txt, kind_col) = match g.kind {
                                                GroupKind::Item => ("物品", color_ok()),
                                                GroupKind::Collection => ("合集", color_blue()),
                                            };
                                            ui.label(
                                                RichText::new(kind_txt)
                                                    .color(kind_col)
                                                    .size(fsz(11.5)),
                                            );
                                            let title = if g.title.trim().is_empty() {
                                                "(无标题)"
                                            } else {
                                                g.title.as_str()
                                            };
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(title).size(fsz(15.0)),
                                                )
                                                .truncate(),
                                            );
                                            ui.label(
                                                RichText::new(format!("#{}", g.root_id))
                                                    .color(color_weak())
                                                    .size(fsz(11.5)),
                                            );
                                        });
                                    });
                                });
                                if let Some(err) = &g.error {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!("解析失败: {}", err))
                                                .color(color_err())
                                                .size(fsz(12.0)),
                                        )
                                        .wrap(),
                                    );
                                }
                                if let Some(note) = &g.required_error {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!("必需物品检测: {}", note))
                                                .color(color_warn())
                                                .size(fsz(11.5)),
                                        )
                                        .wrap(),
                                    );
                                }

                                let shown_idx: Vec<usize> = g
                                    .items
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, it)| {
                                        (!only_dl || it.item.downloadable)
                                            && dl_matches(&it.item, &needle)
                                    })
                                    .map(|(i, _)| i)
                                    .collect();
                                if shown_idx.is_empty() && !g.items.is_empty() && g.error.is_none() {
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new("没有符合条件的条目，可清空筛选或勾选「仅显示可下载」。")
                                            .color(color_weak())
                                            .size(fsz(12.0)),
                                    );
                                    ui.add_space(4.0);
                                }
                                for &ii in &shown_idx {
                                    let it = &mut g.items[ii];
                                    // Resolve cached thumbnail once it has been fetched.
                                    if it.tex.is_none()
                                        && !it.tex_tried
                                        && !it.item.preview_url.is_empty()
                                    {
                                        match load_cached_thumb(ui.ctx(), textures, &it.item.id) {
                                            Some(Some(t)) => {
                                                it.tex = Some(t);
                                                it.tex_tried = true;
                                            }
                                            Some(None) => {
                                                it.tex_tried = true;
                                            }
                                            None => {
                                                if thumbs_pending == 0 {
                                                    it.tex_tried = true;
                                                }
                                            }
                                        }
                                    }

                                    let frame = egui::Frame::group(ui.style())
                                        .inner_margin(egui::Margin::same(8.0));
                                    frame.show(ui, |ui| {
                                        ui.set_min_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing = Vec2::new(10.0, 6.0);
                                            ui.allocate_ui_with_layout(
                                                thumb_box,
                                                Layout::centered_and_justified(
                                                    egui::Direction::TopDown,
                                                ),
                                                |ui| {
                                                    if let Some((id, size)) = it.tex {
                                                        let scaled = fit_size(size, thumb_box);
                                                        ui.add(egui::Image::new(
                                                            egui::load::SizedTexture::new(id, scaled),
                                                        ));
                                                    } else {
                                                        let (r, _) = ui.allocate_exact_size(
                                                            thumb_box,
                                                            egui::Sense::hover(),
                                                        );
                                                        ui.painter().rect_filled(
                                                            r,
                                                            4.0,
                                                            ui.visuals().extreme_bg_color,
                                                        );
                                                        let label = if it.item.preview_url.is_empty()
                                                            || it.tex_tried
                                                        {
                                                            "无预览"
                                                        } else {
                                                            "加载中…"
                                                        };
                                                        ui.painter().text(
                                                            r.center(),
                                                            Align2::CENTER_CENTER,
                                                            label,
                                                            egui::FontId::proportional(fsz(12.0)),
                                                            color_weak(),
                                                        );
                                                    }
                                                },
                                            );

                                            let action_w = 150.0;
                                            let info_w =
                                                (ui.available_width() - action_w - 8.0).max(120.0);
                                            ui.allocate_ui_with_layout(
                                                Vec2::new(info_w, thumb_box.y),
                                                Layout::top_down(Align::Min),
                                                |ui| {
                                                    ui.spacing_mut().item_spacing =
                                                        Vec2::new(6.0, 3.0);
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(if it.item.title.trim().is_empty() {
                                                                "(无标题)"
                                                            } else {
                                                                it.item.title.as_str()
                                                            })
                                                            .size(fsz(13.5)),
                                                        )
                                                        .truncate(),
                                                    );
                                                    let mut meta = format!("#{}", it.item.id);
                                                    if !it.item.filename.is_empty() {
                                                        meta.push_str(&format!(
                                                            " · {}",
                                                            it.item.filename
                                                        ));
                                                    }
                                                    if it.item.size > 0 {
                                                        meta.push_str(&format!(
                                                            " · {}",
                                                            util::human_size(it.item.size)
                                                        ));
                                                    }
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(meta)
                                                                .color(color_weak())
                                                                .size(fsz(11.5)),
                                                        )
                                                        .truncate(),
                                                    );
                                                    ui.horizontal(|ui| {
                                                        ui.spacing_mut().item_spacing.x = 8.0;
                                                        if it.item.is_main {
                                                            ui.label(
                                                                RichText::new("主物品")
                                                                    .color(color_blue())
                                                                    .size(fsz(11.5)),
                                                            );
                                                        } else if it.item.is_required {
                                                            ui.label(
                                                                RichText::new("必需物品")
                                                                    .color(color_warn())
                                                                    .size(fsz(11.5)),
                                                            );
                                                        }
                                                        match it.item.local {
                                                            LocalState::Enabled => {
                                                                ui.label(
                                                                    RichText::new("已安装（启用）")
                                                                        .color(color_ok())
                                                                        .size(fsz(11.5)),
                                                                );
                                                            }
                                                            LocalState::Disabled => {
                                                                ui.label(
                                                                    RichText::new("已安装（禁用）")
                                                                        .color(color_warn())
                                                                        .size(fsz(11.5)),
                                                                );
                                                            }
                                                            LocalState::None => {
                                                                ui.label(
                                                                    RichText::new("未安装")
                                                                        .color(color_weak())
                                                                        .size(fsz(11.5)),
                                                                );
                                                            }
                                                        }
                                                        if !it.item.downloadable {
                                                            let reason = it
                                                                .item
                                                                .reason
                                                                .clone()
                                                                .unwrap_or_else(|| "不可下载".to_string());
                                                            ui.add(
                                                                egui::Label::new(
                                                                    RichText::new(format!(
                                                                        "不可下载：{}",
                                                                        reason
                                                                    ))
                                                                    .color(color_warn())
                                                                    .size(fsz(11.5)),
                                                                )
                                                                .truncate(),
                                                            )
                                                            .on_hover_text(reason);
                                                        }
                                                    });
                                                },
                                            );

                                            let col_w = ui.available_width().max(80.0);
                                            ui.allocate_ui_with_layout(
                                                Vec2::new(col_w, thumb_box.y),
                                                Layout::top_down(Align::Max),
                                                |ui| {
                                                    ui.spacing_mut().item_spacing =
                                                        Vec2::new(6.0, 3.0);
                                                    let can_item = has_dir
                                                        && !running
                                                        && !op_block
                                                        && it.item.downloadable;
                                                    match &it.status {
                                                        DlStatus::Queued => {
                                                            ui.label(
                                                                RichText::new("排队中…")
                                                                    .color(color_weak())
                                                                    .size(fsz(12.0)),
                                                            );
                                                        }
                                                        DlStatus::Downloading { done, total } => {
                                                            let frac = if *total > 0 {
                                                                (*done as f32 / *total as f32)
                                                                    .clamp(0.0, 1.0)
                                                            } else {
                                                                0.0
                                                            };
                                                            ui.label(
                                                                RichText::new(format!(
                                                                    "下载中 {:.0}%",
                                                                    frac * 100.0
                                                                ))
                                                                .color(color_blue())
                                                                .size(fsz(12.0)),
                                                            );
                                                            ui.add(
                                                                egui::ProgressBar::new(frac)
                                                                    .desired_width(action_w)
                                                                    .desired_height(fsz(8.0))
                                                                    .animate(true),
                                                            );
                                                            ui.label(
                                                                RichText::new(format!(
                                                                    "{} / {}",
                                                                    util::human_size(*done),
                                                                    util::human_size(*total)
                                                                ))
                                                                .color(color_weak())
                                                                .size(fsz(11.0)),
                                                            );
                                                        }
                                                        DlStatus::Done(path) => {
                                                            ui.label(
                                                                RichText::new("已下载并安装")
                                                                    .color(color_ok())
                                                                    .size(fsz(12.0)),
                                                            )
                                                            .on_hover_text(path.clone());
                                                            if it.item.downloadable {
                                                                if ui
                                                                    .add_enabled(
                                                                        can_item,
                                                                        egui::Button::new("重新下载"),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    actions.push(
                                                                        DlAction::Download(vec![
                                                                            it.item.clone(),
                                                                        ]),
                                                                    );
                                                                }
                                                            }
                                                        }
                                                        DlStatus::Failed(e) => {
                                                            ui.add(
                                                                egui::Label::new(
                                                                    RichText::new(format!(
                                                                        "失败: {}",
                                                                        clip_chars(e, 32)
                                                                    ))
                                                                    .color(color_err())
                                                                    .size(fsz(11.5)),
                                                                )
                                                                .truncate(),
                                                            )
                                                            .on_hover_text(e.clone());
                                                            if it.item.downloadable {
                                                                if ui
                                                                    .add_enabled(
                                                                        can_item,
                                                                        egui::Button::new("重试"),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    actions.push(
                                                                        DlAction::Download(vec![
                                                                            it.item.clone(),
                                                                        ]),
                                                                    );
                                                                }
                                                            }
                                                        }
                                                        DlStatus::Idle => {
                                                            if it.item.downloadable {
                                                                let label =
                                                                    if it.item.is_installed() {
                                                                        "重新下载"
                                                                    } else {
                                                                        "下载并安装"
                                                                    };
                                                                if ui
                                                                    .add_enabled(
                                                                        can_item,
                                                                        egui::Button::new(label),
                                                                    )
                                                                    .on_hover_text(
                                                                        "下载到模组库并启用（覆盖同 ID 旧文件；需手动推送）",
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    actions.push(
                                                                        DlAction::Download(vec![
                                                                            it.item.clone(),
                                                                        ]),
                                                                    );
                                                                }
                                                            } else {
                                                                ui.label(
                                                                    RichText::new("不可下载")
                                                                        .color(color_weak())
                                                                        .size(fsz(12.0)),
                                                                );
                                                            }
                                                        }
                                                    }
                                                },
                                            );
                                        });
                                    });
                                    ui.add_space(2.0);
                                }
                            }
                            ui.add_space(4.0);
                        });
                }

                if !self.dl_groups.is_empty() {
                    ui.separator();
                    let (mut done_n, mut failed_n) = (0usize, 0usize);
                    let mut active_n = 0usize;
                    let mut queued_n = 0usize;
                    // Overall progress = sum of every item's own fraction (several can be in
                    // flight at once).
                    let mut frac_sum = 0.0f32;
                    for g in &self.dl_groups {
                        for it in &g.items {
                            match &it.status {
                                DlStatus::Done(_) => {
                                    done_n += 1;
                                    frac_sum += 1.0;
                                }
                                DlStatus::Failed(_) => {
                                    failed_n += 1;
                                    frac_sum += 1.0;
                                }
                                DlStatus::Downloading { done, total } => {
                                    active_n += 1;
                                    if *total > 0 {
                                        frac_sum += (*done as f32 / *total as f32).clamp(0.0, 1.0);
                                    }
                                }
                                DlStatus::Queued => queued_n += 1,
                                DlStatus::Idle => {}
                            }
                        }
                    }
                    if running {
                        let total_n = self.dl_total.max(1);
                        let overall = (frac_sum / total_n as f32).clamp(0.0, 1.0);
                        let text = if active_n > 0 {
                            format!(
                                "正在下载 {}/{} · 同时 {} 个 · 总进度 {:.0}%",
                                self.dl_finished.min(self.dl_total),
                                self.dl_total,
                                active_n,
                                overall * 100.0
                            )
                        } else {
                            format!(
                                "正在下载 {}/{} · 正在准备…",
                                self.dl_finished.min(self.dl_total),
                                self.dl_total
                            )
                        };
                        ui.add(
                            egui::ProgressBar::new(overall)
                                .desired_width(ui.available_width())
                                .desired_height(fsz(10.0)),
                        );
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new(text)
                                    .color(color_blue())
                                    .size(fsz(12.5)),
                            );
                        });
                        ui.add_space(1.0);
                    }
                    ui.horizontal(|ui| {
                        if running && ui.button("取消下载").clicked() {
                            actions.push(DlAction::Cancel);
                        }
                        if has_dir
                            && ui
                                .button("打开模组库文件夹")
                                .on_hover_text("在资源管理器中打开模组库目录")
                                .clicked()
                        {
                            actions.push(DlAction::OpenFolder);
                        }
                        if ui.button("关闭").clicked() {
                            do_close = true;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if running && (active_n > 0 || queued_n > 0) {
                                ui.label(
                                    RichText::new(format!(
                                        "同时进行 {} · 排队 {}",
                                        active_n, queued_n
                                    ))
                                    .color(color_weak())
                                    .size(fsz(12.0)),
                                );
                            } else if queued_n > 0 {
                                ui.label(
                                    RichText::new(format!("队列中 {}", queued_n))
                                        .color(color_weak())
                                        .size(fsz(12.0)),
                                );
                            } else if done_n > 0 || failed_n > 0 {
                                ui.label(
                                    RichText::new(format!("本次完成：成功 {}，失败 {}", done_n, failed_n))
                                        .color(if failed_n > 0 { color_warn() } else { color_ok() })
                                        .size(fsz(12.0)),
                                );
                            }
                        });
                    });
                }
                ui.add_space(2.0);
            });

        if !open || do_close {
            self.show_dl = false;
        }
        for act in actions {
            self.apply_dl_action(act);
        }
    }

    fn show_conflicts_window(&mut self, ctx: &egui::Context) {
        if !self.show_conflicts {
            return;
        }
        let mut open = true;
        let mut toggle: Option<(String, bool)> = None;
        let mut select: Option<String> = None;
        let mut open_rules = false;
        let mut open_ignore: Option<String> = None;
        let mut open_diff: Option<(String, Vec<String>)> = None;
        let mut ignore_rule: Option<String> = None;
        {
            let addons = &self.addons;
            let conflicts = &self.conflicts;
            let cfg = &self.cfg;
            let busy = self.is_busy();
            egui::Window::new("冲突检测")
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_width(700.0)
                .default_height(520.0)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    let enabled_n = addons.iter().filter(|a| a.enabled).count();
                    let is_ignored_addon = |key: &str| cfg.conflict_ignored_addons.contains(key);
                    let participating = addons
                        .iter()
                        .filter(|a| a.enabled && !a.files.is_empty() && !is_ignored_addon(&a.key))
                        .count();
                    let ignored_addons = addons
                        .iter()
                        .filter(|a| a.enabled && !a.files.is_empty() && is_ignored_addon(&a.key))
                        .count();
                    let total = conflicts.conflicts.len();
                    let total_files: usize = conflicts.conflicts.iter().map(|c| c.total_paths).sum();
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("已启用 {} 个 mod", enabled_n))
                                .color(color_text())
                                .size(fsz(13.0)),
                        );
                        ui.label(
                            RichText::new(format!("· 参与检测 {}", participating))
                                .color(color_weak())
                                .size(fsz(12.0)),
                        );
                        if ignored_addons > 0 {
                            ui.label(
                                RichText::new(format!("· 已忽略 {}", ignored_addons))
                                    .color(color_weak())
                                    .size(fsz(12.0)),
                            );
                        }
                        if total > 0 {
                            ui.label(
                                RichText::new(format!("· 发现 {} 组冲突（{} 个文件）", total, total_files))
                                    .color(color_warn())
                                    .size(fsz(13.0)),
                            );
                        } else {
                            ui.label(
                                RichText::new("· 未发现内容冲突")
                                    .color(color_ok())
                                    .size(fsz(13.0)),
                            );
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .button("忽略规则…")
                                .on_hover_text("编辑全局忽略规则（支持通配符），或到分组里按 mod 忽略")
                                .clicked()
                            {
                                open_rules = true;
                            }
                        });
                    });
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "只比较已启用 mod 的重叠文件（内容相同不算冲突）；addoninfo、预览图、sound.cache、vscripts 基础脚本等 {} 个公共文件忽略。风险：高=脚本/任务/配置，中=模型/粒子，低=材质/声音/界面。",
                                conflict::COMMON_IGNORED_FILES.len()
                            ))
                            .color(color_weak())
                            .size(fsz(11.5)),
                        )
                        .wrap(),
                    );
                    ui.separator();
                    if total == 0 {
                        ui.add_space(30.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new(if participating < 2 {
                                    "已启用且参与检测的 mod 少于 2 个，无需比较"
                                } else {
                                    "没有发现内容不同的重叠文件"
                                })
                                .color(color_weak()),
                            );
                            if conflicts.identical_total > 0 {
                                ui.label(
                                    RichText::new(format!(
                                        "另有 {} 个同名且内容相同的文件，不计入冲突",
                                        conflicts.identical_total
                                    ))
                                    .color(color_weak())
                                    .size(fsz(11.5)),
                                );
                            }
                        });
                        ui.add_space(30.0);
                    } else {
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .max_height((ui.available_height() - 8.0).max(120.0))
                            .show(ui, |ui| {
                                for (ci, c) in conflicts.conflicts.iter().enumerate() {
                                    let (sev_txt, sev_col) = match c.severity {
                                        3 => ("高风险", color_err()),
                                        2 => ("中风险", color_warn()),
                                        _ => ("低风险", color_weak()),
                                    };
                                    egui::Frame::group(ui.style())
                                        .inner_margin(egui::Margin::same(10.0))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal_wrapped(|ui| {
                                                ui.label(
                                                    RichText::new(sev_txt).color(sev_col).size(fsz(12.5)),
                                                );
                                                ui.label(
                                                    RichText::new(format!(
                                                        "· {} 个 mod 重叠 {} 个文件",
                                                        c.keys.len(),
                                                        c.total_paths
                                                    ))
                                                    .color(color_text())
                                                    .size(fsz(12.5)),
                                                );
                                                if c.identical_paths > 0 {
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "· 另有 {} 个同名同内容（不计）",
                                                            c.identical_paths
                                                        ))
                                                        .color(color_weak())
                                                        .size(fsz(11.5)),
                                                    );
                                                }
                                            });
                                            ui.add_space(2.0);
                                            for k in &c.keys {
                                                let (title, enabled_now) = match addons
                                                    .iter()
                                                    .find(|a| &a.key == k)
                                                {
                                                    Some(a) => (a.title.clone(), a.enabled),
                                                    None => (k.clone(), false),
                                                };
                                                ui.horizontal(|ui| {
                                                    let link = egui::Button::new(
                                                        RichText::new(clip_chars(title.trim(), 40))
                                                            .size(fsz(12.5)),
                                                    )
                                                    .frame(false);
                                                    if ui
                                                        .add(link)
                                                        .on_hover_text(format!("{}\n点击在列表中选中", k))
                                                        .clicked()
                                                    {
                                                        select = Some(k.clone());
                                                    }
                                                    ui.label(
                                                        RichText::new(format!("({})", k))
                                                            .color(color_weak())
                                                            .size(fsz(11.5)),
                                                    );
                                                    ui.with_layout(
                                                        Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            if enabled_now {
                                                                if ui
                                                                    .add_enabled(
                                                                        !busy,
                                                                        egui::Button::new("禁用")
                                                                            .small(),
                                                                    )
                                                                    .on_hover_text(
                                                                        "禁用该 mod，推送后游戏不再加载它，从而消除这组冲突",
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    toggle = Some((k.clone(), false));
                                                                }
                                                            } else {
                                                                ui.label(
                                                                    RichText::new("已禁用")
                                                                        .color(color_weak())
                                                                        .size(fsz(11.5)),
                                                                );
                                                            }
                                                            if ui
                                                                .add(egui::Button::new("忽略…").small())
                                                                .on_hover_text(
                                                                    "按 mod 忽略冲突检测：忽略此 mod 的全部检测，或只忽略它的指定文件",
                                                                )
                                                                .clicked()
                                                            {
                                                                open_ignore = Some(k.clone());
                                                            }
                                                        },
                                                    );
                                                });
                                            }
                                            ui.add_space(2.0);
                                            egui::CollapsingHeader::new(format!(
                                                "冲突文件 ({})",
                                                c.total_paths
                                            ))
                                            .id_salt((
                                                "conflict_paths",
                                                ci,
                                                c.keys.first().cloned().unwrap_or_default(),
                                            ))
                                            .default_open(ci == 0)
                                            .show(ui, |ui| {
                                                for p in &c.paths {
                                                    let (st_txt, st_col) = match p.status {
                                                        conflict::ContentStatus::Different => {
                                                            ("内容不同", color_warn())
                                                        }
                                                        conflict::ContentStatus::Identical => {
                                                            ("内容相同", color_weak())
                                                        }
                                                        conflict::ContentStatus::Unreadable => {
                                                            ("无法比较", color_weak())
                                                        }
                                                    };
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            RichText::new(st_txt)
                                                                .color(st_col)
                                                                .size(fsz(11.5)),
                                                        );
                                                        ui.with_layout(
                                                            Layout::right_to_left(Align::Center),
                                                            |ui| {
                                                                if ui
                                                                    .add(egui::Button::new("忽略").small())
                                                                    .on_hover_text(
                                                                        "把该路径加入全局忽略规则，不再参与冲突检测",
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    ignore_rule = Some(p.path.clone());
                                                                }
                                                                if c.keys.len() >= 2
                                                                    && textdiff::supports(&p.path)
                                                                {
                                                                    if ui
                                                                        .add(
                                                                            egui::Button::new("对比")
                                                                                .small(),
                                                                        )
                                                                        .on_hover_text(
                                                                            "并排对比两个 mod 中该文件的内容",
                                                                        )
                                                                        .clicked()
                                                                    {
                                                                        open_diff = Some((
                                                                            p.path.clone(),
                                                                            c.keys.clone(),
                                                                        ));
                                                                    }
                                                                }
                                                                ui.add(
                                                                    egui::Label::new(
                                                                        RichText::new(&p.path)
                                                                            .monospace()
                                                                            .size(fsz(11.0))
                                                                            .color(color_weak()),
                                                                    )
                                                                    .truncate(),
                                                                );
                                                            },
                                                        );
                                                    });
                                                }
                                                if c.total_paths > c.paths.len() {
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "… 还有 {} 个冲突文件未列出",
                                                            c.total_paths - c.paths.len()
                                                        ))
                                                        .color(color_weak())
                                                        .size(fsz(11.5)),
                                                    );
                                                }
                                                if c.identical_paths > 0 {
                                                    egui::CollapsingHeader::new(format!(
                                                        "同名且内容相同 ({})",
                                                        c.identical_paths
                                                    ))
                                                    .id_salt((
                                                        "conflict_same",
                                                        ci,
                                                        c.keys.first().cloned().unwrap_or_default(),
                                                    ))
                                                    .show(ui, |ui| {
                                                        for p in &c.identical {
                                                            ui.label(
                                                                RichText::new(p)
                                                                    .monospace()
                                                                    .size(fsz(11.0))
                                                                    .color(color_weak()),
                                                            );
                                                        }
                                                        if c.identical_paths > c.identical.len() {
                                                            ui.label(
                                                                RichText::new(format!(
                                                                    "… 还有 {} 个未列出",
                                                                    c.identical_paths
                                                                        - c.identical.len()
                                                                ))
                                                                .color(color_weak())
                                                                .size(fsz(11.5)),
                                                            );
                                                        }
                                                    });
                                                }
                                            });
                                        });
                                    ui.add_space(4.0);
                                }
                            });
                    }
                });
        }
        self.show_conflicts = open;
        if let Some((k, en)) = toggle {
            if let Some(idx) = self.addons.iter().position(|a| a.key == k) {
                self.toggle_addon(idx, en);
            }
        }
        if let Some(k) = select {
            self.selected = Some(k);
            self.detail_collapsed = false;
        }
        if open_rules {
            self.open_conflict_rules_editor();
        }
        if let Some(k) = open_ignore {
            self.conflict_ignore_key = Some(k);
        }
        if let Some((file, keys)) = open_diff {
            self.conflict_diff = Some(DiffState {
                file,
                keys,
                left: 0,
                right: 1,
                pair: (usize::MAX, usize::MAX),
                left_error: None,
                right_error: None,
                rows: Vec::new(),
                diff_rows: 0,
            });
        }
        if let Some(p) = ignore_rule {
            self.add_global_ignore_rule(&p);
        }
    }

    fn open_conflict_rules_editor(&mut self) {
        self.conflict_rules_buf = self.cfg.conflict_ignore_rules.join("\n");
        self.show_conflict_rules = true;
    }

    fn save_conflict_rules(&mut self, buf: &str) {
        let normalized = conflict::normalize_rules(buf.lines());
        let count = normalized.len();
        self.cfg.conflict_ignore_rules = normalized;
        self.save_settings();
        self.conflicts_dirty = true;
        self.toast(format!("已保存 {} 条忽略规则", count), color_ok());
    }

    fn add_global_ignore_rule(&mut self, path: &str) {
        let mut rules = self.cfg.conflict_ignore_rules.clone();
        rules.push(path.to_string());
        self.cfg.conflict_ignore_rules = conflict::normalize_rules(rules);
        self.save_settings();
        self.conflicts_dirty = true;
        self.toast(format!("已忽略 {}（全局规则）", clip_chars(path, 42)), color_ok());
    }

    fn set_conflict_ignored_addon(&mut self, key: &str, ignored: bool) {
        if ignored {
            self.cfg.conflict_ignored_addons.insert(key.to_string());
        } else {
            self.cfg.conflict_ignored_addons.remove(key);
        }
        self.save_settings();
        self.conflicts_dirty = true;
    }

    fn set_conflict_ignored_file(&mut self, key: &str, path: &str, ignored: bool) {
        let target = conflict::path_text(path).to_ascii_lowercase();
        if target.is_empty() {
            return;
        }
        let entry = self.cfg.conflict_ignored_files.entry(key.to_string()).or_default();
        if ignored {
            if !entry
                .iter()
                .any(|p| conflict::path_text(p).eq_ignore_ascii_case(&target))
            {
                entry.push(target);
            }
        } else {
            entry.retain(|p| !conflict::path_text(p).eq_ignore_ascii_case(&target));
        }
        entry.sort();
        entry.dedup();
        if entry.is_empty() {
            self.cfg.conflict_ignored_files.remove(key);
        }
        self.save_settings();
        self.conflicts_dirty = true;
    }

    fn show_conflict_rules_window(&mut self, ctx: &egui::Context) {
        if !self.show_conflict_rules {
            return;
        }
        let mut open = true;
        let mut do_save = false;
        let mut do_cancel = false;
        let mut open_dir = false;
        {
            let rules_dir = config::conflict_rules_dir();
            egui::Window::new("冲突检测 · 忽略规则")
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_width(580.0)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new("每行一条规则，匹配 VPK 内部路径（不区分大小写）：")
                            .color(color_text())
                            .size(fsz(12.0)),
                    );
                    ui.label(
                        RichText::new("· * 任意字符（可跨目录）；? 单个非 / 字符；**/ 零或多层目录")
                            .color(color_weak())
                            .size(fsz(11.5)),
                    );
                    ui.label(
                        RichText::new("· / 结尾匹配整个目录（如 scripts/talker/）；# 开头为注释")
                            .color(color_weak())
                            .size(fsz(11.5)),
                    );
                    ui.label(
                        RichText::new("· 例：*.bik、materials/hud.vtf、models/**/a?.mdl")
                            .color(color_weak())
                            .size(fsz(11.5)),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::TextEdit::multiline(&mut self.conflict_rules_buf)
                            .desired_width(f32::INFINITY)
                            .desired_rows(10)
                            .hint_text("每行一条忽略规则…"),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "内置始终忽略：{}",
                                conflict::COMMON_IGNORED_FILES.join("、")
                            ))
                            .color(color_weak())
                            .size(fsz(11.0)),
                        )
                        .wrap(),
                    );
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "规则文件目录：{}（该目录下的 *.txt，readme.txt 除外，每行一条，会自动合并生效）",
                                rules_dir.display()
                            ))
                            .color(color_weak())
                            .size(fsz(11.0)),
                        )
                        .wrap(),
                    );
                    ui.label(
                        RichText::new("要按单个 mod 忽略，请到冲突分组里点该 mod 的「忽略…」。")
                            .color(color_weak())
                            .size(fsz(11.0)),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("保存并重新检测").clicked() {
                            do_save = true;
                        }
                        if ui.button("取消").clicked() {
                            do_cancel = true;
                        }
                        if ui.button("打开规则目录").clicked() {
                            open_dir = true;
                        }
                    });
                });
        }
        if !open || do_cancel {
            self.show_conflict_rules = false;
        }
        if do_save {
            let buf = self.conflict_rules_buf.clone();
            self.save_conflict_rules(&buf);
            self.show_conflict_rules = false;
        }
        if open_dir {
            let dir = config::conflict_rules_dir();
            let _ = std::fs::create_dir_all(&dir);
            util::open_folder(&dir, None);
        }
    }

    fn show_conflict_ignore_window(&mut self, ctx: &egui::Context) {
        let Some(key) = self.conflict_ignore_key.clone() else {
            return;
        };
        let title = self
            .addons
            .iter()
            .find(|a| a.key == key)
            .map(|a| clip_chars(a.title.trim(), 32))
            .unwrap_or_else(|| key.clone());
        let ignored_addon = self.cfg.conflict_ignored_addons.contains(&key);
        // Paths this addon currently conflicts on, plus files already ignored for it (so the
        // ignore can be undone while the path is hidden from the conflict index).
        let mut paths: Vec<String> = Vec::new();
        for c in &self.conflicts.conflicts {
            if c.keys.iter().any(|k| k == &key) {
                for p in &c.paths {
                    if !paths.contains(&p.path) {
                        paths.push(p.path.clone());
                    }
                }
            }
        }
        let ignored_set: HashSet<String> = self
            .cfg
            .conflict_ignored_files
            .get(&key)
            .map(|v| {
                v.iter()
                    .map(|p| conflict::path_text(p).to_ascii_lowercase())
                    .filter(|p| !p.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        for p in &ignored_set {
            if !paths.contains(p) {
                paths.push(p.clone());
            }
        }
        paths.sort();
        let mut open = true;
        let mut toggle_addon: Option<bool> = None;
        let mut toggle_file: Option<(String, bool)> = None;
        egui::Window::new(format!("冲突检测忽略 — {}", title))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(500.0)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let mut cur = ignored_addon;
                if ui
                    .checkbox(&mut cur, RichText::new("忽略此 mod 的全部冲突检测").size(fsz(12.5)))
                    .changed()
                {
                    toggle_addon = Some(cur);
                }
                ui.label(
                    RichText::new(format!("文件名：{}", key))
                        .color(color_weak())
                        .size(fsz(11.5)),
                );
                ui.separator();
                if ignored_addon {
                    ui.label(RichText::new("该 mod 已不参与冲突检测。").color(color_weak()));
                } else if paths.is_empty() {
                    ui.label(RichText::new("该 mod 当前没有与其他 mod 重叠的文件。").color(color_weak()));
                } else {
                    ui.label(
                        RichText::new("仅忽略该 mod 的以下文件（其他 mod 间仍会检测）：")
                            .color(color_weak())
                            .size(fsz(11.5)),
                    );
                    ui.add_space(2.0);
                    egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                        for p in &paths {
                            let mut on = ignored_set.contains(p);
                            if ui
                                .checkbox(&mut on, RichText::new(p).monospace().size(fsz(11.0)))
                                .changed()
                            {
                                toggle_file = Some((p.clone(), on));
                            }
                        }
                    });
                }
            });
        if !open {
            self.conflict_ignore_key = None;
        }
        if let Some(v) = toggle_addon {
            self.set_conflict_ignored_addon(&key, v);
        }
        if let Some((p, v)) = toggle_file {
            self.set_conflict_ignored_file(&key, &p, v);
        }
    }

    /// Load both sides and compute the diff rows for `st`'s current `(left, right)` pair.
    fn compute_diff(&self, st: &mut DiffState) {
        let (left_res, right_res) = {
            let load = |i: usize| -> Result<Vec<String>, String> {
                let Some(k) = st.keys.get(i) else {
                    return Err("没有可对比的 mod".to_string());
                };
                let Some(a) = self.addons.iter().find(|a| &a.key == k) else {
                    return Err(format!("找不到 mod: {}", k));
                };
                textdiff::read_lines(&a.path, &st.file).map_err(|e| e.message())
            };
            (load(st.left), load(st.right))
        };
        st.left_error = left_res.as_ref().err().cloned();
        st.right_error = right_res.as_ref().err().cloned();
        st.rows = match (&left_res, &right_res) {
            (Ok(l), Ok(r)) => textdiff::diff_lines(l, r),
            _ => Vec::new(),
        };
        st.diff_rows = textdiff::count_diff_rows(&st.rows);
        st.pair = (st.left, st.right);
    }

    fn show_diff_window(&mut self, ctx: &egui::Context) {
        let Some(mut st) = self.conflict_diff.take() else {
            return;
        };
        if st.pair != (st.left, st.right) {
            self.compute_diff(&mut st);
        }
        let names: Vec<String> = st
            .keys
            .iter()
            .map(|k| {
                self.addons
                    .iter()
                    .find(|a| &a.key == k)
                    .map(|a| format!("{} ({})", clip_chars(a.title.trim(), 22), k))
                    .unwrap_or_else(|| k.clone())
            })
            .collect();
        let mut open = true;
        let mut pair_changed = false;
        let title = format!("内容对比 — {}", clip_chars(&st.file, 44));
        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(920.0)
            .default_height(560.0)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(&st.file)
                        .monospace()
                        .color(color_weak())
                        .size(fsz(11.0)),
                );
                ui.horizontal(|ui| {
                    ui.label(RichText::new("左").color(color_weak()).size(fsz(11.5)));
                    egui::ComboBox::from_id_salt("diff_left")
                        .width(260.0)
                        .selected_text(names.get(st.left).cloned().unwrap_or_default())
                        .show_ui(ui, |ui| {
                            for (i, name) in names.iter().enumerate() {
                                if ui
                                    .selectable_value(&mut st.left, i, name.clone())
                                    .changed()
                                {
                                    pair_changed = true;
                                }
                            }
                        });
                    ui.label(RichText::new("右").color(color_weak()).size(fsz(11.5)));
                    egui::ComboBox::from_id_salt("diff_right")
                        .width(260.0)
                        .selected_text(names.get(st.right).cloned().unwrap_or_default())
                        .show_ui(ui, |ui| {
                            for (i, name) in names.iter().enumerate() {
                                if ui
                                    .selectable_value(&mut st.right, i, name.clone())
                                    .changed()
                                {
                                    pair_changed = true;
                                }
                            }
                        });
                    let both_ok = st.left_error.is_none() && st.right_error.is_none();
                    let (txt, col) = if !both_ok {
                        ("无法读取文本内容".to_string(), color_err())
                    } else if st.left == st.right {
                        (format!("同一 mod，共 {} 行", st.rows.len()), color_weak())
                    } else if st.diff_rows == 0 {
                        (format!("两份内容完全一致（共 {} 行）", st.rows.len()), color_ok())
                    } else {
                        (
                            format!("共 {} 行，{} 行不同", st.rows.len(), st.diff_rows),
                            color_warn(),
                        )
                    };
                    ui.label(RichText::new(txt).color(col).size(fsz(12.0)));
                });
                if let Some(e) = &st.left_error {
                    ui.label(
                        RichText::new(format!("左侧：{}", e))
                            .color(color_err())
                            .size(fsz(11.5)),
                    );
                }
                if let Some(e) = &st.right_error {
                    ui.label(
                        RichText::new(format!("右侧：{}", e))
                            .color(color_err())
                            .size(fsz(11.5)),
                    );
                }
                ui.separator();
                let row_h = fsz(15.5).max(15.0);
                if st.rows.is_empty() {
                    ui.label(RichText::new("没有可显示的行").color(color_weak()));
                    return;
                }
                let total_w = ui.available_width();
                let gap = 12.0;
                let half = ((total_w - gap) / 2.0).max(80.0);
                let no_w = fsz(34.0);
                let text_w = (half - no_w).max(20.0);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show_rows(ui, row_h, st.rows.len(), |ui, range| {
                        for i in range {
                            let r = &st.rows[i];
                            let (lcol, rcol) = match r.kind {
                                textdiff::DiffKind::Same => (color_weak(), color_weak()),
                                textdiff::DiffKind::Changed => (color_warn(), color_warn()),
                                textdiff::DiffKind::Removed => (color_err(), color_weak()),
                                textdiff::DiffKind::Added => (color_weak(), color_ok()),
                            };
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [no_w, row_h],
                                    egui::Label::new(
                                        RichText::new(
                                            r.left_no.map(|n| n.to_string()).unwrap_or_default(),
                                        )
                                        .monospace()
                                        .size(fsz(11.0))
                                        .color(color_weak()),
                                    ),
                                );
                                ui.allocate_ui_with_layout(
                                    Vec2::new(text_w, row_h),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&r.left)
                                                    .monospace()
                                                    .size(fsz(11.0))
                                                    .color(lcol),
                                            )
                                            .truncate(),
                                        );
                                    },
                                );
                                ui.add_space(gap);
                                ui.add_sized(
                                    [no_w, row_h],
                                    egui::Label::new(
                                        RichText::new(
                                            r.right_no.map(|n| n.to_string()).unwrap_or_default(),
                                        )
                                        .monospace()
                                        .size(fsz(11.0))
                                        .color(color_weak()),
                                    ),
                                );
                                ui.allocate_ui_with_layout(
                                    Vec2::new(text_w, row_h),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&r.right)
                                                    .monospace()
                                                    .size(fsz(11.0))
                                                    .color(rcol),
                                            )
                                            .truncate(),
                                        );
                                    },
                                );
                            });
                        }
                    });
            });
        if pair_changed {
            self.compute_diff(&mut st);
        }
        if open {
            self.conflict_diff = Some(st);
        }
    }

    /// First launch: ask where the mod library should live instead of silently using
    /// `<Documents>\L4D2-Mods`.
    fn first_run_modal(&mut self, ctx: &egui::Context) {
        if !self.first_run {
            return;
        }
        let default_dir = config::default_library_dir();
        let detected_game = self.game_dir.clone();
        let mut use_default = false;
        let mut pick_other = false;
        egui::Window::new("初次使用 · 设置模组库")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(480.0);
                ui.set_max_width(520.0);
                ui.label(
                    RichText::new("欢迎使用 VPKeeper")
                        .size(fsz(15.0))
                        .color(color_text()),
                );
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "VPKeeper 会把导入或下载的 mod 统一存放在「模组库」文件夹，再按需推送到游戏 addons。请先选择模组库的保存位置：",
                        )
                        .size(fsz(12.5)),
                    )
                    .wrap(),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new("推荐位置（改位置或放其他磁盘时选下面的「选择其他文件夹…」）")
                        .color(color_weak())
                        .size(fsz(12.0)),
                );
                ui.label(
                    RichText::new(default_dir.display().to_string())
                        .monospace()
                        .size(fsz(12.5)),
                );
                ui.add_space(4.0);
                match &detected_game {
                    Some(g) => {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("已自动检测到游戏 addons：{}", g.display()))
                                    .color(color_weak())
                                    .size(fsz(12.0)),
                            )
                            .wrap(),
                        );
                    }
                    None => {
                        ui.add(
                            egui::Label::new(
                                RichText::new("未自动检测到游戏 addons 目录，可稍后在设置里手动指定。")
                                    .color(color_warn())
                                    .size(fsz(12.0)),
                            )
                            .wrap(),
                        );
                    }
                }
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new("之后可随时在右上角「选择模组库…」更改位置，并选择是否迁移已有文件。")
                            .color(color_weak())
                            .size(fsz(12.0)),
                    )
                    .wrap(),
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.add(primary_button("使用默认位置")).clicked() {
                        use_default = true;
                    }
                    if ui.button("选择其他文件夹…").clicked() {
                        pick_other = true;
                    }
                });
            });
        if use_default {
            let d = config::default_library_dir();
            if self.ensure_library_target(&d) {
                self.first_run = false;
                self.switch_library_dir(d, false);
                self.toast("模组库已设为默认位置", color_ok());
            }
        }
        if pick_other {
            if let Some(folder) = rfd::FileDialog::new()
                .set_title("选择模组库文件夹（存放 VPK，不要选游戏的 addons）")
                .pick_folder()
            {
                self.library_folder_chosen(folder);
            }
        }
    }

    /// Asked after picking a new library folder while the current one still holds files.
    fn library_migrate_modal(&mut self, ctx: &egui::Context) {
        let Some(p) = self.pending_library.clone() else { return };
        let mut choice: Option<u8> = None; // 1 = migrate, 2 = switch only, 0 = cancel
        egui::Window::new("迁移模组库？")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(450.0);
                ui.set_max_width(520.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "当前模组库有 {} 个 mod（共 {} 个文件，约 {}）：",
                            p.source.vpks,
                            p.source.files,
                            util::human_size(p.source.bytes)
                        ))
                        .size(fsz(13.5))
                        .color(color_text()),
                    )
                    .wrap(),
                );
                ui.label(
                    RichText::new(p.from.display().to_string())
                        .monospace()
                        .color(color_weak())
                        .size(fsz(12.0)),
                );
                ui.add_space(6.0);
                ui.label(RichText::new("选中的新位置：").size(fsz(12.5)));
                ui.label(
                    RichText::new(p.to.display().to_string())
                        .monospace()
                        .color(color_weak())
                        .size(fsz(12.0)),
                );
                if p.target.files > 0 {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "新位置已有 {} 个文件（{} 个 mod），同名文件会保留新位置的文件，其余照常迁移。",
                                p.target.files, p.target.vpks
                            ))
                            .color(color_warn())
                            .size(fsz(12.0)),
                        )
                        .wrap(),
                    );
                }
                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "是否把这些文件迁移到新位置？迁移后游戏 addons 中的链接会重新指向新位置；仅切换则旧目录文件保持不动。",
                        )
                        .color(color_weak())
                        .size(fsz(12.0)),
                    )
                    .wrap(),
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.add(primary_button("迁移到新位置")).clicked() {
                        choice = Some(1);
                    }
                    if ui.button("仅切换，不迁移").clicked() {
                        choice = Some(2);
                    }
                    if ui.button("取消").clicked() {
                        choice = Some(0);
                    }
                });
            });
        match choice {
            Some(1) => {
                self.pending_library = None;
                self.start_library_move(p.from, p.to);
            }
            Some(2) => {
                self.pending_library = None;
                self.switch_library_dir(p.to, false);
                self.toast("已切换模组库（旧目录文件未迁移）", color_ok());
            }
            Some(_) => {
                self.pending_library = None;
            }
            None => {}
        }
    }

    fn delete_modal(&mut self, ctx: &egui::Context) {
        let Some(key) = self.confirm_delete.clone() else { return };
        let title = self
            .addons
            .iter()
            .find(|a| a.key == key)
            .map(|a| a.title.clone())
            .unwrap_or_else(|| key.clone());
        let mut close = false;
        let mut confirm = false;
        egui::Window::new("确认删除")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(360.0);
                ui.add(
                    egui::Label::new(RichText::new(format!("将把「{}」移到 Windows 系统回收站：", title)).size(fsz(13.5)))
                        .wrap(),
                );
                ui.add_space(6.0);
                ui.label("对应的 .vpk、.meta、预览图会一起移到系统回收站，之后可从回收站还原。");
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        close = true;
                    }
                    if ui.add(danger_button("移到回收站")).clicked() {
                        confirm = true;
                    }
                });
            });
        if confirm {
            self.confirm_delete = None;
            if let Some(dir) = self.dir.clone() {
                if let Some(idx) = self.addons.iter().position(|a| a.key == key) {
                    let addon = self.addons[idx].clone();
                    match model::move_to_trash(&dir, &addon) {
                        Ok(()) => {
                            self.addons.remove(idx);
                            if self.selected.as_deref() == Some(key.as_str()) {
                                self.selected = None;
                            }
                            self.lib_state.addons.remove(&key);
                            let _ = library::save(&dir, &self.lib_state);
                            self.conflicts_dirty = true;
                            self.push_state_dirty = true;
                            self.request_push();
                            self.status = format!("已移到系统回收站: {}", addon.title);
                            self.toast("已移到 Windows 系统回收站（可从回收站还原）", color_ok());
                        }
                        Err(e) => {
                            self.alert = Some(("删除失败".to_string(), e));
                        }
                    }
                }
            }
        } else if close {
            self.confirm_delete = None;
        }
    }

    fn unpush_modal(&mut self, ctx: &egui::Context) {
        if !self.confirm_unpush {
            return;
        }
        let Some(game) = self.game_dir.clone() else {
            self.confirm_unpush = false;
            return;
        };
        let pushed_n = library::list_managed(&game).len();
        let unmanaged = library::count_unmanaged_vpk(&game);
        let mut close = false;
        let mut confirm = false;
        egui::Window::new("确认移除推送")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(390.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "将从游戏 addons 删除本工具推送的 {} 个链接/文件，并清理 addonlist.txt 中的对应条目：",
                            pushed_n
                        ))
                        .size(fsz(13.5)),
                    )
                    .wrap(),
                );
                ui.label(
                    RichText::new("addons/l4d2mm_link_*.vpk")
                        .monospace()
                        .color(color_weak())
                        .size(fsz(12.0)),
                );
                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "原有的 {} 个 VPK 与其他 addonlist.txt 条目保持不动，模组库文件不受影响。",
                            unmanaged
                        ))
                        .size(fsz(12.5)),
                    )
                    .wrap(),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new("移除后会暂停自动推送；点「推送到游戏」或重新勾选自动推送可恢复。")
                            .color(color_warn())
                            .size(fsz(12.5)),
                    )
                    .wrap(),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        close = true;
                    }
                    if ui.add(danger_button("移除推送")).clicked() {
                        confirm = true;
                    }
                });
            });
        if confirm {
            self.confirm_unpush = false;
            self.unpush_now();
        } else if close {
            self.confirm_unpush = false;
        }
    }

    fn show_alert(&mut self, ctx: &egui::Context) {
        let Some((title, msg)) = self.alert.clone() else { return };
        let mut close = false;
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_max_width(460.0);
                ui.add(egui::Label::new(RichText::new(msg).size(fsz(13.0))).wrap());
                ui.add_space(8.0);
                ui.vertical_centered(|ui| {
                    if ui.button("确定").clicked() {
                        close = true;
                    }
                });
            });
        if close {
            self.alert = None;
        }
    }

    fn show_update_dialog(&mut self, ctx: &egui::Context) {
        if !self.upd_dialog {
            return;
        }
        let Some(Ok(outcome)) = self.upd_result.clone() else {
            self.upd_dialog = false;
            return;
        };
        if !outcome.newer {
            self.upd_dialog = false;
            return;
        }
        let manifest = outcome.manifest.clone();
        let current = outcome.current.clone();
        let url = manifest.url.trim().to_string();
        let mut open = true;
        let mut close = false;
        let mut open_link = false;
        let mut copy_link = false;
        egui::Window::new("软件更新")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(380.0);
                ui.set_max_width(420.0);
                ui.add_space(2.0);
                ui.label(
                    RichText::new(format!("发现新版本 v{}", manifest.version.trim()))
                        .size(fsz(15.0))
                        .color(color_text()),
                );
                ui.label(
                    RichText::new(format!(
                        "当前版本 v{}  →  最新版本 v{}",
                        current,
                        manifest.version.trim()
                    ))
                    .color(color_weak())
                    .size(fsz(12.0)),
                );
                if !manifest.notes.trim().is_empty() {
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical()
                        .id_salt("upd_notes_scroll")
                        .max_height(180.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(manifest.notes.trim()).size(fsz(12.0)),
                                )
                                .wrap(),
                            );
                        });
                }
                ui.add_space(8.0);
                if let Some(err) = &self.upd_open_error {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("打开下载链接失败: {}", err))
                                .color(color_err())
                                .size(fsz(12.0)),
                        )
                        .wrap(),
                    );
                } else {
                    ui.add(
                        egui::Label::new(
                            RichText::new("点击「打开下载链接」在浏览器中下载新版本，下载后覆盖原来的 VPKeeper.exe 即可完成更新。")
                                .color(color_weak())
                                .size(fsz(12.0)),
                        )
                        .wrap(),
                    );
                }
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(&url)
                            .monospace()
                            .size(fsz(11.0))
                            .color(color_weak()),
                    )
                    .wrap(),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.add(primary_button("打开下载链接")).clicked() {
                        open_link = true;
                    }
                    if ui.button("复制链接").clicked() {
                        copy_link = true;
                    }
                    if ui.button("稍后").clicked() {
                        close = true;
                    }
                });
            });
        if open_link {
            self.open_update_url(&url);
        }
        if copy_link {
            ctx.copy_text(url.clone());
            self.toast("下载链接已复制".to_string(), color_ok());
        }
        if close || !open {
            self.upd_dialog = false;
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Following the OS: egui swaps dark/light styles on its own, keep our palette helpers
        // (which read LIGHT_THEME) in step before drawing anything.
        let light_now = ctx.theme() == egui::Theme::Light;
        if light_now != light_theme() {
            LIGHT_THEME.store(light_now, Ordering::Relaxed);
            ctx.request_repaint();
        }
        sync_control_height(ctx);
        self.handle_shortcuts(ctx);
        self.handle_dropped_files(ctx);
        self.drain_messages();
        if !self.upd_auto_started {
            self.upd_auto_started = true;
            if self.cfg.auto_check_update() {
                self.spawn_app_update_check(false);
            }
        }
        if self.conflicts_dirty && self.op.is_none() {
            self.refresh_conflicts();
        }
        if self.push_state_dirty && self.op.is_none() {
            self.refresh_push_state();
        }
        if self.auto_push_pending && self.op.is_none() && !self.dl_running && !self.dl_parsing {
            self.auto_push_pending = false;
            if self.cfg.auto_push()
                && !self.lib_state.push_paused
                && self.game_dir.is_some()
                && self.dir.is_some()
                && !self.push_synced
            {
                self.start_push();
            }
        }
        if self.textures.len() > 1200 {
            self.textures.clear();
        }
        self.draw_top(ctx);
        self.draw_status_bar(ctx);
        if !self.detail_collapsed {
            self.draw_detail_panel(ctx);
        }
        self.draw_list_panel(ctx);
        self.draw_settings(ctx);
        self.draw_download(ctx);
        self.show_conflicts_window(ctx);
        self.show_conflict_rules_window(ctx);
        self.show_conflict_ignore_window(ctx);
        self.show_diff_window(ctx);
        self.delete_modal(ctx);
        self.unpush_modal(ctx);
        self.library_migrate_modal(ctx);
        self.first_run_modal(ctx);
        self.show_alert(ctx);
        self.show_update_dialog(ctx);
        self.show_toast(ctx);
        self.show_drop_overlay(ctx);
        if self.op.is_some()
            || self.dl_parsing
            || self.dl_running
            || self.dl_thumbs_pending > 0
            || self.ip_testing
            || self.upd_checking
            || self.toast.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

/// Shared right-click menu for a mod row / card.
fn addon_context_menu(
    resp: &egui::Response,
    a: &Addon,
    enabled_now: bool,
    busy: bool,
    idx: usize,
    pending: &mut Option<(usize, RowAction)>,
) {
    resp.context_menu(|ui| {
        ui.set_min_width(168.0);
        if ui
            .add_enabled(
                !busy,
                egui::Button::new(if enabled_now { "禁用" } else { "启用" }),
            )
            .clicked()
        {
            *pending = Some((idx, RowAction::Toggle(!enabled_now)));
            ui.close_menu();
        }
        if ui.button("打开所在文件夹").clicked() {
            *pending = Some((idx, RowAction::OpenFolder));
            ui.close_menu();
        }
        if let Some(id) = &a.workshop_id {
            if ui.button("打开工坊页面").clicked() {
                *pending = Some((idx, RowAction::OpenWorkshop(id.clone())));
                ui.close_menu();
            }
            if ui.button("复制工坊 ID").clicked() {
                *pending = Some((idx, RowAction::CopyText(id.clone())));
                ui.close_menu();
            }
        }
        ui.menu_button("分类", |ui| {
            ui.set_min_width(150.0);
            if ui
                .selectable_label(
                    !a.category.manual,
                    format!("自动检测（{}）", a.category.inferred.label()),
                )
                .clicked()
            {
                *pending = Some((idx, RowAction::SetCategory(None)));
                ui.close_menu();
            }
            ui.separator();
            for c in Category::ALL {
                if ui
                    .selectable_label(a.category.manual && a.category.effective == c, c.label())
                    .clicked()
                {
                    *pending = Some((idx, RowAction::SetCategory(Some(c))));
                    ui.close_menu();
                }
            }
        });
        ui.separator();
        if ui
            .add_enabled(
                !busy,
                egui::Button::new(RichText::new("删除…").color(color_err())),
            )
            .clicked()
        {
            *pending = Some((idx, RowAction::Delete));
            ui.close_menu();
        }
    });
}

/// Third line of a row / card: parse error, download progress, or status bits.
fn status_line(
    a: &Addon,
    enabled_now: bool,
    progress: Option<(u64, u64)>,
    weak: Color32,
    conflict_sev: Option<u8>,
) -> (String, Color32) {
    if let Some(err) = &a.error {
        return (format!("VPK 解析失败: {}", err), color_err());
    }
    if let Some((done, total)) = progress {
        let pct = if total > 0 { done as f32 * 100.0 / total as f32 } else { 0.0 };
        return (
            format!(
                "下载中 {:.0}%  ({} / {})",
                pct,
                util::human_size(done),
                util::human_size(total)
            ),
            color_blue(),
        );
    }
    let mut bits: Vec<String> = Vec::new();
    if !enabled_now {
        bits.push("已禁用".to_string());
    }
    bits.push(a.category.effective.label().to_string());
    let mut col = weak;
    if enabled_now {
        if let Some(sev) = conflict_sev {
            bits.push("有冲突".to_string());
            col = if sev >= 2 { color_err() } else { color_warn() };
        }
    }
    if let Some((txt, c)) = update_badge(a) {
        bits.push(txt);
        col = c;
    }
    (bits.join("  ·  "), col)
}

const GRID_GAP: f32 = 10.0;
const GRID_PAD: f32 = 6.0;

/// Number of cards per grid row for the available panel width.
fn grid_cols(avail_w: f32) -> usize {
    let min_card = 168.0 * font_scale().clamp(1.0, 1.5);
    let cols = ((avail_w + GRID_GAP) / (min_card + GRID_GAP)).floor();
    cols.clamp(1.0, 8.0) as usize
}

/// Compact corner badge for a grid card (short text only).
fn grid_badge(a: &Addon, progress: Option<(u64, u64)>, conflict_sev: Option<u8>) -> Option<(String, Color32)> {
    if let Some((done, total)) = progress {
        let pct = if total > 0 { done as f32 * 100.0 / total as f32 } else { 0.0 };
        return Some((format!("下载 {:.0}%", pct), color_blue()));
    }
    if a.error.is_some() {
        return Some(("VPK 解析失败".to_string(), color_err()));
    }
    match &a.update {
        UpdateState::Available(_) => return Some(("有更新".to_string(), color_warn())),
        UpdateState::Unavailable => return Some(("工坊不可用".to_string(), color_err())),
        UpdateState::Error(_) => return Some(("检查失败".to_string(), color_err())),
        _ => {}
    }
    if a.enabled {
        if let Some(sev) = conflict_sev {
            return Some(("有冲突".to_string(), if sev >= 2 { color_err() } else { color_warn() }));
        }
    }
    None
}

/// Checkbox with push awareness.
///
/// * Default theme: stock egui checkbox (thin outlined box + tick), frame untouched —
///   only the tick turns green when the mod is pushed to the game.
/// * Styled themes: solid badge (green = pushed, accent = enabled but not pushed yet,
///   green outline = disabled while its old link is still in the game folder). Rounded
///   square for the colour presets, full circle for Material 3.
///
/// `solid_side` lets the card view force the badge size; the list view passes `None`.
fn push_checkbox(
    ui: &mut egui::Ui,
    enabled: bool,
    pushed: bool,
    interactive: bool,
    solid_side: Option<f32>,
) -> Option<bool> {
    let solid = styled_theme();
    let side = if solid {
        solid_side.unwrap_or_else(|| (20.0 * font_scale().clamp(1.0, 1.35)).round())
    } else {
        let s = ui.spacing();
        s.icon_width.max(s.interact_size.y)
    };
    let sense = if interactive {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(side), sense);
    let hovered = interactive && resp.hovered();
    let resp = if interactive {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    let tip = match (enabled, pushed) {
        (true, true) => "已启用 · 已推送到游戏（绿色勾）\n点击禁用",
        (true, false) => "已启用 · 尚未推送\n点「推送到游戏」后才会在游戏生效 · 点击禁用",
        (false, true) => "已禁用 · 游戏 addons 里仍留有旧链接\n推送后才会移除 · 点击启用",
        (false, false) => "已禁用 · 未推送\n点击启用",
    };
    let resp = resp.on_hover_text(tip);

    if ui.is_rect_visible(rect) {
        if solid {
            let painter = ui.painter();
            let box_rect = rect.shrink((side * 0.10).max(1.5));
            // Material 3: circular badge; the other styled presets keep the rounded square.
            let rad = if style_kind() == StyleKind::Material {
                box_rect.width() * 0.5
            } else {
                (side * 0.18).clamp(3.0, 6.0)
            };
            if enabled {
                let fill = if pushed { color_ok() } else { color_blue() };
                painter.rect_filled(box_rect, rad, fill);
                // Dark tick on the bright dark-theme fills; white on the deeper light-theme ones.
                let tick = if light_theme() {
                    Color32::WHITE
                } else {
                    Color32::from_rgb(16, 26, 20)
                };
                let w = box_rect.width();
                let h = box_rect.height();
                let a = box_rect.left_top() + Vec2::new(0.22 * w, 0.52 * h);
                let b = box_rect.left_top() + Vec2::new(0.42 * w, 0.72 * h);
                let c = box_rect.left_top() + Vec2::new(0.78 * w, 0.30 * h);
                painter.add(egui::Shape::line(
                    vec![a, b, c],
                    egui::Stroke::new((side * 0.12).max(1.8), tick),
                ));
            } else {
                let v = ui.visuals();
                let bg = if hovered {
                    v.widgets.hovered.weak_bg_fill
                } else {
                    v.extreme_bg_color
                };
                painter.rect_filled(box_rect, rad, bg);
                let stroke_col = if pushed {
                    color_ok()
                } else if hovered {
                    v.widgets.hovered.fg_stroke.color
                } else {
                    v.widgets.inactive.fg_stroke.color
                };
                let stroke_w = if pushed {
                    (side * 0.075).max(1.2)
                } else {
                    v.widgets.inactive.bg_stroke.width.max(1.0)
                };
                painter.rect_stroke(
                    box_rect,
                    rad,
                    egui::Stroke::new(stroke_w, stroke_col),
                );
            }
        } else {
            let style = ui.style();
            let base = if hovered {
                &style.visuals.widgets.hovered
            } else {
                &style.visuals.widgets.inactive
            };
            let (small, big) = style.spacing.icon_rectangles(rect);
            // Frame is always the stock checkbox look; only the tick color changes.
            ui.painter().rect(
                big.expand(base.expansion),
                base.rounding,
                base.bg_fill,
                base.bg_stroke,
            );
            if enabled {
                let tick_col = if pushed {
                    color_ok()
                } else {
                    base.fg_stroke.color
                };
                ui.painter().add(egui::Shape::line(
                    vec![
                        egui::pos2(small.left(), small.center().y),
                        egui::pos2(small.center().x, small.bottom()),
                        egui::pos2(small.right(), small.top()),
                    ],
                    egui::Stroke::new(base.fg_stroke.width.max(1.5), tick_col),
                ));
            }
        }
    }
    if interactive && resp.clicked() {
        Some(!enabled)
    } else {
        None
    }
}

/// Card-grid view: cover image on top, title / author+size / status underneath.
#[allow(clippy::too_many_arguments)]
fn draw_grid_view(
    ui: &mut egui::Ui,
    addons: &[Addon],
    textures: &mut HashMap<(PathBuf, u32), TexEntry>,
    pushed_keys: &HashMap<String, String>,
    visible: &[usize],
    selected_key: &Option<String>,
    progress_snapshot: &HashMap<String, (u64, u64)>,
    busy: bool,
    conflict_sevs: &HashMap<String, u8>,
    pending: &mut Option<(usize, RowAction)>,
) {
    let ctx2 = ui.ctx().clone();
    let avail_w = ui.available_width();
    let cols = grid_cols(avail_w);
    let card_w = ((avail_w - GRID_GAP * (cols as f32 - 1.0)) / cols as f32).max(80.0);
    let img_w = (card_w - GRID_PAD * 2.0).max(40.0);
    let img_h = (img_w * 9.0 / 16.0).round();
    let text_h = fsz(13.5) * 1.5 + fsz(11.5) * 1.5 + fsz(11.0) * 1.5 + 4.0;
    let card_h = GRID_PAD + img_h + 6.0 + text_h + GRID_PAD;
    let row_h = card_h + GRID_GAP;
    let tex_w = (((card_w / 8.0).round() * 8.0).max(64.0)) as u32;
    let tex_h = ((tex_w as f32 * 9.0 / 16.0).round() as u32).max(1);
    let n_rows = (visible.len() + cols - 1) / cols;

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show_rows(ui, row_h, n_rows, |ui, range| {
            for row in range {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(GRID_GAP, 0.0);
                    // Cards are positioned by column index from the row origin, so nothing a
                    // card draws internally can shift the next card (short titles used to overlap).
                    let row_left = ui.cursor().min.x;
                    let row_top = ui.cursor().min.y;
                    for c in 0..cols {
                        let Some(&idx) = visible.get(row * cols + c) else { break };
                        let Some(a) = addons.get(idx) else { continue };
                        let selected = selected_key.as_deref() == Some(a.key.as_str());
                        let progress = progress_snapshot.get(&a.key).copied();
                        let csev = conflict_sevs.get(&a.key).copied();
                        let tex = a
                            .preview_path
                            .as_deref()
                            .and_then(|p| load_texture(&ctx2, textures, p, tex_w, tex_h));
                        let enabled_now = a.enabled;
                        let pushed_now = pushed_keys.contains_key(&a.key);

                        let rect = egui::Rect::from_min_size(
                            egui::Pos2::new(row_left + c as f32 * (card_w + GRID_GAP), row_top),
                            Vec2::new(card_w, card_h),
                        );
                        let resp = ui.allocate_rect(rect, egui::Sense::click());
                        let resp = resp.on_hover_text(format!("{}\n{}", a.title, a.key));
                        if resp.clicked() {
                            *pending = Some((idx, RowAction::Select));
                        }
                        addon_context_menu(&resp, a, enabled_now, busy, idx, pending);

                        let (bg, stroke, rad, extreme) = {
                            let v = ui.visuals();
                            let bg = if selected {
                                v.selection.bg_fill
                            } else if resp.hovered() {
                                v.widgets.hovered.weak_bg_fill
                            } else {
                                v.faint_bg_color
                            };
                            let stroke = if selected {
                                v.selection.stroke
                            } else {
                                v.widgets.noninteractive.bg_stroke
                            };
                            (
                                bg,
                                stroke,
                                v.widgets.noninteractive.rounding.nw,
                                v.extreme_bg_color,
                            )
                        };
                        let p = ui.painter_at(rect.expand(2.0));
                        p.rect(rect, rad, bg, stroke);

                        let img_rect = egui::Rect::from_min_size(
                            rect.min + Vec2::new(GRID_PAD, GRID_PAD),
                            Vec2::new(img_w, img_h),
                        );
                        match tex {
                            Some((id, size)) => {
                                let scaled = fit_size(size, img_rect.size());
                                let r = egui::Rect::from_center_size(img_rect.center(), scaled);
                                let tint = if enabled_now {
                                    Color32::WHITE
                                } else {
                                    Color32::from_gray(110)
                                };
                                p.image(
                                    id,
                                    r,
                                    egui::Rect::from_min_max(
                                        egui::Pos2::ZERO,
                                        egui::Pos2::new(1.0, 1.0),
                                    ),
                                    tint,
                                );
                            }
                            None => {
                                p.rect_filled(img_rect, rad, extreme);
                                p.text(
                                    img_rect.center(),
                                    Align2::CENTER_CENTER,
                                    "VPK",
                                    egui::FontId::proportional(fsz(13.0)),
                                    color_weak(),
                                );
                            }
                        }

                        if let Some((txt, col)) = grid_badge(a, progress, csev) {
                            let galley = p.layout_no_wrap(
                                txt,
                                egui::FontId::proportional(fsz(10.5)),
                                col,
                            );
                            let sz = galley.size();
                            let br = egui::Rect::from_min_size(
                                egui::Pos2::new(img_rect.right() - sz.x - 12.0, img_rect.top() + 4.0),
                                Vec2::new(sz.x + 8.0, sz.y + 4.0),
                            );
                            let badge_bg = if light_theme() {
                                Color32::from_rgba_unmultiplied(255, 255, 255, 235)
                            } else {
                                Color32::from_rgba_unmultiplied(10, 10, 10, 220)
                            };
                            p.rect_filled(br, rad, badge_bg);
                            p.galley(br.min + Vec2::new(4.0, 2.0), galley, col);
                        }

                        // Enable checkbox overlaid on the top-left corner of the cover.
                        // Green = enabled and pushed to the game, blue = enabled but not pushed.
                        let cb_side = 24.0 * font_scale().clamp(1.0, 1.3);
                        let cb_rect = egui::Rect::from_min_size(
                            img_rect.min + Vec2::new(4.0, 4.0),
                            Vec2::new(cb_side, cb_side),
                        );
                        let cb_bg = if light_theme() {
                            Color32::from_rgba_unmultiplied(255, 255, 255, 205)
                        } else {
                            Color32::from_rgba_unmultiplied(10, 10, 10, 170)
                        };
                        p.rect_filled(cb_rect, rad, cb_bg);
                        // `new_child` instead of `scope_builder`: the latter allocates the
                        // child's content-sized rect in the row, which drags the next card left
                        // when the title is short (overlapping cards in a partial last row).
                        let toggled = {
                            let mut cb_ui = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(cb_rect)
                                    .layout(Layout::left_to_right(Align::Center)),
                            );
                            push_checkbox(&mut cb_ui, enabled_now, pushed_now, !busy, Some(cb_side))
                        };
                        if let Some(en) = toggled {
                            *pending = Some((idx, RowAction::Toggle(en)));
                        }

                        let text_rect = egui::Rect::from_min_size(
                            egui::Pos2::new(rect.left() + GRID_PAD + 2.0, img_rect.bottom() + 4.0),
                            Vec2::new((card_w - GRID_PAD * 2.0 - 4.0).max(30.0), text_h),
                        );
                        {
                            let mut text_ui = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(text_rect)
                                    .layout(Layout::top_down(Align::Min)),
                            );
                            text_ui.spacing_mut().item_spacing.y = 2.0;
                            let title_text = if enabled_now {
                                RichText::new(&a.title)
                                    .size(fsz(13.5))
                                    .color(color_text())
                            } else {
                                RichText::new(&a.title).size(fsz(13.5)).color(color_weak())
                            };
                            text_ui.add(egui::Label::new(title_text).truncate());

                            text_ui.add(
                                egui::Label::new(
                                    RichText::new(util::human_size(a.size))
                                        .size(fsz(11.5))
                                        .color(color_weak()),
                                )
                                .truncate(),
                            );

                            let (line3, col) =
                                status_line(a, enabled_now, progress, color_weak(), csev);
                            text_ui.add(
                                egui::Label::new(
                                    RichText::new(line3).size(fsz(11.0)).color(col),
                                )
                                .truncate(),
                            );
                        }
                    }
                });
            }
        });
}

fn status_rank(a: &Addon) -> u8 {
    match a.update {
        UpdateState::Available(_) => 0,
        UpdateState::Unavailable => 1,
        UpdateState::Error(_) => 2,
        UpdateState::Unknown => 3,
        UpdateState::UpToDate => 4,
    }
}

fn update_badge(a: &Addon) -> Option<(String, Color32)> {
    match &a.update {
        UpdateState::Unknown => None,
        UpdateState::UpToDate => Some(("已是最新".to_string(), color_ok())),
        UpdateState::Available(info) => Some((
            format!(
                "有更新  {} → {}",
                util::human_size(a.size),
                util::human_size(info.remote_size)
            ),
            color_warn(),
        )),
        UpdateState::Unavailable => Some(("工坊不可用".to_string(), color_err())),
        UpdateState::Error(_) => Some(("检查失败".to_string(), color_err())),
    }
}

fn stat_card(ui: &mut egui::Ui, label: &str, value: usize, color: Color32, width: f32) {
    egui::Frame::group(ui.style())
        .inner_margin(egui::Margin::symmetric(6.0, 10.0))
        .show(ui, |ui| {
            let w = (width - 12.0).max(40.0);
            ui.set_min_width(w);
            ui.set_max_width(w);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(value.to_string()).size(fsz(21.0)).color(color));
                ui.add_space(1.0);
                ui.label(RichText::new(label).size(fsz(11.5)).color(color_weak()));
            });
        });
}

fn info_row(ui: &mut egui::Ui, k: &str, v: &str) {
    ui.label(RichText::new(k).color(color_weak()).size(fsz(12.5)));
    ui.add(egui::Label::new(RichText::new(v).size(fsz(12.5))).wrap());
    ui.end_row();
}

/// How the last push placed files in the game folder (symlink / hard link / copy).
fn push_mode_text(rec: &library::PushRecord) -> String {
    let mut parts: Vec<String> = Vec::new();
    if rec.linked > 0 {
        parts.push(format!("符号链接 {}", rec.linked));
    }
    if rec.hardlinked > 0 {
        parts.push(format!("硬链接 {}", rec.hardlinked));
    }
    if rec.copied > 0 {
        parts.push(format!("复制 {}", rec.copied));
    }
    if parts.is_empty() {
        "无记录".to_string()
    } else {
        parts.join(" / ")
    }
}

fn clip_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

fn fit_size(size: Vec2, max: Vec2) -> Vec2 {
    if size.x <= 0.0 || size.y <= 0.0 {
        return max;
    }
    let s = (max.x / size.x).min(max.y / size.y).min(1.0);
    size * s
}

fn file_stamp(path: &Path) -> Option<(u64, i64)> {
    let m = std::fs::metadata(path).ok()?;
    let t = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
    Some((m.len(), t))
}

fn load_texture(
    ctx: &egui::Context,
    cache: &mut HashMap<(PathBuf, u32), TexEntry>,
    path: &Path,
    max_w: u32,
    max_h: u32,
) -> Option<(egui::TextureId, Vec2)> {
    let key = (path.to_path_buf(), max_w.max(max_h));
    let stamp = file_stamp(path)?;
    if let Some(e) = cache.get(&key) {
        if e.stamp == stamp {
            return Some((e.handle.id(), e.handle.size_vec2()));
        }
    }
    let bytes = std::fs::read(path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let thumb = if img.width() > max_w || img.height() > max_h {
        img.thumbnail(max_w, max_h)
    } else {
        img
    };
    let rgba = thumb.to_rgba8();
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    if w == 0 || h == 0 {
        return None;
    }
    let color = egui::ColorImage::from_rgba_unmultiplied([w, h], rgba.as_raw());
    let handle = ctx.load_texture(
        format!("img-{}x{}", max_w, max_h),
        color,
        egui::TextureOptions::LINEAR,
    );
    let dim = handle.size_vec2();
    let id = handle.id();
    cache.insert(key, TexEntry { handle, stamp });
    Some((id, dim))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_cols_adapts_to_panel_width() {
        // Default font scale is 1.0 in tests -> min card 168px.
        assert_eq!(grid_cols(440.0), 2);
        assert_eq!(grid_cols(660.0), 3);
        assert_eq!(grid_cols(900.0), 5);
        // Never zero, and capped at 8.
        assert_eq!(grid_cols(60.0), 1);
        assert_eq!(grid_cols(5000.0), 8);
    }

    #[test]
    fn view_mode_roundtrip() {
        assert_eq!(ViewMode::from_str("grid"), ViewMode::Grid);
        assert_eq!(ViewMode::from_str(" GRID "), ViewMode::Grid);
        assert_eq!(ViewMode::from_str("list"), ViewMode::List);
        assert_eq!(ViewMode::from_str(""), ViewMode::List);
        assert_eq!(ViewMode::from_str("bogus"), ViewMode::List);
        assert_eq!(ViewMode::Grid.as_str(), "grid");
        assert_eq!(ViewMode::List.as_str(), "list");
    }
}
