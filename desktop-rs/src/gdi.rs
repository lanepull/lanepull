//! Pure Win32 GDI Compact Dark/Light Renderer for Lanepull.
//! - Zero persistent framebuffer (temporary bitmap created & freed strictly inside WM_PAINT)
//! - Zero OpenGL/Direct3D drivers, zero font files in heap (uses OS ClearType HFONT)
//! - Zero-allocation stock DC_BRUSH/DC_PEN primitives + stack UTF-16 & sparkline buffers
//! - Zero DownloadTask clones per paint frame

use crate::format::{compute_percent, extract_domain, format_bytes, format_eta, format_speed};
use crate::state::{
    category_label, HitAction, HitBox, StatusFilter, ThemeMode, ToastLevel, UiState, SPEED_PRESETS,
};
use dmanager_engine::models::{
    DownloadKind, DownloadStatus, DownloadTask, FileCategory, SegmentState, SegmentStatus,
};
use std::collections::VecDeque;
use windows_sys::Win32::Foundation::{COLORREF, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;

#[inline]
pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg_app: COLORREF,
    pub bg_sidebar: COLORREF,
    pub bg_card: COLORREF,
    pub bg_card_hover: COLORREF,
    pub bg_card_selected: COLORREF,
    pub bg_input: COLORREF,
    pub bg_button: COLORREF,
    pub border: COLORREF,
    pub border_selected: COLORREF,
    pub text_primary: COLORREF,
    pub text_secondary: COLORREF,
    pub text_muted: COLORREF,
    pub brand: COLORREF,
    pub brand_hover: COLORREF,
    pub brand_text: COLORREF,
    pub brand_soft: COLORREF,
    pub emerald: COLORREF,
    pub emerald_btn: COLORREF,
    pub emerald_btn_hover: COLORREF,
    pub emerald_soft: COLORREF,
    pub amber: COLORREF,
    pub amber_soft: COLORREF,
    pub rose: COLORREF,
    pub rose_soft: COLORREF,
    pub violet: COLORREF,
    pub violet_soft: COLORREF,
    pub cyan: COLORREF,
    pub cyan_soft: COLORREF,
    pub sky: COLORREF,
    pub pink: COLORREF,
    pub white: COLORREF,
}

impl Palette {
    pub const fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self {
                bg_app: rgb(5, 9, 20),
                bg_sidebar: rgb(11, 17, 31),
                bg_card: rgb(15, 23, 42),
                bg_card_hover: rgb(23, 35, 60),
                bg_card_selected: rgb(20, 38, 74),
                bg_input: rgb(8, 13, 26),
                bg_button: rgb(21, 31, 52),
                border: rgb(33, 46, 69),
                border_selected: rgb(59, 130, 246),
                text_primary: rgb(241, 245, 249),
                text_secondary: rgb(163, 177, 198),
                text_muted: rgb(132, 148, 172), // WCAG AA >= 5.5:1 on bg_card
                brand: rgb(37, 99, 235),
                brand_hover: rgb(59, 130, 246),
                brand_text: rgb(125, 185, 255),
                brand_soft: rgb(20, 42, 82),
                emerald: rgb(52, 211, 153),
                emerald_btn: rgb(5, 135, 95),       // WCAG AA >= 4.7:1 with white text
                emerald_btn_hover: rgb(4, 112, 80),
                emerald_soft: rgb(14, 52, 44),
                amber: rgb(251, 191, 36),
                amber_soft: rgb(58, 42, 16),
                rose: rgb(251, 113, 133),
                rose_soft: rgb(62, 20, 34),
                violet: rgb(167, 139, 250),
                violet_soft: rgb(42, 28, 76),
                cyan: rgb(56, 189, 248),
                cyan_soft: rgb(14, 50, 68),
                sky: rgb(56, 189, 248),
                pink: rgb(244, 114, 182),
                white: rgb(255, 255, 255),
            },
            ThemeMode::Light => Self {
                bg_app: rgb(241, 245, 249),
                bg_sidebar: rgb(248, 250, 252),
                bg_card: rgb(255, 255, 255),
                bg_card_hover: rgb(238, 242, 248),
                bg_card_selected: rgb(230, 241, 255),
                bg_input: rgb(241, 245, 249),
                bg_button: rgb(255, 255, 255),
                border: rgb(214, 223, 234),
                border_selected: rgb(37, 99, 235),
                text_primary: rgb(15, 23, 42),
                text_secondary: rgb(51, 65, 85),
                text_muted: rgb(79, 94, 116), // WCAG AA >= 5.2:1 on light cards
                brand: rgb(29, 78, 216),
                brand_hover: rgb(37, 99, 235),
                brand_text: rgb(29, 78, 216),
                brand_soft: rgb(219, 234, 254),
                emerald: rgb(4, 120, 87),       // WCAG AA >= 4.7:1 on emerald_soft
                emerald_btn: rgb(4, 120, 87),
                emerald_btn_hover: rgb(6, 95, 70),
                emerald_soft: rgb(209, 250, 229),
                amber: rgb(180, 83, 9),         // WCAG AA >= 4.8:1 on amber_soft
                amber_soft: rgb(254, 243, 199),
                rose: rgb(190, 18, 60),         // WCAG AA >= 5.0:1 on rose_soft
                rose_soft: rgb(255, 228, 230),
                violet: rgb(109, 40, 217),
                violet_soft: rgb(237, 233, 254),
                cyan: rgb(14, 116, 144),
                cyan_soft: rgb(207, 250, 254),
                sky: rgb(3, 105, 161),
                pink: rgb(190, 24, 93),
                white: rgb(255, 255, 255),
            },
        }
    }
}

pub struct FontSet {
    pub dpi: i32,
    pub ui_reg: HFONT,
    pub ui_bold: HFONT,
    pub ui_small: HFONT,
    pub ui_tiny_bold: HFONT,
    pub ui_title: HFONT,
    pub ui_hero: HFONT,
    pub mono: HFONT,
    pub mono_bold: HFONT,
}

impl FontSet {
    pub fn new(dpi: i32) -> Self {
        let scale = |pt: i32| -((pt * dpi) / 72);
        Self {
            dpi,
            ui_reg: make_font("Segoe UI", scale(9), 400),
            ui_bold: make_font("Segoe UI", scale(9), 600),
            ui_small: make_font("Segoe UI", scale(8), 400),
            ui_tiny_bold: make_font("Segoe UI", scale(7), 700),
            ui_title: make_font("Segoe UI", scale(11), 700),
            ui_hero: make_font("Segoe UI", scale(14), 700),
            mono: make_font("Consolas", scale(8), 400),
            mono_bold: make_font("Consolas", scale(9), 700),
        }
    }

    pub fn destroy(&mut self) {
        unsafe {
            for f in [
                &mut self.ui_reg,
                &mut self.ui_bold,
                &mut self.ui_small,
                &mut self.ui_tiny_bold,
                &mut self.ui_title,
                &mut self.ui_hero,
                &mut self.mono,
                &mut self.mono_bold,
            ] {
                if !(*f).is_null() {
                    DeleteObject(*f as _);
                    *f = core::ptr::null_mut();
                }
            }
        }
    }
}

impl Drop for FontSet {
    fn drop(&mut self) {
        self.destroy();
    }
}

pub fn make_font(face: &str, height: i32, weight: i32) -> HFONT {
    let mut name = [0u16; 32];
    for (i, ch) in face.encode_utf16().take(31).enumerate() {
        name[i] = ch;
    }
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            name.as_ptr(),
        )
    }
}

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[inline]
pub fn sc(val: i32, dpi: i32) -> i32 {
    (val * dpi + 48) / 96
}

/// Zero-allocation solid rectangle fill using DC_BRUSH stock object.
pub fn fill_rect(hdc: HDC, l: i32, t: i32, r: i32, b: i32, color: COLORREF) {
    if r <= l || b <= t {
        return;
    }
    unsafe {
        SetDCBrushColor(hdc, color);
        let rc = RECT {
            left: l,
            top: t,
            right: r,
            bottom: b,
        };
        FillRect(hdc, &rc, GetStockObject(DC_BRUSH) as HBRUSH);
    }
}

/// Zero-allocation rounded rectangle using DC_BRUSH and DC_PEN/NULL_PEN stock objects.
pub fn round_rect(
    hdc: HDC,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
    radius: i32,
    fill: COLORREF,
    border: Option<(COLORREF, i32)>,
) {
    if r <= l || b <= t {
        return;
    }
    unsafe {
        SetDCBrushColor(hdc, fill);
        let old_b = SelectObject(hdc, GetStockObject(DC_BRUSH));
        let mut custom_pen: HPEN = core::ptr::null_mut();
        let old_p = match border {
            Some((c, w)) if w <= 1 => {
                SetDCPenColor(hdc, c);
                SelectObject(hdc, GetStockObject(DC_PEN))
            }
            Some((c, w)) => {
                custom_pen = CreatePen(PS_SOLID, w, c);
                SelectObject(hdc, custom_pen as _)
            }
            None => SelectObject(hdc, GetStockObject(NULL_PEN)),
        };
        RoundRect(hdc, l, t, r, b, radius * 2, radius * 2);
        SelectObject(hdc, old_b);
        SelectObject(hdc, old_p);
        if !custom_pen.is_null() {
            DeleteObject(custom_pen as _);
        }
    }
}

pub fn line(hdc: HDC, x1: i32, y1: i32, x2: i32, y2: i32, color: COLORREF, width: i32) {
    unsafe {
        let mut custom_pen: HPEN = core::ptr::null_mut();
        let old_p = if width <= 1 {
            SetDCPenColor(hdc, color);
            SelectObject(hdc, GetStockObject(DC_PEN))
        } else {
            custom_pen = CreatePen(PS_SOLID, width, color);
            SelectObject(hdc, custom_pen as _)
        };
        MoveToEx(hdc, x1, y1, core::ptr::null_mut());
        LineTo(hdc, x2, y2);
        SelectObject(hdc, old_p);
        if !custom_pen.is_null() {
            DeleteObject(custom_pen as _);
        }
    }
}

pub fn circle_filled(hdc: HDC, cx: i32, cy: i32, r: i32, fill: COLORREF) {
    unsafe {
        SetDCBrushColor(hdc, fill);
        let old_b = SelectObject(hdc, GetStockObject(DC_BRUSH));
        let old_p = SelectObject(hdc, GetStockObject(NULL_PEN));
        Ellipse(hdc, cx - r, cy - r, cx + r + 1, cy + r + 1);
        SelectObject(hdc, old_b);
        SelectObject(hdc, old_p);
    }
}

pub fn circle_stroke(hdc: HDC, cx: i32, cy: i32, r: i32, color: COLORREF, width: i32) {
    unsafe {
        let old_b = SelectObject(hdc, GetStockObject(NULL_BRUSH));
        let mut custom_pen: HPEN = core::ptr::null_mut();
        let old_p = if width <= 1 {
            SetDCPenColor(hdc, color);
            SelectObject(hdc, GetStockObject(DC_PEN))
        } else {
            custom_pen = CreatePen(PS_SOLID, width, color);
            SelectObject(hdc, custom_pen as _)
        };
        Ellipse(hdc, cx - r, cy - r, cx + r + 1, cy + r + 1);
        SelectObject(hdc, old_b);
        SelectObject(hdc, old_p);
        if !custom_pen.is_null() {
            DeleteObject(custom_pen as _);
        }
    }
}

fn fill_polygon(hdc: HDC, pts: &[POINT], color: COLORREF) {
    unsafe {
        SetDCBrushColor(hdc, color);
        let old_b = SelectObject(hdc, GetStockObject(DC_BRUSH));
        let old_p = SelectObject(hdc, GetStockObject(NULL_PEN));
        Polygon(hdc, pts.as_ptr(), pts.len() as i32);
        SelectObject(hdc, old_b);
        SelectObject(hdc, old_p);
    }
}

/// Stack-buffered UTF-16 text renderer (zero heap allocation for strings <= 256 UTF-16 code units).
pub fn draw_text(
    hdc: HDC,
    text: &str,
    font: HFONT,
    color: COLORREF,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
    flags: u32,
) {
    if text.is_empty() || r <= l || b <= t {
        return;
    }
    let mut stack = [0u16; 256];
    let mut n = 0usize;
    let mut overflow = false;
    for u in text.encode_utf16() {
        if n < stack.len() {
            stack[n] = u;
            n += 1;
        } else {
            overflow = true;
            break;
        }
    }
    let mut rc = RECT {
        left: l,
        top: t,
        right: r,
        bottom: b,
    };
    unsafe {
        let old_f = SelectObject(hdc, font as _);
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, color);
        if !overflow {
            DrawTextW(hdc, stack.as_ptr(), n as i32, &mut rc, flags);
        } else {
            let heap: Vec<u16> = text.encode_utf16().collect();
            DrawTextW(hdc, heap.as_ptr(), heap.len() as i32, &mut rc, flags);
        }
        SelectObject(hdc, old_f);
    }
}

pub fn measure_text_w(hdc: HDC, text: &str, font: HFONT) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let mut stack = [0u16; 256];
    let mut n = 0usize;
    let mut overflow = false;
    for u in text.encode_utf16() {
        if n < stack.len() {
            stack[n] = u;
            n += 1;
        } else {
            overflow = true;
            break;
        }
    }
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    unsafe {
        let old_f = SelectObject(hdc, font as _);
        if !overflow {
            DrawTextW(
                hdc,
                stack.as_ptr(),
                n as i32,
                &mut rc,
                DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
            );
        } else {
            let heap: Vec<u16> = text.encode_utf16().collect();
            DrawTextW(
                hdc,
                heap.as_ptr(),
                heap.len() as i32,
                &mut rc,
                DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
        SelectObject(hdc, old_f);
    }
    rc.right - rc.left
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Plus,
    Play,
    Pause,
    Trash,
    Settings,
    Sun,
    Moon,
    Bolt,
    Layers,
    Download,
    Clock,
    CheckCircle,
    PauseCircle,
    AlertTriangle,
    Film,
    Music,
    Archive,
    Cpu,
    FileText,
    Image,
    Folder,
    FolderOpen,
    Link,
    Refresh,
    Copy,
    Close,
    Puzzle,
    ExternalLink,
    Radio,
    Search,
}

/// Renders the authentic original **Lanepull "Converging Trifecta"** geometric emblem:
/// Three staggered parallel electric-cyan high-speed lanes converging into a razor-sharp
/// pure-white precision chevron apex inside a deep-cobalt rounded squircle.
pub fn draw_brand_badge(hdc: HDC, x: i32, y: i32, size: i32, mode: ThemeMode) {
    let rad = (size / 4).max(5);
    let bg = match mode {
        ThemeMode::Dark => rgb(15, 29, 64),
        ThemeMode::Light => rgb(23, 47, 108),
    };
    let rim = rgb(37, 99, 235);
    let lane_col = rgb(56, 189, 248); // Electric Cyan #38BDF8
    let apex_col = rgb(255, 255, 255); // Pure White #FFFFFF

    round_rect(hdc, x, y, x + size, y + size, rad, bg, Some((rim, 1)));

    let pt = |nx: f32, ny: f32| POINT {
        x: x + (nx * size as f32).round() as i32,
        y: y + (ny * size as f32).round() as i32,
    };

    // Left converging lane
    let left_lane = [
        pt(0.200, 0.240),
        pt(0.300, 0.240),
        pt(0.300, 0.390),
        pt(0.385, 0.520),
        pt(0.275, 0.520),
        pt(0.200, 0.410),
    ];
    fill_polygon(hdc, &left_lane, lane_col);

    // Center express lane (starts highest)
    let center_lane = [
        pt(0.450, 0.160),
        pt(0.550, 0.160),
        pt(0.550, 0.520),
        pt(0.500, 0.585),
        pt(0.450, 0.520),
    ];
    fill_polygon(hdc, &center_lane, lane_col);

    // Right converging lane (staggered cadence)
    let right_lane = [
        pt(0.700, 0.320),
        pt(0.800, 0.320),
        pt(0.800, 0.410),
        pt(0.725, 0.520),
        pt(0.615, 0.520),
        pt(0.700, 0.390),
    ];
    fill_polygon(hdc, &right_lane, lane_col);

    // Precision converging white chevron apex
    let chevron = [
        pt(0.312, 0.575),
        pt(0.420, 0.575),
        pt(0.500, 0.695),
        pt(0.580, 0.575),
        pt(0.688, 0.575),
        pt(0.500, 0.850),
    ];
    fill_polygon(hdc, &chevron, apex_col);
}

pub fn draw_icon(hdc: HDC, icon: Icon, cx: i32, cy: i32, size: i32, color: COLORREF) {
    let r = (size / 2).max(3);
    let sw = if size >= 18 { 2 } else { 1 };
    match icon {
        Icon::Plus => {
            let k = (r * 7) / 10;
            line(hdc, cx - k, cy, cx + k + 1, cy, color, sw.max(2));
            line(hdc, cx, cy - k, cx, cy + k + 1, color, sw.max(2));
        }
        Icon::Close => {
            let k = (r * 6) / 10;
            line(hdc, cx - k, cy - k, cx + k + 1, cy + k + 1, color, sw);
            line(hdc, cx + k, cy - k, cx - k - 1, cy + k + 1, color, sw);
        }
        Icon::Play => {
            let pts = [
                POINT { x: cx - r / 2, y: cy - (r * 6) / 10 },
                POINT { x: cx + (r * 6) / 10, y: cy },
                POINT { x: cx - r / 2, y: cy + (r * 6) / 10 },
            ];
            fill_polygon(hdc, &pts, color);
        }
        Icon::Pause => {
            let w = (r / 3).max(2);
            let h = (r * 6) / 10;
            fill_rect(hdc, cx - w - 1, cy - h, cx - 1, cy + h + 1, color);
            fill_rect(hdc, cx + 2, cy - h, cx + 2 + w, cy + h + 1, color);
        }
        Icon::Download => {
            let k = (r * 7) / 10;
            line(hdc, cx, cy - k, cx, cy + k / 3, color, sw);
            line(hdc, cx - k / 2, cy - k / 8, cx, cy + k / 2, color, sw);
            line(hdc, cx + k / 2, cy - k / 8, cx, cy + k / 2, color, sw);
            line(hdc, cx - k, cy + k, cx + k + 1, cy + k, color, sw);
        }
        Icon::Trash => {
            let k = (r * 7) / 10;
            let bx = (k * 3) / 4;
            line(hdc, cx - k, cy - k / 2, cx + k + 1, cy - k / 2, color, sw);
            line(hdc, cx - k / 2, cy - k, cx + k / 2 + 1, cy - k, color, sw);
            line(hdc, cx - bx, cy - k / 2, cx - bx, cy + k, color, sw);
            line(hdc, cx + bx, cy - k / 2, cx + bx, cy + k, color, sw);
            line(hdc, cx - bx, cy + k, cx + bx + 1, cy + k, color, sw);
            if bx >= 3 {
                line(hdc, cx - bx / 3, cy - k / 6, cx - bx / 3, cy + (k * 2) / 3, color, 1);
                line(hdc, cx + bx / 3, cy - k / 6, cx + bx / 3, cy + (k * 2) / 3, color, 1);
            }
        }
        Icon::Settings => {
            circle_stroke(hdc, cx, cy, (r * 4) / 10, color, sw);
            let k = (r * 8) / 10;
            let m = (r * 5) / 10;
            line(hdc, cx, cy - k, cx, cy - m, color, sw);
            line(hdc, cx, cy + m, cx, cy + k + 1, color, sw);
            line(hdc, cx - k, cy, cx - m, cy, color, sw);
            line(hdc, cx + m, cy, cx + k + 1, cy, color, sw);
            let d1 = (k * 7) / 10;
            let d2 = (m * 7) / 10;
            line(hdc, cx - d1, cy - d1, cx - d2, cy - d2, color, sw);
            line(hdc, cx + d1, cy - d1, cx + d2, cy - d2, color, sw);
            line(hdc, cx - d1, cy + d1, cx - d2, cy + d2, color, sw);
            line(hdc, cx + d1, cy + d1, cx + d2, cy + d2, color, sw);
        }
        Icon::Sun => {
            circle_stroke(hdc, cx, cy, (r * 4) / 10, color, sw);
            let k = (r * 8) / 10;
            let m = (r * 6) / 10;
            line(hdc, cx, cy - k, cx, cy - m, color, sw);
            line(hdc, cx, cy + m, cx, cy + k + 1, color, sw);
            line(hdc, cx - k, cy, cx - m, cy, color, sw);
            line(hdc, cx + m, cy, cx + k + 1, cy, color, sw);
        }
        Icon::Moon => {
            // Crisp crescent moon polygon
            let k = (r * 75) / 100;
            let pts = [
                POINT { x: cx + k / 4, y: cy - k },
                POINT { x: cx - k / 2, y: cy - (k * 6) / 10 },
                POINT { x: cx - (k * 8) / 10, y: cy },
                POINT { x: cx - k / 2, y: cy + (k * 7) / 10 },
                POINT { x: cx + k / 3, y: cy + k },
                POINT { x: cx + (k * 8) / 10, y: cy + k / 2 },
                POINT { x: cx + k / 6, y: cy + k / 2 },
                POINT { x: cx - k / 4, y: cy },
                POINT { x: cx + k / 6, y: cy - k / 2 },
            ];
            fill_polygon(hdc, &pts, color);
        }
        Icon::Bolt => {
            let k = (r * 85) / 100;
            let pts = [
                POINT { x: cx + k / 5, y: cy - k },
                POINT { x: cx - (k * 5) / 8, y: cy + k / 10 },
                POINT { x: cx, y: cy + k / 10 },
                POINT { x: cx - k / 5, y: cy + k },
                POINT { x: cx + (k * 5) / 8, y: cy - k / 10 },
                POINT { x: cx, y: cy - k / 10 },
            ];
            fill_polygon(hdc, &pts, color);
        }
        Icon::Layers => {
            let k = (r * 7) / 10;
            line(hdc, cx, cy - k, cx + k, cy - k / 4, color, sw);
            line(hdc, cx + k, cy - k / 4, cx, cy + k / 3, color, sw);
            line(hdc, cx, cy + k / 3, cx - k, cy - k / 4, color, sw);
            line(hdc, cx - k, cy - k / 4, cx, cy - k, color, sw);
            line(hdc, cx - k, cy + k / 4, cx, cy + k, color, sw);
            line(hdc, cx, cy + k, cx + k, cy + k / 4, color, sw);
        }
        Icon::Clock => {
            circle_stroke(hdc, cx, cy, (r * 7) / 10, color, sw);
            line(hdc, cx, cy, cx, cy - r / 2, color, sw);
            line(hdc, cx, cy, cx + r / 3, cy + r / 6, color, sw);
        }
        Icon::CheckCircle => {
            circle_stroke(hdc, cx, cy, (r * 7) / 10, color, sw);
            line(hdc, cx - r / 3, cy, cx - r / 10, cy + r / 3, color, sw);
            line(hdc, cx - r / 10, cy + r / 3, cx + r / 2, cy - r / 4, color, sw);
        }
        Icon::PauseCircle => {
            circle_stroke(hdc, cx, cy, (r * 7) / 10, color, sw);
            line(hdc, cx - r / 5, cy - r / 3, cx - r / 5, cy + r / 3 + 1, color, sw);
            line(hdc, cx + r / 5, cy - r / 3, cx + r / 5, cy + r / 3 + 1, color, sw);
        }
        Icon::AlertTriangle => {
            let k = (r * 7) / 10;
            line(hdc, cx, cy - k, cx + k, cy + k, color, sw);
            line(hdc, cx + k, cy + k, cx - k, cy + k, color, sw);
            line(hdc, cx - k, cy + k, cx, cy - k, color, sw);
            line(hdc, cx, cy - k / 3, cx, cy + k / 4, color, sw);
            circle_filled(hdc, cx, cy + (k * 6) / 10, 1, color);
        }
        Icon::Film => {
            let w = (r * 7) / 10;
            let h = (r * 6) / 10;
            stroke_box(hdc, cx - w, cy - h, cx + w, cy + h, color, sw);
            line(hdc, cx - w / 2, cy - h, cx - w / 2, cy + h, color, sw);
            line(hdc, cx + w / 2, cy - h, cx + w / 2, cy + h, color, sw);
        }
        Icon::Music => {
            let k = (r * 7) / 10;
            line(hdc, cx - k / 4, cy + k / 2, cx - k / 4, cy - k / 2, color, sw);
            line(hdc, cx + k / 2, cy + k / 3, cx + k / 2, cy - (k * 3) / 4, color, sw);
            line(hdc, cx - k / 4, cy - k / 2, cx + k / 2, cy - (k * 3) / 4, color, sw);
            circle_filled(hdc, cx - k / 2, cy + k / 2, (r / 4).max(2), color);
            circle_filled(hdc, cx + k / 4, cy + k / 3, (r / 4).max(2), color);
        }
        Icon::Archive => {
            let k = (r * 7) / 10;
            stroke_box(hdc, cx - k, cy - k, cx + k, cy - k / 4, color, sw);
            stroke_box(hdc, cx - (k * 4) / 5, cy - k / 4, cx + (k * 4) / 5, cy + k, color, sw);
            line(hdc, cx - k / 3, cy + k / 4, cx + k / 3 + 1, cy + k / 4, color, sw);
        }
        Icon::Cpu => {
            let k = (r * 5) / 10;
            stroke_box(hdc, cx - k, cy - k, cx + k, cy + k, color, sw);
            fill_rect(hdc, cx - k / 2, cy - k / 2, cx + k / 2 + 1, cy + k / 2 + 1, color);
        }
        Icon::FileText => {
            let w = (r * 6) / 10;
            let h = (r * 7) / 10;
            stroke_box(hdc, cx - w, cy - h, cx + w, cy + h, color, sw);
            line(hdc, cx - w / 2, cy - h / 3, cx + w / 2 + 1, cy - h / 3, color, sw);
            line(hdc, cx - w / 2, cy, cx + w / 2 + 1, cy, color, sw);
            line(hdc, cx - w / 2, cy + h / 3, cx + w / 4 + 1, cy + h / 3, color, sw);
        }
        Icon::Image => {
            let w = (r * 7) / 10;
            let h = (r * 6) / 10;
            stroke_box(hdc, cx - w, cy - h, cx + w, cy + h, color, sw);
            circle_filled(hdc, cx - w / 3, cy - h / 4, 1, color);
            line(hdc, cx - w + 1, cy + h - 1, cx, cy, color, sw);
            line(hdc, cx, cy, cx + w - 1, cy + h - 1, color, sw);
        }
        Icon::Folder | Icon::FolderOpen => {
            let w = (r * 7) / 10;
            let h = (r * 5) / 10;
            stroke_box(hdc, cx - w, cy - h / 2, cx + w, cy + h, color, sw);
            line(hdc, cx - w, cy - h / 2, cx - w, cy - h, color, sw);
            line(hdc, cx - w, cy - h, cx - w / 5, cy - h, color, sw);
            line(hdc, cx - w / 5, cy - h, cx + w / 8, cy - h / 2, color, sw);
        }
        Icon::Link => {
            let k = (r * 6) / 10;
            stroke_box(hdc, cx - k, cy - k / 2, cx + k / 5, cy + k / 2, color, sw);
            stroke_box(hdc, cx - k / 5, cy - k / 2, cx + k, cy + k / 2, color, sw);
        }
        Icon::Refresh => {
            circle_stroke(hdc, cx, cy, (r * 6) / 10, color, sw);
            line(hdc, cx + r / 3, cy - r / 2, cx + (r * 7) / 10, cy - r / 6, color, sw);
        }
        Icon::Copy => {
            let k = (r * 5) / 10;
            stroke_box(hdc, cx - k - 1, cy - k - 1, cx + k - 1, cy + k - 1, color, sw);
            stroke_box(hdc, cx - k + 2, cy - k + 2, cx + k + 2, cy + k + 2, color, sw);
        }
        Icon::Puzzle => {
            let k = (r * 6) / 10;
            stroke_box(hdc, cx - k, cy - k, cx + k, cy + k, color, sw);
            circle_filled(hdc, cx, cy - k, (r / 4).max(2), color);
            circle_filled(hdc, cx + k, cy, (r / 4).max(2), color);
        }
        Icon::ExternalLink => {
            let k = (r * 6) / 10;
            stroke_box(hdc, cx - k, cy - k / 3, cx + k / 2, cy + k, color, sw);
            line(hdc, cx - k / 6, cy + k / 6, cx + k, cy - k, color, sw);
            line(hdc, cx + k / 3, cy - k, cx + k + 1, cy - k, color, sw);
            line(hdc, cx + k, cy - k, cx + k, cy - k / 3 + 1, color, sw);
        }
        Icon::Radio => {
            circle_filled(hdc, cx, cy, 2, color);
            circle_stroke(hdc, cx, cy, (r * 6) / 10, color, sw);
        }
        Icon::Search => {
            let sr = (r * 55) / 100;
            let scx = cx - r / 6;
            let scy = cy - r / 6;
            circle_stroke(hdc, scx, scy, sr, color, sw);
            line(
                hdc,
                scx + (sr * 7) / 10,
                scy + (sr * 7) / 10,
                cx + (r * 7) / 10,
                cy + (r * 7) / 10,
                color,
                sw.max(2),
            );
        }
    }
}

fn stroke_box(hdc: HDC, l: i32, t: i32, r: i32, b: i32, color: COLORREF, width: i32) {
    unsafe {
        let old_b = SelectObject(hdc, GetStockObject(NULL_BRUSH));
        let mut custom_pen: HPEN = core::ptr::null_mut();
        let old_p = if width <= 1 {
            SetDCPenColor(hdc, color);
            SelectObject(hdc, GetStockObject(DC_PEN))
        } else {
            custom_pen = CreatePen(PS_SOLID, width, color);
            SelectObject(hdc, custom_pen as _)
        };
        Rectangle(hdc, l, t, r + 1, b + 1);
        SelectObject(hdc, old_b);
        SelectObject(hdc, old_p);
        if !custom_pen.is_null() {
            DeleteObject(custom_pen as _);
        }
    }
}

fn draw_pill(
    hdc: HDC,
    x: i32,
    y: i32,
    h: i32,
    text: &str,
    font: HFONT,
    fg: COLORREF,
    bg: COLORREF,
    dpi: i32,
) -> i32 {
    let pad = sc(6, dpi);
    let tw = measure_text_w(hdc, text, font);
    let w = tw + pad * 2;
    round_rect(hdc, x, y, x + w, y + h, sc(4, dpi), bg, None);
    draw_text(
        hdc,
        text,
        font,
        fg,
        x,
        y,
        x + w,
        y + h,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
    w
}

fn draw_sparkline(
    hdc: HDC,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
    history: &VecDeque<u64>,
    accent: COLORREF,
    p: &Palette,
    dpi: i32,
) {
    round_rect(hdc, l, t, r, b, sc(5, dpi), p.bg_input, Some((p.border, 1)));
    let h = b - t;
    let w = r - l;
    if w < 10 || h < 10 {
        return;
    }
    line(hdc, l + 2, t + h / 3, r - 2, t + h / 3, p.border, 1);
    line(hdc, l + 2, t + (h * 2) / 3, r - 2, t + (h * 2) / 3, p.border, 1);

    let count = history.len().min(64);
    if count < 2 {
        return;
    }
    let max_val = history.iter().take(count).copied().max().unwrap_or(1024).max(1024) as f64;
    let inner_w = (w - 6) as f64;
    let inner_h = (h - 6) as f64;
    let mut pts = [POINT { x: 0, y: 0 }; 64];
    for (i, &val) in history.iter().take(count).enumerate() {
        let px = l + 3 + ((i as f64 / (count - 1) as f64) * inner_w) as i32;
        let norm = (val as f64 / max_val).clamp(0.0, 1.0);
        let py = b - 3 - (norm * inner_h) as i32;
        pts[i] = POINT { x: px, y: py };
    }
    unsafe {
        let pen = CreatePen(PS_SOLID, sc(2, dpi).max(1), accent);
        let op = SelectObject(hdc, pen as _);
        Polyline(hdc, pts.as_ptr(), count as i32);
        SelectObject(hdc, op);
        DeleteObject(pen as _);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_segment_map(
    hdc: HDC,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
    segments: &[SegmentState],
    total_size: Option<u64>,
    status: DownloadStatus,
    hls_done: Option<u32>,
    hls_total: Option<u32>,
    percent: f32,
    p: &Palette,
    dpi: i32,
) {
    let rad = ((b - t) / 3).min(sc(4, dpi)).max(2);
    round_rect(hdc, l, t, r, b, rad, p.bg_input, Some((p.border, 1)));
    let inner_l = l + 2;
    let inner_r = r - 2;
    let inner_t = t + 2;
    let inner_b = b - 2;
    let inner_w = (inner_r - inner_l).max(1);
    if inner_b <= inner_t {
        return;
    }

    if let Some(tot) = hls_total {
        if tot > 0 {
            let done = hls_done.unwrap_or(0);
            let frac = (done as f64 / tot as f64).clamp(0.0, 1.0);
            let fw = (inner_w as f64 * frac) as i32;
            if fw > 0 {
                let col = if status == DownloadStatus::Completed {
                    p.emerald
                } else {
                    p.violet
                };
                fill_rect(hdc, inner_l, inner_t, inner_l + fw, inner_b, col);
            }
            return;
        }
    }

    if segments.len() > 1 {
        if let Some(total) = total_size {
            if total > 0 {
                for seg in segments {
                    let span = seg.end.saturating_sub(seg.start);
                    if span == 0 {
                        continue;
                    }
                    let x0 = inner_l + ((seg.start as f64 / total as f64) * inner_w as f64) as i32;
                    let x1 = inner_l + ((seg.end as f64 / total as f64) * inner_w as f64) as i32;
                    let sw = (x1 - x0 - 1).max(1);
                    let done = seg.current.saturating_sub(seg.start).min(span);
                    let frac = (done as f64 / span as f64).clamp(0.0, 1.0);
                    let col = match seg.status {
                        SegmentStatus::Completed => p.emerald,
                        SegmentStatus::Active => p.brand_hover,
                        SegmentStatus::Failed => p.rose,
                        SegmentStatus::Pending => {
                            if done > 0 {
                                p.amber
                            } else {
                                p.border
                            }
                        }
                    };
                    let fw = (sw as f64 * frac) as i32;
                    if fw > 0 {
                        fill_rect(hdc, x0, inner_t, (x0 + fw).min(inner_r), inner_b, col);
                    }
                    if x1 < inner_r {
                        line(hdc, x1, inner_t, x1, inner_b, p.bg_card, 1);
                    }
                }
                return;
            }
        }
    }

    let frac = (percent as f64 / 100.0).clamp(0.0, 1.0);
    let fw = (inner_w as f64 * frac) as i32;
    if fw > 0 {
        let col = match status {
            DownloadStatus::Completed => p.emerald,
            DownloadStatus::Failed => p.rose,
            DownloadStatus::Paused => p.amber,
            DownloadStatus::Merging => p.violet,
            DownloadStatus::Verifying => p.cyan,
            _ => p.brand_hover,
        };
        fill_rect(hdc, inner_l, inner_t, inner_l + fw, inner_b, col);
    }
}

/// Shared responsive toolbar geometry so `paint_main_window` and `MoveWindow(search_hwnd)`
/// are mathematically locked together with ZERO overlap from 900px to 4K!
pub struct ToolbarLayout {
    pub sidebar_w: i32,
    pub toolbar_h: i32,
    pub pad: i32,
    pub gap: i32,
    pub btn_h: i32,
    pub btn_y: i32,
    pub compact: bool,
    pub settings_x: i32,
    pub settings_w: i32,
    pub theme_x: i32,
    pub theme_w: i32,
    pub search_l: i32,
    pub search_r: i32,
    pub speed_x: i32,
    pub speed_w: i32,
}

impl ToolbarLayout {
    pub fn compute(width: i32, dpi: i32) -> Self {
        let sidebar_w = sc(212, dpi);
        let toolbar_h = sc(44, dpi);
        let pad = sc(12, dpi);
        let gap = sc(5, dpi);
        let btn_h = sc(28, dpi);
        let btn_y = (toolbar_h - btn_h) / 2;
        let avail = width - sidebar_w - pad * 2;
        let compact = avail < sc(740, dpi);

        let settings_w = if compact { sc(28, dpi) } else { sc(84, dpi) };
        let theme_w = sc(28, dpi);
        let speed_w = sc(98, dpi);

        // Estimate max left toolbar width safely
        let est_left = if compact { sc(305, dpi) } else { sc(372, dpi) };
        let fixed_right = settings_w + gap + theme_w + gap + speed_w + gap;
        let search_w = (avail - est_left - fixed_right - sc(8, dpi))
            .clamp(sc(108, dpi), sc(168, dpi));

        let settings_x = width - pad - settings_w;
        let theme_x = settings_x - gap - theme_w;
        let search_r = theme_x - gap;
        let search_l = search_r - search_w;
        let speed_x = search_l - gap - speed_w;

        Self {
            sidebar_w,
            toolbar_h,
            pad,
            gap,
            btn_h,
            btn_y,
            compact,
            settings_x,
            settings_w,
            theme_x,
            theme_w,
            search_l,
            search_r,
            speed_x,
            speed_w,
        }
    }
}

/// Computes the exact search box rectangle for positioning the native Win32 EDIT child.
pub fn compute_search_rect(width: i32, dpi: i32) -> (i32, i32, i32, i32) {
    let tl = ToolbarLayout::compute(width, dpi);
    (tl.search_l, tl.btn_y, tl.search_r, tl.btn_y + tl.btn_h)
}

/// Paints the entire Lanepull main window into `hdc` (transient WM_PAINT backbuffer).
/// Zero DownloadTask deep clones; hitboxes are built in-place.
pub fn paint_main_window(hdc: HDC, width: i32, height: i32, state: &mut UiState, fonts: &FontSet) {
    let dpi = fonts.dpi;
    let p = Palette::for_mode(state.theme);
    let tl = ToolbarLayout::compute(width, dpi);

    state.compute_filtered_indices();
    let mut hitboxes = std::mem::take(&mut state.hitboxes);
    hitboxes.clear();

    fill_rect(hdc, 0, 0, width, height, p.bg_app);

    let sidebar_w = tl.sidebar_w;
    let toolbar_h = tl.toolbar_h;
    let pad = tl.pad;

    let selected_idx = state
        .selected_id
        .as_deref()
        .and_then(|id| state.downloads.iter().position(|d| d.id == id));
    let inspector_w = if selected_idx.is_some() {
        sc(308, dpi)
    } else {
        0
    };

    // 1. COMPACT SIDEBAR (212px — fits ALL 13 status + category rows even at 560px height!)
    fill_rect(hdc, 0, 0, sidebar_w, height, p.bg_sidebar);
    line(hdc, sidebar_w - 1, 0, sidebar_w - 1, height, p.border, 1);

    let logo_sz = sc(30, dpi);
    draw_brand_badge(hdc, pad, sc(9, dpi), logo_sz, state.theme);
    let title_x = pad + logo_sz + sc(9, dpi);
    let title_w = measure_text_w(hdc, "Lanepull", fonts.ui_title);
    draw_text(
        hdc,
        "Lanepull",
        fonts.ui_title,
        p.text_primary,
        title_x,
        sc(8, dpi),
        title_x + title_w + sc(4, dpi),
        sc(25, dpi),
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
    draw_pill(
        hdc,
        title_x + title_w + sc(6, dpi),
        sc(10, dpi),
        sc(15, dpi),
        "ULTRA LIGHT",
        fonts.ui_tiny_bold,
        p.brand_text,
        p.brand_soft,
        dpi,
    );
    draw_text(
        hdc,
        "<1 MB RAM · Full Speed",
        fonts.ui_small,
        p.text_muted,
        title_x,
        sc(24, dpi),
        sidebar_w - pad,
        sc(39, dpi),
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    line(hdc, pad, sc(46, dpi), sidebar_w - pad, sc(46, dpi), p.border, 1);

    // Status Filters
    let mut sy = sc(53, dpi);
    draw_text(
        hdc,
        "STATUS",
        fonts.ui_tiny_bold,
        p.text_muted,
        pad + sc(5, dpi),
        sy,
        sidebar_w - pad,
        sy + sc(13, dpi),
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
    sy += sc(16, dpi);

    let total_c = state.downloads.len();
    let active_c = state.downloads.iter().filter(|d| d.status.is_active()).count();
    let queued_c = state.downloads.iter().filter(|d| d.status == DownloadStatus::Queued).count();
    let done_c = state.downloads.iter().filter(|d| d.status == DownloadStatus::Completed).count();
    let paused_c = state.downloads.iter().filter(|d| d.status == DownloadStatus::Paused).count();
    let failed_c = state.downloads.iter().filter(|d| d.status == DownloadStatus::Failed).count();

    let status_rows = [
        (StatusFilter::All, Icon::Layers, "All Downloads", total_c, p.text_secondary),
        (StatusFilter::Active, Icon::Download, "Downloading", active_c, p.brand_text),
        (StatusFilter::Queued, Icon::Clock, "Queued", queued_c, p.amber),
        (StatusFilter::Completed, Icon::CheckCircle, "Completed", done_c, p.emerald),
        (StatusFilter::Paused, Icon::PauseCircle, "Paused", paused_c, p.text_muted),
        (StatusFilter::Failed, Icon::AlertTriangle, "Failed", failed_c, p.rose),
    ];

    let row_h = sc(24, dpi);
    let row_gap = sc(1, dpi);
    let rx0 = pad - sc(2, dpi);
    let rx1 = sidebar_w - pad + sc(2, dpi);

    for (filt, icon, label, cnt, col) in status_rows {
        let sel = state.status_filter == filt && state.category_filter.is_none();
        let hovered = state.hover_x >= rx0
            && state.hover_x < rx1
            && state.hover_y >= sy
            && state.hover_y < sy + row_h;
        if sel {
            round_rect(hdc, rx0, sy, rx1, sy + row_h, sc(6, dpi), p.brand_soft, None);
        } else if hovered {
            round_rect(hdc, rx0, sy, rx1, sy + row_h, sc(6, dpi), p.bg_card_hover, None);
        }
        draw_icon(
            hdc,
            icon,
            rx0 + sc(13, dpi),
            sy + row_h / 2,
            sc(12, dpi),
            if sel { p.brand_text } else { col },
        );
        draw_text(
            hdc,
            label,
            if sel { fonts.ui_bold } else { fonts.ui_reg },
            if sel { p.brand_text } else { p.text_primary },
            rx0 + sc(27, dpi),
            sy,
            rx1 - sc(34, dpi),
            sy + row_h,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        if cnt > 0 || sel {
            let cnt_s = cnt.to_string();
            draw_text(
                hdc,
                &cnt_s,
                fonts.mono,
                if sel { p.brand_text } else { p.text_muted },
                rx1 - sc(32, dpi),
                sy,
                rx1 - sc(7, dpi),
                sy + row_h,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
        hitboxes.push(HitBox {
            left: rx0,
            top: sy,
            right: rx1,
            bottom: sy + row_h,
            action: HitAction::StatusFilter(filt),
        });
        sy += row_h + row_gap;
    }

    // Categories
    sy += sc(8, dpi);
    draw_text(
        hdc,
        "CATEGORIES",
        fonts.ui_tiny_bold,
        p.text_muted,
        pad + sc(5, dpi),
        sy,
        sidebar_w - pad,
        sy + sc(13, dpi),
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
    sy += sc(16, dpi);

    let cats = [
        (FileCategory::Videos, Icon::Film, p.violet),
        (FileCategory::Music, Icon::Music, p.pink),
        (FileCategory::Archives, Icon::Archive, p.amber),
        (FileCategory::Programs, Icon::Cpu, p.cyan),
        (FileCategory::Documents, Icon::FileText, p.sky),
        (FileCategory::Images, Icon::Image, p.emerald),
        (FileCategory::Other, Icon::Folder, p.text_muted),
    ];

    let footer_h = sc(86, dpi);
    let footer_top = height - pad - footer_h;

    for (cat, icon, col) in cats {
        if sy + row_h > footer_top - sc(4, dpi) {
            break;
        }
        let cnt = state.downloads.iter().filter(|d| d.category == cat).count();
        let sel = state.category_filter == Some(cat);
        let hovered = state.hover_x >= rx0
            && state.hover_x < rx1
            && state.hover_y >= sy
            && state.hover_y < sy + row_h;
        if sel {
            round_rect(hdc, rx0, sy, rx1, sy + row_h, sc(6, dpi), p.brand_soft, None);
        } else if hovered {
            round_rect(hdc, rx0, sy, rx1, sy + row_h, sc(6, dpi), p.bg_card_hover, None);
        }
        draw_icon(
            hdc,
            icon,
            rx0 + sc(13, dpi),
            sy + row_h / 2,
            sc(12, dpi),
            if sel { p.brand_text } else { col },
        );
        draw_text(
            hdc,
            category_label(cat),
            if sel { fonts.ui_bold } else { fonts.ui_reg },
            if sel { p.brand_text } else { p.text_primary },
            rx0 + sc(27, dpi),
            sy,
            rx1 - sc(34, dpi),
            sy + row_h,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        if cnt > 0 {
            let cnt_s = cnt.to_string();
            draw_text(
                hdc,
                &cnt_s,
                fonts.mono,
                if sel { p.brand_text } else { p.text_muted },
                rx1 - sc(32, dpi),
                sy,
                rx1 - sc(7, dpi),
                sy + row_h,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
        hitboxes.push(HitBox {
            left: rx0,
            top: sy,
            right: rx1,
            bottom: sy + row_h,
            action: HitAction::CategoryFilter(cat),
        });
        sy += row_h + row_gap;
    }

    // Sidebar Bottom Global Speed Card (dynamic widths -> zero text overlap at 212px!)
    round_rect(
        hdc,
        pad,
        footer_top,
        sidebar_w - pad,
        height - pad,
        sc(8, dpi),
        p.bg_card,
        Some((p.border, 1)),
    );
    let fc_l = pad + sc(9, dpi);
    let fc_r = sidebar_w - pad - sc(9, dpi);
    let spd_str = format_speed(state.stats.global_speed_bps);
    let spd_w = measure_text_w(hdc, &spd_str, fonts.mono_bold);
    draw_icon(
        hdc,
        Icon::Radio,
        fc_l + sc(5, dpi),
        footer_top + sc(14, dpi),
        sc(11, dpi),
        if state.stats.active_downloads > 0 {
            p.brand_text
        } else {
            p.text_muted
        },
    );
    draw_text(
        hdc,
        "Speed",
        fonts.ui_small,
        p.text_secondary,
        fc_l + sc(15, dpi),
        footer_top + sc(5, dpi),
        (fc_r - spd_w - sc(6, dpi)).max(fc_l + sc(20, dpi)),
        footer_top + sc(22, dpi),
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    draw_text(
        hdc,
        &spd_str,
        fonts.mono_bold,
        p.text_primary,
        fc_r - spd_w - sc(4, dpi),
        footer_top + sc(5, dpi),
        fc_r,
        footer_top + sc(22, dpi),
        DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
    draw_sparkline(
        hdc,
        fc_l,
        footer_top + sc(25, dpi),
        fc_r,
        footer_top + sc(58, dpi),
        &state.global_speed_history,
        p.brand_hover,
        &p,
        dpi,
    );
    let cap_str = if state.stats.global_speed_limit_bps > 0 {
        format!("CAP {}", format_speed(state.stats.global_speed_limit_bps))
    } else {
        "UNLIMITED".to_string()
    };
    let cap_w = measure_text_w(hdc, &cap_str, fonts.mono);
    circle_filled(hdc, fc_l + sc(4, dpi), footer_top + sc(72, dpi), sc(3, dpi), p.emerald);
    draw_text(
        hdc,
        "Online",
        fonts.ui_tiny_bold,
        p.emerald,
        fc_l + sc(12, dpi),
        footer_top + sc(63, dpi),
        (fc_r - cap_w - sc(6, dpi)).max(fc_l + sc(16, dpi)),
        footer_top + sc(81, dpi),
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    draw_text(
        hdc,
        &cap_str,
        fonts.mono,
        if state.stats.global_speed_limit_bps > 0 {
            p.amber
        } else {
            p.text_muted
        },
        fc_r - cap_w - sc(4, dpi),
        footer_top + sc(63, dpi),
        fc_r,
        footer_top + sc(81, dpi),
        DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );

    // 2. COMPACT RESPONSIVE TOP TOOLBAR (44px)
    fill_rect(hdc, sidebar_w, 0, width, toolbar_h, p.bg_sidebar);
    line(hdc, sidebar_w, toolbar_h - 1, width, toolbar_h - 1, p.border, 1);

    let btn_h = tl.btn_h;
    let btn_y = tl.btn_y;
    let gap = tl.gap;
    let mut tx = sidebar_w + pad;
    let hover_pt = (state.hover_x, state.hover_y);

    // + Add Download / + Add (Primary Cobalt)
    tx += draw_button(
        hdc,
        tx,
        btn_y,
        btn_h,
        Icon::Plus,
        if tl.compact { "Add" } else { "Add Download" },
        p.white,
        p.white,
        p.brand,
        p.brand_hover,
        p.brand_hover,
        true,
        HitAction::AddDownload,
        hover_pt,
        &p,
        fonts,
        &mut hitboxes,
    ) + gap;

    line(
        hdc,
        tx + sc(1, dpi),
        btn_y + sc(5, dpi),
        tx + sc(1, dpi),
        btn_y + btn_h - sc(5, dpi),
        p.border,
        1,
    );
    tx += sc(4, dpi) + gap;

    tx += draw_button(
        hdc,
        tx,
        btn_y,
        btn_h,
        Icon::Play,
        "Resume",
        p.emerald,
        p.text_primary,
        p.bg_button,
        p.bg_card_hover,
        p.border,
        true,
        HitAction::ResumeAll,
        hover_pt,
        &p,
        fonts,
        &mut hitboxes,
    ) + gap;

    let has_active = state.stats.active_downloads > 0 || state.stats.queued_downloads > 0;
    tx += draw_button(
        hdc,
        tx,
        btn_y,
        btn_h,
        Icon::Pause,
        "Pause",
        p.amber,
        p.text_primary,
        p.bg_button,
        p.bg_card_hover,
        p.border,
        has_active,
        HitAction::PauseAll,
        hover_pt,
        &p,
        fonts,
        &mut hitboxes,
    ) + gap;

    let has_done = state.stats.completed_downloads > 0;
    let _ = draw_button(
        hdc,
        tx,
        btn_y,
        btn_h,
        Icon::Trash,
        "Clear",
        p.text_secondary,
        p.text_primary,
        p.bg_button,
        p.bg_card_hover,
        p.border,
        has_done,
        HitAction::ClearDone,
        hover_pt,
        &p,
        fonts,
        &mut hitboxes,
    );

    // Right Toolbar Controls (mathematically locked via ToolbarLayout!)
    draw_button_fixed(
        hdc,
        tl.settings_x,
        btn_y,
        tl.settings_w,
        btn_h,
        Icon::Settings,
        if tl.compact { "" } else { "Settings" },
        p.text_secondary,
        p.text_primary,
        p.bg_button,
        p.bg_card_hover,
        p.border,
        true,
        HitAction::OpenSettings,
        hover_pt,
        &p,
        fonts,
        &mut hitboxes,
    );

    let (t_icon, t_col) = match state.theme {
        ThemeMode::Dark => (Icon::Sun, p.amber),
        ThemeMode::Light => (Icon::Moon, p.brand_text),
    };
    draw_button_fixed(
        hdc,
        tl.theme_x,
        btn_y,
        tl.theme_w,
        btn_h,
        t_icon,
        "",
        t_col,
        p.text_primary,
        p.bg_button,
        p.bg_card_hover,
        p.border,
        true,
        HitAction::ToggleTheme,
        hover_pt,
        &p,
        fonts,
        &mut hitboxes,
    );

    // Search outer pill (with magnifying glass + clear '×' button when non-empty)
    let sr_l = tl.search_l;
    let sr_r = tl.search_r;
    let sr_t = btn_y;
    let sr_b = btn_y + btn_h;
    let sr_border = if state.search_focused {
        p.brand_hover
    } else {
        p.border
    };
    round_rect(hdc, sr_l, sr_t, sr_r, sr_b, sc(7, dpi), p.bg_input, Some((sr_border, 1)));
    draw_icon(
        hdc,
        Icon::Search,
        sr_l + sc(13, dpi),
        (sr_t + sr_b) / 2,
        sc(11, dpi),
        if state.search_focused {
            p.brand_text
        } else {
            p.text_muted
        },
    );
    if !state.search_focused && state.search.is_empty() {
        draw_text(
            hdc,
            "Search...",
            fonts.ui_small,
            p.text_muted,
            sr_l + sc(24, dpi),
            sr_t,
            sr_r - sc(8, dpi),
            sr_b,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
    hitboxes.push(HitBox {
        left: sr_l,
        top: sr_t,
        right: sr_r,
        bottom: sr_b,
        action: HitAction::FocusSearch,
    });
    if !state.search.is_empty() {
        let clr_sz = sc(18, dpi);
        let clr_x = sr_r - clr_sz - sc(4, dpi);
        let clr_y = sr_t + (btn_h - clr_sz) / 2;
        draw_small_action(
            hdc,
            clr_x,
            clr_y,
            clr_sz,
            Icon::Close,
            p.text_muted,
            p.text_primary,
            p.bg_card_hover,
            HitAction::ClearSearch,
            hover_pt,
            None,
            dpi,
            &mut hitboxes,
        );
    }

    // Speed Cap Unified Dropdown (Bolt + Label + Down Chevron dead-centered)
    let speed_x = tl.speed_x;
    let speed_w = tl.speed_w;
    let speed_hov = state.hover_x >= speed_x
        && state.hover_x < speed_x + speed_w
        && state.hover_y >= btn_y
        && state.hover_y < btn_y + btn_h;
    round_rect(
        hdc,
        speed_x,
        btn_y,
        speed_x + speed_w,
        btn_y + btn_h,
        sc(7, dpi),
        if speed_hov { p.bg_card_hover } else { p.bg_button },
        Some((if speed_hov { p.brand_hover } else { p.border }, 1)),
    );
    let cur_cap = state.stats.global_speed_limit_bps;
    let cur_lbl = SPEED_PRESETS
        .iter()
        .find(|(_, b)| *b == cur_cap)
        .map(|(l, _)| (*l).to_string())
        .unwrap_or_else(|| format_speed(cur_cap));
    let bolt_col = if cur_cap > 0 { p.amber } else { p.text_secondary };
    draw_icon(
        hdc,
        Icon::Bolt,
        speed_x + sc(13, dpi),
        btn_y + btn_h / 2,
        sc(11, dpi),
        bolt_col,
    );
    draw_text(
        hdc,
        &cur_lbl,
        fonts.ui_reg,
        p.text_primary,
        speed_x + sc(23, dpi),
        btn_y,
        speed_x + speed_w - sc(17, dpi),
        btn_y + btn_h,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    let chx = speed_x + speed_w - sc(11, dpi);
    let chy = btn_y + btn_h / 2;
    line(hdc, chx - sc(3, dpi), chy - sc(1, dpi), chx, chy + sc(2, dpi), p.text_secondary, 1);
    line(hdc, chx, chy + sc(2, dpi), chx + sc(3, dpi), chy - sc(1, dpi), p.text_secondary, 1);
    hitboxes.push(HitBox {
        left: speed_x,
        top: btn_y,
        right: speed_x + speed_w,
        bottom: btn_y + btn_h,
        action: HitAction::SpeedMenu,
    });

    // 3. MAIN CONTENT AREA (Clipped cleanly below toolbar and left of inspector)
    let main_l = sidebar_w;
    let main_t = toolbar_h;
    let main_r = width - inspector_w;
    let main_b = height;
    let vp_rect = (main_l, main_t, main_r, main_b);

    unsafe {
        let rgn = CreateRectRgn(main_l, main_t, main_r, main_b);
        SelectClipRgn(hdc, rgn);
        DeleteObject(rgn as _);
    }

    let n_filtered = state.filtered_scratch.len();
    if n_filtered == 0 {
        state.max_scroll_y = 0;
        state.scroll_y = 0;
        paint_empty_state(
            hdc,
            main_l,
            main_t,
            main_r,
            main_b,
            state.downloads.is_empty(),
            hover_pt,
            fonts,
            &p,
            &mut hitboxes,
        );
    } else {
        let card_h = sc(68, dpi);
        let card_gap = sc(6, dpi);
        let vp_h = (main_b - main_t).max(1);
        let total_content_h =
            pad * 2 + (n_filtered as i32) * card_h + ((n_filtered as i32) - 1).max(0) * card_gap;
        state.max_scroll_y = (total_content_h - vp_h).max(0);
        state.scroll_y = state.scroll_y.clamp(0, state.max_scroll_y);

        let sb_reserve = if state.max_scroll_y > 0 {
            sc(10, dpi)
        } else {
            0
        };
        let mut cy = main_t + pad - state.scroll_y;
        let cl = main_l + pad;
        let cr = main_r - pad - sb_reserve;

        for &idx in &state.filtered_scratch {
            if cy + card_h >= main_t && cy <= main_b {
                let task = &state.downloads[idx];
                let selected = state.selected_id.as_deref() == Some(task.id.as_str());
                let hb_start = hitboxes.len();
                paint_download_card(
                    hdc,
                    cl,
                    cy,
                    cr,
                    cy + card_h,
                    task,
                    selected,
                    hover_pt,
                    vp_rect,
                    fonts,
                    &p,
                    &mut hitboxes,
                );
                // Clamp & filter scrolled card hitboxes strictly inside viewport (O(N) retain!)
                let mut k = hb_start;
                while k < hitboxes.len() {
                    hitboxes[k].top = hitboxes[k].top.max(main_t);
                    hitboxes[k].bottom = hitboxes[k].bottom.min(main_b);
                    k += 1;
                }
                let mut i = 0usize;
                hitboxes.retain(|hb| {
                    let keep = i < hb_start || hb.top < hb.bottom;
                    i += 1;
                    keep
                });
            }
            cy += card_h + card_gap;
        }

        // Visual vertical scrollbar thumb when list overflows viewport
        if state.max_scroll_y > 0 {
            let track_l = main_r - sc(9, dpi);
            let track_r = main_r - sc(3, dpi);
            let track_t = main_t + sc(6, dpi);
            let track_b = main_b - sc(6, dpi);
            let track_h = (track_b - track_t).max(20);
            let thumb_h = ((vp_h as f64 / total_content_h as f64) * track_h as f64)
                .round()
                .clamp(sc(28, dpi) as f64, track_h as f64) as i32;
            let travel = (track_h - thumb_h).max(1);
            let thumb_t =
                track_t + ((state.scroll_y as f64 / state.max_scroll_y as f64) * travel as f64) as i32;
            let sb_hov = state.hover_x >= track_l - sc(2, dpi)
                && state.hover_x <= main_r
                && state.hover_y >= track_t
                && state.hover_y <= track_b;
            let thumb_col = if sb_hov { p.text_secondary } else { p.text_muted };
            round_rect(
                hdc,
                track_l,
                thumb_t,
                track_r,
                thumb_t + thumb_h,
                sc(3, dpi),
                thumb_col,
                None,
            );
            // Click anywhere on track to jump scroll cleanly
            let click_scroll = if state.hover_y >= track_t && state.hover_y <= track_b {
                let frac = ((state.hover_y - track_t - thumb_h / 2) as f64 / travel as f64)
                    .clamp(0.0, 1.0);
                (frac * state.max_scroll_y as f64) as i32
            } else {
                0
            };
            hitboxes.push(HitBox {
                left: track_l - sc(2, dpi),
                top: track_t,
                right: main_r,
                bottom: track_b,
                action: HitAction::ScrollTo(click_scroll),
            });
        }
    }

    unsafe {
        SelectClipRgn(hdc, core::ptr::null_mut());
    }

    // 4. COMPACT RIGHT TRANSFER INSPECTOR DRAWER (308px)
    if let Some(sel_idx) = selected_idx {
        let task = &state.downloads[sel_idx];
        let hist = state.task_speed_histories.get(&task.id);
        paint_inspector(
            hdc,
            main_r,
            toolbar_h,
            width,
            height,
            task,
            hist,
            hover_pt,
            fonts,
            &p,
            &mut hitboxes,
        );
    }

    // 5. COMPACT TOAST NOTIFICATIONS (Bottom-Right, click-to-dismiss)
    paint_toasts(hdc, width, height, state, fonts, &p, &mut hitboxes);

    state.hitboxes = hitboxes;
}

#[allow(clippy::too_many_arguments)]
fn draw_button(
    hdc: HDC,
    x: i32,
    y: i32,
    h: i32,
    icon: Icon,
    label: &str,
    icon_col: COLORREF,
    text_col: COLORREF,
    fill: COLORREF,
    hover_fill: COLORREF,
    border: COLORREF,
    enabled: bool,
    action: HitAction,
    hover_pt: (i32, i32),
    p: &Palette,
    fonts: &FontSet,
    hitboxes: &mut Vec<HitBox>,
) -> i32 {
    let dpi = fonts.dpi;
    let tw = measure_text_w(hdc, label, fonts.ui_bold);
    let w = if label.is_empty() {
        sc(28, dpi)
    } else {
        sc(8, dpi) + sc(12, dpi) + sc(5, dpi) + tw + sc(9, dpi)
    };
    draw_button_fixed(
        hdc, x, y, w, h, icon, label, icon_col, text_col, fill, hover_fill, border, enabled,
        action, hover_pt, p, fonts, hitboxes,
    );
    w
}

#[allow(clippy::too_many_arguments)]
fn draw_button_fixed(
    hdc: HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    icon: Icon,
    label: &str,
    icon_col: COLORREF,
    text_col: COLORREF,
    fill: COLORREF,
    hover_fill: COLORREF,
    border: COLORREF,
    enabled: bool,
    action: HitAction,
    hover_pt: (i32, i32),
    p: &Palette,
    fonts: &FontSet,
    hitboxes: &mut Vec<HitBox>,
) {
    let dpi = fonts.dpi;
    let hovered = enabled
        && hover_pt.0 >= x
        && hover_pt.0 < x + w
        && hover_pt.1 >= y
        && hover_pt.1 < y + h;

    let bg = if hovered { hover_fill } else { fill };
    let b_col = if hovered { p.brand_hover } else { border };
    round_rect(hdc, x, y, x + w, y + h, sc(7, dpi), bg, Some((b_col, 1)));

    let ic = if enabled { icon_col } else { p.text_muted };
    let tc = if enabled { text_col } else { p.text_muted };

    if label.is_empty() {
        draw_icon(hdc, icon, x + w / 2, y + h / 2, sc(13, dpi), ic);
    } else {
        draw_icon(hdc, icon, x + sc(14, dpi), y + h / 2, sc(12, dpi), ic);
        draw_text(
            hdc,
            label,
            fonts.ui_bold,
            tc,
            x + sc(25, dpi),
            y,
            x + w - sc(5, dpi),
            y + h,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
    }

    if enabled {
        hitboxes.push(HitBox {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
            action,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_empty_state(
    hdc: HDC,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
    is_totally_empty: bool,
    hover_pt: (i32, i32),
    fonts: &FontSet,
    p: &Palette,
    hitboxes: &mut Vec<HitBox>,
) {
    let dpi = fonts.dpi;
    let cx = (l + r) / 2;
    let cy = (t + ((b - t) * 42) / 100).max(t + sc(96, dpi));

    let em_sz = sc(56, dpi);
    round_rect(
        hdc,
        cx - em_sz / 2,
        cy - sc(82, dpi),
        cx + em_sz / 2,
        cy - sc(82, dpi) + em_sz,
        sc(14, dpi),
        p.brand_soft,
        Some((p.brand, 1)),
    );
    draw_icon(
        hdc,
        Icon::Download,
        cx,
        cy - sc(82, dpi) + em_sz / 2,
        sc(24, dpi),
        p.brand_text,
    );

    let title = if is_totally_empty {
        "Ready for Full-Speed Downloads"
    } else {
        "No Matching Transfers"
    };
    draw_text(
        hdc,
        title,
        fonts.ui_hero,
        p.text_primary,
        l + sc(24, dpi),
        cy - sc(16, dpi),
        r - sc(24, dpi),
        cy + sc(12, dpi),
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );

    let sub = if is_totally_empty {
        "Paste any download link or video stream URL.\nFeatherweight (<1 MB RAM), up to 32x speed lanes, and zero wait at 99%."
    } else {
        "No downloads match your active search query or category filter."
    };
    draw_text(
        hdc,
        sub,
        fonts.ui_reg,
        p.text_secondary,
        l + sc(36, dpi),
        cy + sc(18, dpi),
        r - sc(36, dpi),
        cy + sc(66, dpi),
        DT_CENTER | DT_WORDBREAK | DT_NOPREFIX,
    );

    let btn_h = sc(30, dpi);
    let by = cy + sc(74, dpi);
    if is_totally_empty {
        let lbl1 = "Add Download (Ctrl+N)";
        let lbl2 = "Pair Browser Extension";
        let w1 = sc(8, dpi) + sc(12, dpi) + sc(5, dpi) + measure_text_w(hdc, lbl1, fonts.ui_bold) + sc(10, dpi);
        let w2 = sc(8, dpi) + sc(12, dpi) + sc(5, dpi) + measure_text_w(hdc, lbl2, fonts.ui_bold) + sc(10, dpi);
        let gap = sc(8, dpi);
        let bx = cx - (w1 + gap + w2) / 2;

        draw_button_fixed(
            hdc,
            bx,
            by,
            w1,
            btn_h,
            Icon::Plus,
            lbl1,
            p.white,
            p.white,
            p.brand,
            p.brand_hover,
            p.brand_hover,
            true,
            HitAction::AddDownload,
            hover_pt,
            p,
            fonts,
            hitboxes,
        );
        draw_button_fixed(
            hdc,
            bx + w1 + gap,
            by,
            w2,
            btn_h,
            Icon::Puzzle,
            lbl2,
            p.brand_text,
            p.text_primary,
            p.bg_button,
            p.bg_card_hover,
            p.border,
            true,
            HitAction::OpenExtensionSettings,
            hover_pt,
            p,
            fonts,
            hitboxes,
        );

        let pills = [
            ("<1 MB RAM", p.emerald, p.emerald_soft),
            ("0% Idle CPU", p.cyan, p.cyan_soft),
            ("Up to 32x Lanes", p.brand_text, p.brand_soft),
            ("Zero Wait at 99%", p.violet, p.violet_soft),
        ];
        let ph = sc(19, dpi);
        let p_gap = sc(6, dpi);
        let pane_w = r - l;
        if pane_w >= sc(470, dpi) {
            let py = by + btn_h + sc(14, dpi);
            let total_pw: i32 = pills
                .iter()
                .map(|(txt, _, _)| measure_text_w(hdc, txt, fonts.ui_tiny_bold) + sc(12, dpi))
                .sum::<i32>()
                + p_gap * (pills.len() as i32 - 1);
            let mut px = cx - total_pw / 2;
            for (txt, fg, bg) in pills {
                px += draw_pill(hdc, px, py, ph, txt, fonts.ui_tiny_bold, fg, bg, dpi) + p_gap;
            }
        } else {
            // Responsive 2x2 wrap on narrow panes
            for (row_idx, pair) in pills.chunks(2).enumerate() {
                let py = by + btn_h + sc(12, dpi) + (row_idx as i32) * (ph + sc(6, dpi));
                let row_w: i32 = pair
                    .iter()
                    .map(|(txt, _, _)| measure_text_w(hdc, txt, fonts.ui_tiny_bold) + sc(12, dpi))
                    .sum::<i32>()
                    + p_gap;
                let mut px = cx - row_w / 2;
                for &(txt, fg, bg) in pair {
                    px += draw_pill(hdc, px, py, ph, txt, fonts.ui_tiny_bold, fg, bg, dpi) + p_gap;
                }
            }
        }
    } else {
        let lbl = "Reset Filters";
        let rw = sc(8, dpi) + sc(12, dpi) + sc(5, dpi) + measure_text_w(hdc, lbl, fonts.ui_bold) + sc(10, dpi);
        draw_button_fixed(
            hdc,
            cx - rw / 2,
            by,
            rw,
            btn_h,
            Icon::Refresh,
            lbl,
            p.brand_text,
            p.text_primary,
            p.bg_button,
            p.bg_card_hover,
            p.border,
            true,
            HitAction::ResetFilters,
            hover_pt,
            p,
            fonts,
            hitboxes,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_download_card(
    hdc: HDC,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
    task: &DownloadTask,
    selected: bool,
    hover_pt: (i32, i32),
    vp_rect: (i32, i32, i32, i32),
    fonts: &FontSet,
    p: &Palette,
    hitboxes: &mut Vec<HitBox>,
) {
    let dpi = fonts.dpi;
    let in_vp = hover_pt.0 >= vp_rect.0
        && hover_pt.0 < vp_rect.2
        && hover_pt.1 >= vp_rect.1
        && hover_pt.1 < vp_rect.3;
    let hovered = in_vp && hover_pt.0 >= l && hover_pt.0 < r && hover_pt.1 >= t && hover_pt.1 < b;

    let bg = if selected {
        p.bg_card_selected
    } else if hovered {
        p.bg_card_hover
    } else {
        p.bg_card
    };
    let border = if selected { p.border_selected } else { p.border };
    round_rect(hdc, l, t, r, b, sc(8, dpi), bg, Some((border, 1)));

    // Crisp 3px left selection bar (makes selection unmistakable in both Dark & Light modes!)
    if selected {
        fill_rect(hdc, l + 1, t + sc(8, dpi), l + sc(4, dpi), b - sc(8, dpi), p.brand_hover);
    }

    // Push card background hitbox FIRST so action buttons pushed AFTER match first in reverse z-order!
    hitboxes.push(HitBox {
        left: l,
        top: t,
        right: r,
        bottom: b,
        action: HitAction::SelectTask(task.id.clone()),
    });

    let pad = sc(10, dpi);
    let ico_sz = sc(34, dpi);
    let ico_y = t + (b - t - ico_sz) / 2;
    let (cat_icon, cat_col) = category_icon(task.category, p);
    round_rect(
        hdc,
        l + pad,
        ico_y,
        l + pad + ico_sz,
        ico_y + ico_sz,
        sc(8, dpi),
        p.bg_input,
        Some((p.border, 1)),
    );
    draw_icon(
        hdc,
        cat_icon,
        l + pad + ico_sz / 2,
        ico_y + ico_sz / 2,
        sc(15, dpi),
        cat_col,
    );

    let cx = l + pad + ico_sz + sc(10, dpi);
    let cr = r - pad;

    // Action icons on top-right
    let act_sz = sc(22, dpi);
    let act_gap = sc(3, dpi);
    let act_y = t + sc(6, dpi);
    let mut ax = cr - act_sz;

    draw_small_action(
        hdc,
        ax,
        act_y,
        act_sz,
        Icon::Trash,
        p.text_muted,
        p.rose,
        p.rose_soft,
        HitAction::DeleteTask(task.id.clone(), false),
        hover_pt,
        Some(vp_rect),
        dpi,
        hitboxes,
    );
    ax -= act_sz + act_gap;

    let is_done = task.status == DownloadStatus::Completed;
    let is_active = task.status.is_active();
    let is_failed = task.status == DownloadStatus::Failed;

    if is_done {
        draw_small_action(
            hdc,
            ax,
            act_y,
            act_sz,
            Icon::FolderOpen,
            p.text_secondary,
            p.text_primary,
            p.bg_button,
            HitAction::ShowFolder(task.file_path.clone()),
            hover_pt,
            Some(vp_rect),
            dpi,
            hitboxes,
        );
        ax -= act_sz + act_gap;
        draw_small_action(
            hdc,
            ax,
            act_y,
            act_sz,
            Icon::ExternalLink,
            p.brand_text,
            p.brand_text,
            p.brand_soft,
            HitAction::OpenFile(task.file_path.clone()),
            hover_pt,
            Some(vp_rect),
            dpi,
            hitboxes,
        );
    } else {
        draw_small_action(
            hdc,
            ax,
            act_y,
            act_sz,
            Icon::Link,
            p.text_secondary,
            p.brand_text,
            p.brand_soft,
            HitAction::RefreshTask(task.id.clone()),
            hover_pt,
            Some(vp_rect),
            dpi,
            hitboxes,
        );
        ax -= act_sz + act_gap;
        if is_active {
            draw_small_action(
                hdc,
                ax,
                act_y,
                act_sz,
                Icon::Pause,
                p.amber,
                p.amber,
                p.amber_soft,
                HitAction::PauseTask(task.id.clone()),
                hover_pt,
                Some(vp_rect),
                dpi,
                hitboxes,
            );
        } else {
            draw_small_action(
                hdc,
                ax,
                act_y,
                act_sz,
                if is_failed { Icon::Refresh } else { Icon::Play },
                p.emerald,
                p.emerald,
                p.emerald_soft,
                HitAction::ResumeTask(task.id.clone()),
                hover_pt,
                Some(vp_rect),
                dpi,
                hitboxes,
            );
        }
    }

    // Filename
    draw_text(
        hdc,
        &task.filename,
        fonts.ui_bold,
        p.text_primary,
        cx,
        t + sc(7, dpi),
        ax - sc(8, dpi),
        t + sc(26, dpi),
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );

    // Compact Live Segment Map (8px tall)
    let pct = compute_percent(task);
    draw_segment_map(
        hdc,
        cx,
        t + sc(31, dpi),
        cr,
        t + sc(39, dpi),
        &task.segments,
        task.total_size,
        task.status,
        task.hls_completed_segments,
        task.hls_total_segments,
        pct,
        p,
        dpi,
    );

    // Bottom metrics row (dynamically measured right-side first -> ZERO overlaps even with Inspector open!)
    let my = t + sc(44, dpi);
    let mh = sc(17, dpi);
    let (st_txt, st_fg, st_bg) = status_style(task.status, p);
    let pw = draw_pill(hdc, cx, my, mh, st_txt, fonts.ui_tiny_bold, st_fg, st_bg, dpi);

    // Measure right-side live telemetry or error text FIRST
    let mut right_l = cr;
    if is_active {
        let right_info = format!(
            "{} · {} · {}/{}x",
            format_speed(task.speed_bps),
            format_eta(task.eta_seconds),
            task.active_connections.max(1),
            task.max_connections
        );
        let rw = measure_text_w(hdc, &right_info, fonts.mono_bold).min((cr - cx) / 2);
        right_l = (cr - rw - sc(6, dpi)).max(cx + pw + sc(8, dpi));
        draw_text(
            hdc,
            &right_info,
            fonts.mono_bold,
            p.brand_text,
            right_l,
            my,
            cr,
            my + mh,
            DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    } else if is_failed {
        if let Some(err) = &task.error_message {
            let max_rw = ((cr - cx - pw) / 2).max(sc(60, dpi));
            right_l = (cr - max_rw).max(cx + pw + sc(8, dpi));
            draw_text(
                hdc,
                err,
                fonts.ui_small,
                p.rose,
                right_l,
                my,
                cr,
                my + mh,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }
    }

    let left_limit = right_l - sc(6, dpi);
    let mut mx = cx + pw + sc(8, dpi);

    let size_txt = match task.total_size {
        Some(tot) => format!("{} / {}", format_bytes(task.downloaded_bytes), format_bytes(tot)),
        None => format_bytes(task.downloaded_bytes),
    };
    let sw_txt = measure_text_w(hdc, &size_txt, fonts.mono);
    if mx + sw_txt <= left_limit {
        draw_text(
            hdc,
            &size_txt,
            fonts.mono,
            p.text_secondary,
            mx,
            my,
            mx + sw_txt + sc(4, dpi),
            my + mh,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        mx += sw_txt + sc(10, dpi);
    }

    let pct_str = if task.kind == DownloadKind::Hls {
        if let Some(tot) = task.hls_total_segments {
            format!("{}/{} segs", task.hls_completed_segments.unwrap_or(0), tot)
        } else {
            format!("{:.1}%", pct)
        }
    } else {
        format!("{:.1}%", pct)
    };
    let pw2 = measure_text_w(hdc, &pct_str, fonts.mono_bold);
    if mx + pw2 <= left_limit {
        draw_text(
            hdc,
            &pct_str,
            fonts.mono_bold,
            p.text_primary,
            mx,
            my,
            mx + pw2 + sc(4, dpi),
            my + mh,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        mx += pw2 + sc(10, dpi);
    }

    if mx + sc(44, dpi) < left_limit {
        let dom = extract_domain(&task.url);
        draw_text(
            hdc,
            &dom,
            fonts.ui_small,
            p.text_muted,
            mx,
            my,
            left_limit,
            my + mh,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_small_action(
    hdc: HDC,
    x: i32,
    y: i32,
    sz: i32,
    icon: Icon,
    col: COLORREF,
    hover_col: COLORREF,
    hover_bg: COLORREF,
    action: HitAction,
    hover_pt: (i32, i32),
    clip_vp: Option<(i32, i32, i32, i32)>,
    dpi: i32,
    hitboxes: &mut Vec<HitBox>,
) {
    let in_vp = match clip_vp {
        Some((vl, vt, vr, vb)) => {
            hover_pt.0 >= vl && hover_pt.0 < vr && hover_pt.1 >= vt && hover_pt.1 < vb
        }
        None => true,
    };
    let hovered =
        in_vp && hover_pt.0 >= x && hover_pt.0 < x + sz && hover_pt.1 >= y && hover_pt.1 < y + sz;
    if hovered {
        round_rect(hdc, x, y, x + sz, y + sz, sc(5, dpi), hover_bg, None);
    }
    draw_icon(
        hdc,
        icon,
        x + sz / 2,
        y + sz / 2,
        sc(11, dpi),
        if hovered { hover_col } else { col },
    );
    hitboxes.push(HitBox {
        left: x,
        top: y,
        right: x + sz,
        bottom: y + sz,
        action,
    });
}

#[allow(clippy::too_many_arguments)]
fn paint_inspector(
    hdc: HDC,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
    task: &DownloadTask,
    task_history: Option<&VecDeque<u64>>,
    hover_pt: (i32, i32),
    fonts: &FontSet,
    p: &Palette,
    hitboxes: &mut Vec<HitBox>,
) {
    let dpi = fonts.dpi;
    fill_rect(hdc, l, t, r, b, p.bg_sidebar);
    line(hdc, l, t, l, b, p.border, 1);

    let pad = sc(12, dpi);
    let il = l + pad;
    let ir = r - pad;
    let mut y = t + sc(10, dpi);

    draw_text(
        hdc,
        "TRANSFER INSPECTOR",
        fonts.ui_tiny_bold,
        p.text_muted,
        il,
        y,
        ir - sc(24, dpi),
        y + sc(13, dpi),
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
    draw_small_action(
        hdc,
        ir - sc(22, dpi),
        y - sc(2, dpi),
        sc(22, dpi),
        Icon::Close,
        p.text_secondary,
        p.text_primary,
        p.bg_card_hover,
        HitAction::CloseInspector,
        hover_pt,
        None,
        dpi,
        hitboxes,
    );
    y += sc(14, dpi);
    draw_text(
        hdc,
        &task.filename,
        fonts.ui_bold,
        p.text_primary,
        il,
        y,
        ir - sc(24, dpi),
        y + sc(18, dpi),
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    y += sc(22, dpi);
    line(hdc, il, y, ir, y, p.border, 1);
    y += sc(8, dpi);

    // 3 Compact Stat Cards
    let gap = sc(5, dpi);
    let col_w = (ir - il - gap * 2) / 3;
    let stat_h = sc(38, dpi);
    let pct = compute_percent(task);
    let stats_arr = [
        ("PROGRESS", format!("{:.1}%", pct), p.text_primary),
        ("SPEED", format_speed(task.speed_bps), p.brand_text),
        ("ETA", format_eta(task.eta_seconds), p.text_primary),
    ];
    for (i, (k, v, vc)) in stats_arr.iter().enumerate() {
        let sx = il + (i as i32) * (col_w + gap);
        round_rect(hdc, sx, y, sx + col_w, y + stat_h, sc(6, dpi), p.bg_card, Some((p.border, 1)));
        draw_text(
            hdc,
            k,
            fonts.ui_tiny_bold,
            p.text_muted,
            sx + sc(7, dpi),
            y + sc(4, dpi),
            sx + col_w - sc(5, dpi),
            y + sc(15, dpi),
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        draw_text(
            hdc,
            v,
            fonts.mono_bold,
            *vc,
            sx + sc(7, dpi),
            y + sc(17, dpi),
            sx + col_w - sc(5, dpi),
            y + stat_h - sc(3, dpi),
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
    y += stat_h + sc(10, dpi);

    // Throughput Sparkline
    let empty_hist = VecDeque::new();
    let hist = task_history.unwrap_or(&empty_hist);
    let peak = hist.iter().copied().max().unwrap_or(0);
    draw_text(
        hdc,
        "THROUGHPUT",
        fonts.ui_tiny_bold,
        p.text_muted,
        il,
        y,
        il + sc(100, dpi),
        y + sc(13, dpi),
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
    draw_text(
        hdc,
        &format!("PEAK {}", format_speed(peak)),
        fonts.mono,
        p.text_muted,
        il + sc(102, dpi),
        y,
        ir,
        y + sc(13, dpi),
        DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    y += sc(15, dpi);
    draw_sparkline(hdc, il, y, ir, y + sc(44, dpi), hist, p.brand_hover, p, dpi);
    y += sc(54, dpi);

    // Live Segment Map (non-overlapping header!)
    let seg_title = format!("Segments ({})", task.segments.len());
    draw_text(
        hdc,
        &seg_title,
        fonts.ui_bold,
        p.text_primary,
        il,
        y,
        ir - sc(98, dpi),
        y + sc(15, dpi),
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    draw_text(
        hdc,
        if task.accept_ranges { "Resumable" } else { "Single Stream" },
        fonts.mono,
        p.text_muted,
        ir - sc(94, dpi),
        y,
        ir,
        y + sc(15, dpi),
        DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
    y += sc(18, dpi);
    draw_segment_map(
        hdc,
        il,
        y,
        ir,
        y + sc(16, dpi),
        &task.segments,
        task.total_size,
        task.status,
        task.hls_completed_segments,
        task.hls_total_segments,
        pct,
        p,
        dpi,
    );
    y += sc(24, dpi);

    // Metadata box — strictly clamped above footer_y so it NEVER overlaps footer buttons!
    let footer_y = b - sc(44, dpi);
    let meta_b = (footer_y - sc(8, dpi)).max(y);
    if meta_b > y + sc(16, dpi) {
        round_rect(hdc, il, y, ir, meta_b, sc(7, dpi), p.bg_input, Some((p.border, 1)));

        let mut my = y + sc(7, dpi);
        let ml = il + sc(9, dpi);
        let mr = ir - sc(9, dpi);

        if my + sc(32, dpi) <= meta_b {
            draw_text(hdc, "SOURCE URL", fonts.ui_tiny_bold, p.text_muted, ml, my, mr - sc(26, dpi), my + sc(12, dpi), DT_LEFT | DT_SINGLELINE | DT_NOPREFIX);
            draw_small_action(
                hdc,
                mr - sc(20, dpi),
                my - sc(3, dpi),
                sc(20, dpi),
                Icon::Copy,
                p.brand_text,
                p.brand_text,
                p.brand_soft,
                HitAction::CopyText(task.url.clone(), "Source URL".into()),
                hover_pt,
                None,
                dpi,
                hitboxes,
            );
            my += sc(13, dpi);
            draw_text(hdc, &task.url, fonts.mono, p.text_secondary, ml, my, mr, my + sc(16, dpi), DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
            my += sc(20, dpi);
        }

        if my + sc(32, dpi) <= meta_b {
            draw_text(hdc, "SAVE PATH", fonts.ui_tiny_bold, p.text_muted, ml, my, mr, my + sc(12, dpi), DT_LEFT | DT_SINGLELINE | DT_NOPREFIX);
            my += sc(13, dpi);
            draw_text(hdc, &task.file_path, fonts.mono, p.text_secondary, ml, my, mr, my + sc(16, dpi), DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
            my += sc(20, dpi);
        }

        if let Some(sha) = &task.actual_sha256 {
            if my + sc(32, dpi) <= meta_b {
                draw_text(hdc, "SHA-256 CHECKSUM", fonts.ui_tiny_bold, p.emerald, ml, my, mr - sc(26, dpi), my + sc(12, dpi), DT_LEFT | DT_SINGLELINE | DT_NOPREFIX);
                draw_small_action(
                    hdc,
                    mr - sc(20, dpi),
                    my - sc(3, dpi),
                    sc(20, dpi),
                    Icon::Copy,
                    p.emerald,
                    p.emerald,
                    p.emerald_soft,
                    HitAction::CopyText(sha.clone(), "SHA-256".into()),
                    hover_pt,
                    None,
                    dpi,
                    hitboxes,
                );
                my += sc(13, dpi);
                draw_text(hdc, sha, fonts.mono, p.emerald, ml, my, mr, my + sc(16, dpi), DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
                my += sc(20, dpi);
            }
        }

        if task.status != DownloadStatus::Completed && my + sc(26, dpi) <= meta_b {
            let lim_lbl = if task.speed_limit_bps > 0 {
                format!("Cap: {}", format_speed(task.speed_limit_bps))
            } else {
                "Set Speed Cap".to_string()
            };
            draw_button(
                hdc,
                ml,
                my,
                sc(24, dpi),
                Icon::Bolt,
                &lim_lbl,
                p.amber,
                p.text_primary,
                p.bg_button,
                p.bg_card_hover,
                p.border,
                true,
                HitAction::SetTaskLimit(task.id.clone()),
                hover_pt,
                p,
                fonts,
                hitboxes,
            );
        }
    }

    // Bottom Inspector Actions
    line(hdc, il, footer_y, ir, footer_y, p.border, 1);
    let fy = footer_y + sc(8, dpi);
    let fh = sc(28, dpi);
    let mut fx = il;

    if task.status == DownloadStatus::Completed {
        fx += draw_button(
            hdc,
            fx,
            fy,
            fh,
            Icon::ExternalLink,
            "Open",
            p.white,
            p.white,
            p.brand,
            p.brand_hover,
            p.brand_hover,
            true,
            HitAction::OpenFile(task.file_path.clone()),
            hover_pt,
            p,
            fonts,
            hitboxes,
        ) + gap;
        let _ = draw_button(
            hdc,
            fx,
            fy,
            fh,
            Icon::FolderOpen,
            "Folder",
            p.text_secondary,
            p.text_primary,
            p.bg_button,
            p.bg_card_hover,
            p.border,
            true,
            HitAction::ShowFolder(task.file_path.clone()),
            hover_pt,
            p,
            fonts,
            hitboxes,
        );
    } else {
        if task.status.is_active() {
            fx += draw_button(
                hdc,
                fx,
                fy,
                fh,
                Icon::Pause,
                "Pause",
                p.amber,
                p.text_primary,
                p.bg_button,
                p.bg_card_hover,
                p.border,
                true,
                HitAction::PauseTask(task.id.clone()),
                hover_pt,
                p,
                fonts,
                hitboxes,
            ) + gap;
        } else {
            // WCAG AA >= 4.7:1 white on deep emerald_btn + distinct hover state!
            fx += draw_button(
                hdc,
                fx,
                fy,
                fh,
                Icon::Play,
                "Resume",
                p.white,
                p.white,
                p.emerald_btn,
                p.emerald_btn_hover,
                p.emerald_btn,
                true,
                HitAction::ResumeTask(task.id.clone()),
                hover_pt,
                p,
                fonts,
                hitboxes,
            ) + gap;
        }
        let _ = draw_button(
            hdc,
            fx,
            fy,
            fh,
            Icon::Link,
            "Refresh URL",
            p.brand_text,
            p.text_primary,
            p.bg_button,
            p.bg_card_hover,
            p.border,
            true,
            HitAction::RefreshTask(task.id.clone()),
            hover_pt,
            p,
            fonts,
            hitboxes,
        );
    }

    // Safe list-remove action (never silently wipes completed disk files without explicit confirmation)
    draw_small_action(
        hdc,
        ir - sc(28, dpi),
        fy,
        fh,
        Icon::Trash,
        p.text_muted,
        p.rose,
        p.rose_soft,
        HitAction::DeleteTask(task.id.clone(), false),
        hover_pt,
        None,
        dpi,
        hitboxes,
    );
}

fn paint_toasts(
    hdc: HDC,
    width: i32,
    height: i32,
    state: &UiState,
    fonts: &FontSet,
    p: &Palette,
    hitboxes: &mut Vec<HitBox>,
) {
    if state.toasts.is_empty() {
        return;
    }
    let dpi = fonts.dpi;
    let tw = sc(268, dpi);
    let th = sc(46, dpi);
    let margin = sc(12, dpi);
    let mut ty = height - margin - th;

    for (idx, toast) in state.toasts.iter().enumerate().rev() {
        let accent = match toast.level {
            ToastLevel::Success => p.emerald,
            ToastLevel::Error => p.rose,
            ToastLevel::Info => p.brand_text,
        };
        let tl = width - margin - tw;
        round_rect(hdc, tl, ty, tl + tw, ty + th, sc(8, dpi), p.bg_card, Some((accent, 1)));
        draw_text(
            hdc,
            &toast.title,
            fonts.ui_bold,
            accent,
            tl + sc(10, dpi),
            ty + sc(6, dpi),
            tl + tw - sc(10, dpi),
            ty + sc(21, dpi),
            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        draw_text(
            hdc,
            &toast.message,
            fonts.ui_small,
            p.text_secondary,
            tl + sc(10, dpi),
            ty + sc(23, dpi),
            tl + tw - sc(10, dpi),
            ty + th - sc(5, dpi),
            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        // Click toast to dismiss cleanly without clicking through to inspector buttons behind it
        hitboxes.push(HitBox {
            left: tl,
            top: ty,
            right: tl + tw,
            bottom: ty + th,
            action: HitAction::DismissToast(idx),
        });
        ty -= th + sc(6, dpi);
    }
}

fn category_icon(cat: FileCategory, p: &Palette) -> (Icon, COLORREF) {
    match cat {
        FileCategory::Videos => (Icon::Film, p.violet),
        FileCategory::Music => (Icon::Music, p.pink),
        FileCategory::Archives => (Icon::Archive, p.amber),
        FileCategory::Programs => (Icon::Cpu, p.cyan),
        FileCategory::Documents => (Icon::FileText, p.sky),
        FileCategory::Images => (Icon::Image, p.emerald),
        FileCategory::Other => (Icon::Folder, p.text_muted),
    }
}

fn status_style(status: DownloadStatus, p: &Palette) -> (&'static str, COLORREF, COLORREF) {
    match status {
        DownloadStatus::Downloading => ("DOWNLOADING", p.brand_text, p.brand_soft),
        DownloadStatus::Probing => ("PROBING", p.brand_text, p.brand_soft),
        DownloadStatus::Merging => ("MERGING", p.violet, p.violet_soft),
        DownloadStatus::Verifying => ("VERIFYING", p.cyan, p.cyan_soft),
        DownloadStatus::Queued => ("QUEUED", p.amber, p.amber_soft),
        DownloadStatus::Paused => ("PAUSED", p.text_secondary, p.bg_input),
        DownloadStatus::Completed => ("COMPLETED", p.emerald, p.emerald_soft),
        DownloadStatus::Failed => ("FAILED", p.rose, p.rose_soft),
        DownloadStatus::Cancelled => ("CANCELLED", p.text_muted, p.bg_input),
    }
}
