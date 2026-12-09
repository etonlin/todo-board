//! Per-pixel premultiplied BGRA, with GDI only rasterizing an antialiased Unicode text mask.
use crate::{
    codex::{Agent, Status},
    model::Theme,
};
use std::{ffi::c_void, ptr::null_mut, slice};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT, SIZE},
    Graphics::Gdi::*,
    UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow},
};

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
#[derive(Clone, Copy)]
pub struct Ink(pub u8, pub u8, pub u8, pub u8);
impl Ink {
    fn packed(self) -> u32 {
        let Self(r, g, b, a) = self;
        let p = |v| (u32::from(v) * u32::from(a) + 127) / 255;
        u32::from(a) << 24 | p(r) << 16 | p(g) << 8 | p(b)
    }
}
#[derive(Clone, Copy)]
pub struct Palette {
    pub panel: Ink,
    pub ink: Ink,
    pub muted: Ink,
    pub hover: Ink,
    pub divider: Ink,
    pub active: Ink,
    red: Ink,
    green: Ink,
    green_rim: Ink,
    green_check: Ink,
    gray: Ink,
    agent_blue: Ink,
    agent_coral: Ink,
}
impl Palette {
    pub fn for_theme(theme: Theme) -> Self {
        match theme {
            Theme::Glass => Self {
                panel: Ink(237, 249, 244, 222),
                ink: Ink(18, 44, 37, 255),
                muted: Ink(49, 79, 69, 255),
                hover: Ink(42, 110, 87, 30),
                divider: Ink(56, 98, 85, 64),
                active: Ink(44, 124, 97, 56),
                red: Ink(193, 41, 54, 255),
                green: Ink(0, 110, 53, 255),
                green_rim: Ink(0, 55, 32, 255),
                green_check: Ink(255, 255, 255, 255),
                gray: Ink(91, 105, 109, 255),
                agent_blue: Ink(22, 81, 175, 255),
                agent_coral: Ink(160, 64, 43, 255),
            },
            Theme::Graphite => Self {
                panel: Ink(25, 32, 41, 233),
                ink: Ink(244, 242, 235, 255),
                muted: Ink(203, 211, 215, 255),
                hover: Ink(236, 238, 245, 32),
                divider: Ink(201, 206, 220, 57),
                active: Ink(243, 183, 106, 68),
                red: Ink(255, 104, 110, 255),
                green: Ink(118, 248, 150, 255),
                green_rim: Ink(22, 96, 58, 255),
                green_check: Ink(12, 46, 28, 255),
                gray: Ink(165, 177, 188, 255),
                agent_blue: Ink(124, 181, 255, 255),
                agent_coral: Ink(248, 155, 123, 255),
            },
        }
    }
}

struct Dib {
    dc: HDC,
    handle: HBITMAP,
    old: HGDIOBJ,
    ptr: *mut u32,
    len: usize,
}
impl Dib {
    fn new(w: i32, h: i32) -> Option<Self> {
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w;
            info.bmiHeader.biHeight = -h;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let mut raw: *mut c_void = null_mut();
            let handle = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut raw, null_mut(), 0);
            if handle.is_null() || raw.is_null() {
                if !handle.is_null() {
                    DeleteObject(handle);
                }
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, handle);
            if old.is_null() {
                DeleteObject(handle);
                DeleteDC(dc);
                return None;
            }
            Some(Self {
                dc,
                handle,
                old,
                ptr: raw.cast(),
                len: (w as usize) * (h as usize),
            })
        }
    }
    fn data(&mut self) -> &mut [u32] {
        unsafe { slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}
impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.handle);
            DeleteDC(self.dc);
        }
    }
}

fn over(dst: u32, src: u32) -> u32 {
    let a = src >> 24;
    if a == 255 {
        return src;
    }
    if a == 0 {
        return dst;
    }
    let inv = 255 - a;
    let chan =
        |shift: u32| (((src >> shift) & 255) + (((dst >> shift) & 255) * inv + 127) / 255) << shift;
    chan(24) | chan(16) | chan(8) | chan(0)
}

pub struct Canvas {
    dib: Dib,
    mask: Dib,
    w: i32,
    h: i32,
    font: HFONT,
}
impl Canvas {
    pub fn new(w: i32, h: i32, font_px: i32) -> Option<Self> {
        let mut dib = Dib::new(w, h)?;
        let mut mask = Dib::new(w, h)?;
        dib.data().fill(0);
        mask.data().fill(0);
        let family = wide("Microsoft YaHei UI");
        let font = unsafe {
            CreateFontW(
                -font_px,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                ANTIALIASED_QUALITY as u32,
                0,
                family.as_ptr(),
            )
        };
        Some(Self {
            dib,
            mask,
            w,
            h,
            font,
        })
    }
    pub fn panel(&mut self, radius: i32, fill: Ink) {
        let (w, h) = (self.w, self.h);
        let r = radius.min(w / 2).min(h / 2);
        let width = w as usize;
        let data = self.dib.data();
        let fill = fill.packed();
        let coverage = |pixel: u32, coverage: f32| {
            let scale =
                |shift| ((((pixel >> shift) & 255u32) as f32 * coverage + 0.5) as u32) << shift;
            scale(24) | scale(16) | scale(8) | scale(0)
        };
        for (y, row) in data.chunks_exact_mut(width).enumerate() {
            let y = y as i32;
            let dy = y.min(h - 1 - y);
            if dy >= r {
                row.fill(fill);
                continue;
            }
            for (x, pixel) in row.iter_mut().enumerate() {
                let x = x as i32;
                let dx = x.min(w - 1 - x);
                if dx < r && dy < r {
                    let x = (r - dx) as f32 - 0.5;
                    let y = (r - dy) as f32 - 0.5;
                    let distance = (x * x + y * y).sqrt();
                    *pixel = coverage(fill, (r as f32 + 0.5 - distance).clamp(0.0, 1.0));
                } else {
                    *pixel = fill;
                }
            }
        }
    }
    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, ink: Ink) {
        let p = ink.packed();
        let pitch = self.w as usize;
        let (x, right) = (
            x.clamp(0, self.w) as usize,
            (x + w).clamp(0, self.w) as usize,
        );
        if x >= right {
            return;
        }
        let hcap = self.h;
        let d = self.dib.data();
        for row in y.max(0)..(y + h).min(hcap) {
            for v in &mut d[row as usize * pitch + x..row as usize * pitch + right] {
                *v = over(*v, p);
            }
        }
    }
    pub fn dot(&mut self, x: i32, y: i32, r: i32, ink: Ink) {
        let p = ink.packed();
        let pitch = self.w as usize;
        let d = self.dib.data();
        for yy in (y - r).max(0)..=(y + r).min(self.h - 1) {
            for xx in (x - r).max(0)..=(x + r).min(self.w - 1) {
                if (xx - x) * (xx - x) + (yy - y) * (yy - y) <= r * r {
                    let v = &mut d[yy as usize * pitch + xx as usize];
                    *v = over(*v, p);
                }
            }
        }
    }
    pub fn status_dot(
        &mut self,
        center: POINT,
        radius: i32,
        finished_radius: i32,
        status: Status,
        p: Palette,
    ) {
        let POINT { x, y } = center;
        match status {
            Status::Running => self.dot(x, y, radius, p.red),
            Status::Unknown => self.dot(x, y, radius, p.gray),
            Status::Finished => {
                self.dot(x, y, finished_radius, p.green_rim);
                self.dot(
                    x,
                    y,
                    finished_radius - (finished_radius / 5).max(1),
                    p.green,
                );
                self.stroke_mark(
                    center,
                    finished_radius * 3 / 2,
                    1.9,
                    &[&[(2.4, 6.2), (5.0, 8.9), (9.9, 3.5)]],
                    p.green_check,
                );
            }
        }
    }

    pub fn agent_icon(&mut self, center: POINT, size: i32, agent: Agent, p: Palette) {
        // Recognizable source marks without system emoji, downloaded assets, or a font dependency.
        let (paths, ink, weight): (&[&[(f32, f32)]], Ink, f32) = match agent {
            Agent::Gpt => (
                &[
                    &[
                        (2.8, 4.3),
                        (3.1, 2.0),
                        (4.6, 1.1),
                        (6.4, 1.2),
                        (8.3, 3.9),
                        (6.0, 5.3),
                    ],
                    &[
                        (6.4, 1.2),
                        (8.6, 1.2),
                        (10.0, 2.3),
                        (10.2, 4.2),
                        (8.9, 6.9),
                        (6.5, 5.5),
                    ],
                    &[
                        (10.2, 4.2),
                        (11.1, 6.0),
                        (10.7, 8.0),
                        (9.2, 9.0),
                        (6.2, 9.0),
                        (6.2, 6.7),
                    ],
                    &[
                        (9.2, 9.0),
                        (7.9, 10.8),
                        (6.0, 11.2),
                        (4.4, 10.2),
                        (3.2, 7.8),
                        (5.4, 6.6),
                    ],
                    &[
                        (4.4, 10.2),
                        (2.5, 9.7),
                        (1.4, 8.3),
                        (1.6, 6.4),
                        (3.0, 4.4),
                        (5.4, 5.8),
                    ],
                    &[(1.6, 6.4), (1.0, 4.8), (1.7, 3.1), (3.1, 2.0)],
                ],
                p.ink,
                1.0,
            ),
            Agent::Dsh => (
                &[
                    &[
                        (0.9, 5.9),
                        (2.7, 4.5),
                        (4.8, 4.0),
                        (6.6, 4.5),
                        (8.6, 6.0),
                        (10.8, 4.1),
                        (10.6, 6.1),
                        (11.3, 6.8),
                        (8.7, 7.0),
                        (7.2, 9.1),
                        (5.0, 9.7),
                        (2.9, 9.0),
                        (1.3, 7.3),
                        (0.9, 5.9),
                    ],
                    &[(3.1, 6.1), (3.3, 6.1)],
                    &[(4.2, 2.4), (4.9, 1.6), (5.7, 1.6)],
                ],
                p.agent_blue,
                1.15,
            ),
            Agent::Claude => (
                &[
                    &[(6.1, 6.1), (6.5, 1.0)],
                    &[(6.1, 6.1), (10.1, 2.5)],
                    &[(6.1, 6.1), (11.3, 5.3)],
                    &[(6.1, 6.1), (10.7, 8.0)],
                    &[(6.1, 6.1), (8.1, 10.7)],
                    &[(6.1, 6.1), (5.1, 11.0)],
                    &[(6.1, 6.1), (2.4, 9.3)],
                    &[(6.1, 6.1), (0.7, 6.9)],
                    &[(6.1, 6.1), (1.2, 4.1)],
                    &[(6.1, 6.1), (3.5, 1.9)],
                ],
                p.agent_coral,
                1.25,
            ),
        };
        self.stroke_mark(center, size, weight, paths, ink);
    }

    // Marks share a 12×12 grid; sample the nearest stroke for antialiasing at noninteger DPI.
    fn stroke_mark(
        &mut self,
        center: POINT,
        size: i32,
        weight: f32,
        paths: &[&[(f32, f32)]],
        ink: Ink,
    ) {
        let left = center.x - size / 2;
        let top = center.y - size / 2;
        let side = size as f32 / 12.0;
        let half = weight * side / 2.0;
        let width = self.w as usize;
        let pixels = self.dib.data();
        for y in top.max(0)..(top + size).min(self.h) {
            for x in left.max(0)..(left + size).min(self.w) {
                let sample = ((x - left) as f32 + 0.5, (y - top) as f32 + 0.5);
                let mut nearest = f32::INFINITY;
                for path in paths {
                    for pair in path.windows(2) {
                        let start = (pair[0].0 * side, pair[0].1 * side);
                        let dx = pair[1].0.mul_add(side, -start.0);
                        let dy = pair[1].1.mul_add(side, -start.1);
                        let px = sample.0 - start.0;
                        let py = sample.1 - start.1;
                        let t = ((px * dx + py * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                        nearest = nearest.min((px - dx * t).powi(2) + (py - dy * t).powi(2));
                    }
                }
                let coverage = (half + 0.5 - nearest.sqrt()).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    let pixel = &mut pixels[y as usize * width + x as usize];
                    let alpha = (f32::from(ink.3) * coverage).round() as u8;
                    *pixel = over(*pixel, Ink(ink.0, ink.1, ink.2, alpha).packed());
                }
            }
        }
    }

    pub fn text(&mut self, text: &str, mut bounds: RECT, ink: Ink) {
        bounds.left = bounds.left.max(0);
        bounds.top = bounds.top.max(0);
        bounds.right = bounds.right.min(self.w);
        bounds.bottom = bounds.bottom.min(self.h);
        if bounds.right <= bounds.left || bounds.bottom <= bounds.top {
            return;
        }
        let mut s = wide(text);
        let mut draw = bounds;
        unsafe {
            let dc = self.mask.dc;
            let f = if self.font.is_null() {
                null_mut()
            } else {
                SelectObject(dc, self.font)
            };
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00ff_ffff);
            DrawTextW(
                dc,
                s.as_mut_ptr(),
                s.len() as i32 - 1,
                &mut draw,
                DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            if !f.is_null() {
                SelectObject(dc, f);
            }
            GdiFlush();
        }
        self.blend_mask(bounds, ink);
    }
    pub fn text_metrics(&self, text: &[u16]) -> (i32, Vec<i32>) {
        let mut metrics = TEXTMETRICW::default();
        let mut advances = vec![0; text.len() + 1];
        unsafe {
            let dc = self.mask.dc;
            let previous = SelectObject(dc, self.font);
            GetTextMetricsW(dc, &mut metrics);
            if !text.is_empty() {
                GetTextExtentExPointW(
                    dc,
                    text.as_ptr(),
                    text.len() as i32,
                    i32::MAX,
                    null_mut(),
                    advances[1..].as_mut_ptr(),
                    &mut SIZE::default(),
                );
            }
            if !previous.is_null() {
                SelectObject(dc, previous);
            }
        }
        (metrics.tmHeight.max(1), advances)
    }
    pub fn inline_text(&mut self, text: &[u16], origin: POINT, bounds: RECT, ink: Ink) {
        if text.is_empty() || bounds.right <= bounds.left || bounds.bottom <= bounds.top {
            return;
        }
        unsafe {
            let dc = self.mask.dc;
            let previous = SelectObject(dc, self.font);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00ff_ffff);
            ExtTextOutW(
                dc,
                origin.x,
                origin.y,
                ETO_CLIPPED,
                &bounds,
                text.as_ptr(),
                text.len() as u32,
                std::ptr::null(),
            );
            if !previous.is_null() {
                SelectObject(dc, previous);
            }
            GdiFlush();
        }
        self.blend_mask(bounds, ink);
    }
    fn blend_mask(&mut self, bounds: RECT, ink: Ink) {
        let w = self.w as usize;
        let mask = self.mask.data();
        let d = self.dib.data();
        for y in bounds.top as usize..bounds.bottom as usize {
            for x in bounds.left as usize..bounds.right as usize {
                let i = y * w + x;
                let p = std::mem::take(&mut mask[i]);
                let coverage = (p & 255).max((p >> 8) & 255).max((p >> 16) & 255);
                if coverage > 0 {
                    d[i] = over(
                        d[i],
                        Ink(
                            ink.0,
                            ink.1,
                            ink.2,
                            ((u32::from(ink.3) * coverage + 127) / 255) as u8,
                        )
                        .packed(),
                    );
                }
            }
        }
    }
    pub fn show(&self, hwnd: HWND, x: i32, y: i32) -> bool {
        let point = POINT { x, y };
        let zero = POINT::default();
        let size = SIZE {
            cx: self.w,
            cy: self.h,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            UpdateLayeredWindow(
                hwnd,
                null_mut(),
                &point,
                &size,
                self.dib.dc,
                &zero,
                0,
                &blend,
                ULW_ALPHA,
            ) != 0
        }
    }
}
impl Drop for Canvas {
    fn drop(&mut self) {
        if !self.font.is_null() {
            unsafe {
                DeleteObject(self.font);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn panel_has_no_outline_and_keeps_transparent_corners() {
        let mut c = Canvas::new(60, 44, 14).expect("DIB");
        for theme in [Theme::Glass, Theme::Graphite] {
            let fill = Palette::for_theme(theme).panel;
            c.panel(11, fill);
            let data = c.dib.data();
            for corner in [0, 59, 43 * 60, 44 * 60 - 1] {
                assert_eq!(data[corner], 0);
            }
            for edge_or_center in [30, 43 * 60 + 30, 22 * 60, 22 * 60 + 59, 22 * 60 + 30] {
                assert_eq!(data[edge_or_center], fill.packed());
            }
            assert!((1..fill.3).contains(&((data[2 * 60 + 3] >> 24) as u8)));
        }
    }
    #[test]
    fn conversation_marks_distinguish_sources_and_draw_a_check_in_both_themes() {
        let mut c = Canvas::new(80, 32, 14).expect("DIB");
        let center = POINT { x: 18, y: 16 };
        let icon_center = POINT { x: 40, y: 16 };
        for theme in [Theme::Glass, Theme::Graphite] {
            let p = Palette::for_theme(theme);
            c.panel(8, p.panel);
            c.status_dot(center, 4, 6, Status::Finished, p);
            let status_pixels: Vec<_> = c
                .dib
                .data()
                .chunks_exact(80)
                .skip(10)
                .take(12)
                .flat_map(|row| &row[12..24])
                .copied()
                .collect();
            assert!(status_pixels.contains(&p.green.packed()));
            assert!(status_pixels.contains(&p.green_rim.packed()));
            assert!(
                status_pixels.iter().any(|&pixel| {
                    let green = ((pixel >> 8) & 255) as i16;
                    (green - i16::from(p.green_check.1)).abs() < 35
                }),
                "completed mark must have a visible check"
            );
            c.panel(8, p.panel);
            c.status_dot(center, 4, 6, Status::Unknown, p);
            assert_eq!(c.dib.data()[16 * 80 + 18], p.gray.packed());
            let mut shapes = Vec::new();
            for agent in [Agent::Gpt, Agent::Dsh, Agent::Claude] {
                c.panel(8, p.panel);
                c.agent_icon(icon_center, 13, agent, p);
                let shape: Vec<_> = c
                    .dib
                    .data()
                    .chunks_exact(80)
                    .skip(10)
                    .take(13)
                    .flat_map(|row| &row[34..47])
                    .map(|&pixel| pixel != p.panel.packed())
                    .collect();
                assert!(shape.iter().filter(|&&visible| visible).count() > 20);
                assert!(!shapes.contains(&shape));
                shapes.push(shape);
            }
        }
    }

    #[test]
    fn opaque_marks_remain_opaque_over_panel() {
        let base = Ink(30, 60, 100, 170).packed();
        assert_eq!(base >> 24, 170);
        assert_eq!(over(base, Ink(245, 240, 220, 255).packed()), 0xfff5f0dc);
        let mixed = over(base, Ink(255, 255, 255, 80).packed());
        assert!(mixed >> 24 > 170 && mixed >> 24 < 255);
    }
}
