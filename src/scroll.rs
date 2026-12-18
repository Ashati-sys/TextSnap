//! Scrolling capture: after the user starts a rectangle and scrolls (mouse wheel, or by
//! pushing the mouse against the bottom of the screen), we keep taking pictures of the
//! selected columns while the page moves, work out how far it moved between pictures,
//! and glue the new rows onto one tall image. Releasing the mouse button finishes.

use device_query::{DeviceQuery, DeviceState, Keycode};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// Where and what to capture, in the monitor's physical pixels.
#[derive(Debug, Clone, Copy)]
pub struct Params {
    /// Any point on the monitor (global coordinates), used to find it again.
    pub monitor_point: (i32, i32),
    /// Left edge and width of the selection, relative to the monitor.
    pub x: u32,
    pub width: u32,
    /// Top of the selection, relative to the monitor.
    pub top: u32,
    /// The user started scrolling with the wheel (so scroll once for them right away).
    pub wheel_first: bool,
}

const FRAME_INTERVAL: Duration = Duration::from_millis(45);
const AUTO_SCROLL_INTERVAL: Duration = Duration::from_millis(70);
const MAX_BYTES: usize = 400 * 1024 * 1024;

pub const CANCELLED: &str = "Capture cancelled.";

/// Run the whole scrolling session. Blocks until the left mouse button is released.
/// Returns straight RGBA pixels, width and height.
pub fn run(p: Params) -> Result<(Vec<u8>, u32, u32), String> {
    let monitor = xcap::Monitor::from_point(p.monitor_point.0, p.monitor_point.1)
        .map_err(|e| format!("Could not capture the screen: {e}"))?;
    let mon_x = monitor.x().unwrap_or(0);
    let mon_y = monitor.y().unwrap_or(0);
    let mon_w = monitor.width().map_err(|e| e.to_string())?;
    let h = monitor.height().map_err(|e| e.to_string())?;
    let x = p.x.min(mon_w.saturating_sub(1));
    let w = p.width.clamp(1, mon_w - x);
    let capture = || -> Result<Frame, String> {
        monitor
            .capture_region(x, 0, w, h)
            .map(|img| Frame::new(img.into_raw(), w as usize, h as usize))
            .map_err(|e| format!("Could not capture the screen: {e}"))
    };

    // Point inside the selection where wheel events are sent.
    let wheel_at = (mon_x + (x + w / 2) as i32, mon_y + (h / 2) as i32);
    let edge_zone = ((h as f32) * 0.06).max(24.0) as i32;
    let max_rows = (MAX_BYTES / (w as usize * 4)).min(60_000);

    let device = DeviceState::new();
    // Let the selection overlay disappear and the page get the focus back.
    sleep(Duration::from_millis(150));

    let mut st = Stitcher::new(capture()?, p.top as usize);
    if p.wheel_first {
        wheel_down(wheel_at);
    }
    let mut last_wheel = Instant::now();
    let mut cursor_y;

    loop {
        let mouse = device.get_mouse();
        let held = mouse.button_pressed.get(1).copied().unwrap_or(false);
        cursor_y = (mouse.coords.1 - mon_y).clamp(0, h as i32);
        if device.get_keys().contains(&Keycode::Escape) {
            return Err(CANCELLED.into());
        }

        st.push(capture()?);

        if !held || st.rows() >= max_rows {
            break;
        }
        if cursor_y >= h as i32 - edge_zone && last_wheel.elapsed() >= AUTO_SCROLL_INTERVAL {
            wheel_down(wheel_at);
            last_wheel = Instant::now();
        }
        sleep(FRAME_INTERVAL);
    }

    // One last look once the page has settled.
    sleep(Duration::from_millis(120));
    st.push(capture()?);
    st.finish(cursor_y.max(0) as usize)
}

/// Scroll the page under `at` down by one notch.
#[cfg(windows)]
fn wheel_down(at: (i32, i32)) {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_MOUSEWHEEL, WindowFromPoint};
    unsafe {
        let hwnd = WindowFromPoint(POINT { x: at.0, y: at.1 });
        if hwnd.is_null() {
            return;
        }
        let delta: i16 = -120; // one notch towards the user = down
        let wparam = ((delta as u16 as usize) << 16) as usize;
        let lparam = ((((at.1 as i16 as u16) as u32) << 16) | (at.0 as i16 as u16) as u32) as i32 as isize;
        PostMessageW(hwnd, WM_MOUSEWHEEL, wparam, lparam);
    }
}

#[cfg(not(windows))]
fn wheel_down(_at: (i32, i32)) {
    use enigo::{Axis, Enigo, Mouse, Settings};
    if let Ok(mut e) = Enigo::new(&Settings::default()) {
        let _ = e.scroll(1, Axis::Vertical);
    }
}

// ------------------------------------------------------------------------------------------
// Stitching
// ------------------------------------------------------------------------------------------

pub struct Frame {
    px: Vec<u8>,
    w: usize,
    h: usize,
    /// Hash of each row (ignoring the outer columns, where scrollbars live).
    hash: Vec<u64>,
    /// Row has some detail (not a flat colour), so it is useful for matching.
    info: Vec<bool>,
}

impl Frame {
    pub fn new(px: Vec<u8>, w: usize, h: usize) -> Frame {
        let margin = if w > 200 { 32 } else { 0 };
        let mut hash = Vec::with_capacity(h);
        let mut info = Vec::with_capacity(h);
        for y in 0..h {
            let row = &px[(y * w + margin) * 4..(y * w + w - margin) * 4];
            let mut hv: u64 = 0xcbf2_9ce4_8422_2325;
            let first = u32::from_le_bytes([row[0], row[1], row[2], row[3]]);
            let mut varied = false;
            for c in row.chunks_exact(4) {
                let v = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                varied |= v != first;
                hv = (hv ^ v as u64).wrapping_mul(0x0000_0100_0000_01b3);
            }
            hash.push(hv);
            info.push(varied);
        }
        Frame { px, w, h, hash, info }
    }

    fn row(&self, y: usize) -> &[u8] {
        &self.px[y * self.w * 4..(y + 1) * self.w * 4]
    }
}

pub struct Stitcher {
    prev: Frame,
    /// Selection top in the first frame (content row where the result starts).
    top: usize,
    /// How far the content has scrolled since the first frame, in rows.
    offset: usize,
    /// Rows of the result, starting at content row `top`.
    canvas: Vec<u8>,
    /// Content row just past the last row in `canvas` (0 = nothing yet).
    canvas_end: usize,
    /// Screen row where the scrolling part of the page ends (below it: taskbar,
    /// sticky footers...). Measured from rows that actually moved with the page.
    viewport_bottom: usize,
    started: bool,
}

impl Stitcher {
    pub fn new(first: Frame, top: usize) -> Stitcher {
        let top = top.min(first.h.saturating_sub(1));
        let first_h = first.h;
        Stitcher {
            prev: first,
            top,
            offset: 0,
            canvas: Vec::new(),
            canvas_end: 0,
            viewport_bottom: first_h,
            started: false,
        }
    }

    /// Number of rows collected so far.
    pub fn rows(&self) -> usize {
        self.canvas_end.saturating_sub(self.top)
    }

    pub fn push(&mut self, frame: Frame) {
        let h = self.prev.h.min(frame.h);
        if self.prev.hash[..h] == frame.hash[..h] {
            return; // nothing moved
        }
        // Rows that did not change at the same place: sticky headers, footers, taskbar.
        let top_fixed = (0..h).take_while(|&y| self.prev.hash[y] == frame.hash[y]).count();
        let bottom_fixed = (0..h)
            .rev()
            .take_while(|&y| y >= top_fixed && self.prev.hash[y] == frame.hash[y])
            .count();
        let band = top_fixed..h - bottom_fixed;

        match find_shift(&self.prev, &frame, band.clone()) {
            Some(dy) => {
                // The page's scrolling area ends just below the last row that moved with the
                // page. Anything under it (the taskbar, even while the mouse hovers over it and
                // changes it, or a sticky footer) is never glued into the result.
                let last_moved = (band.start..band.end - dy)
                    .rev()
                    .find(|&y| frame.info[y] && self.prev.hash[y + dy] == frame.hash[y]);
                let Some(last_moved) = last_moved else {
                    self.prev = frame;
                    return;
                };
                let vb = (last_moved + dy + 1).min(h);
                if !self.started {
                    // First movement: keep the first frame from the selection top down to
                    // the bottom of the scrolling area.
                    self.started = true;
                    let end = vb.max(self.top + 1);
                    for y in self.top..end {
                        self.canvas.extend_from_slice(self.prev.row(y));
                    }
                    self.canvas_end = end;
                }
                self.viewport_bottom = vb;
                self.offset += dy;
                // Append the rows that just scrolled into view.
                let from = self.canvas_end.saturating_sub(self.offset);
                for y in from..vb {
                    self.canvas.extend_from_slice(frame.row(y));
                }
                self.canvas_end = self.canvas_end.max(self.offset + vb);
                self.prev = frame;
            }
            None => {
                // Something changed (animation, hover effect...) but the page did not scroll.
                self.prev = frame;
            }
        }
    }

    /// Finish at screen row `cursor_y` of the latest frame.
    pub fn finish(mut self, cursor_y: usize) -> Result<(Vec<u8>, u32, u32), String> {
        let w = self.prev.w;
        let h = self.prev.h;
        if !self.started {
            // Never scrolled: a plain rectangle from the latest frame.
            let end = cursor_y.min(h);
            if end <= self.top + 2 {
                return Err(CANCELLED.into());
            }
            let mut out = Vec::with_capacity((end - self.top) * w * 4);
            for y in self.top..end {
                out.extend_from_slice(self.prev.row(y));
            }
            return Ok((out, w as u32, (end - self.top) as u32));
        }
        let screen_end = cursor_y.min(self.viewport_bottom);
        let end = self.offset + screen_end;
        if end > self.canvas_end {
            for y in self.canvas_end - self.offset..screen_end {
                self.canvas.extend_from_slice(self.prev.row(y));
            }
            self.canvas_end = end;
        }
        let rows = end.saturating_sub(self.top).min(self.canvas.len() / (w * 4));
        if rows < 3 {
            return Err(CANCELLED.into());
        }
        self.canvas.truncate(rows * w * 4);
        Ok((self.canvas, w as u32, rows as u32))
    }
}

/// How many rows did the content move up between `a` and `b`?
/// (row y of `b` shows what row y+dy of `a` showed)
fn find_shift(a: &Frame, b: &Frame, band: std::ops::Range<usize>) -> Option<usize> {
    let len = band.len();
    if len < 16 {
        return None;
    }
    use std::collections::HashMap;
    let mut where_in_a: HashMap<u64, Vec<usize>> = HashMap::new();
    for y in band.clone() {
        if a.info[y] {
            where_in_a.entry(a.hash[y]).or_default().push(y);
        }
    }
    let mut votes = vec![0u32; len];
    for y in band.clone() {
        if !b.info[y] {
            continue;
        }
        if let Some(ys) = where_in_a.get(&b.hash[y]) {
            if ys.len() > 8 {
                continue; // a row repeated everywhere tells us nothing
            }
            for &ya in ys {
                if ya > y {
                    votes[ya - y] += 1;
                }
            }
        }
    }
    let (dy, &best) = votes.iter().enumerate().skip(1).max_by_key(|(dy, v)| (**v, std::cmp::Reverse(*dy)))?;
    if best < 4 {
        return None;
    }
    // Check the overlap really lines up.
    let overlap = band.start..band.end - dy;
    let useful = overlap.clone().filter(|&y| b.info[y]).count().max(1);
    let same = overlap.filter(|&y| b.info[y] && a.hash[y + dy] == b.hash[y]).count();
    if same * 2 >= useful { Some(dy) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tall "page" where every row is different, viewed through a window of `h` rows.
    fn page(rows: usize, w: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(rows * w * 4);
        for y in 0..rows {
            for x in 0..w {
                let on = (x * 7 + y * 13) % 29 < (y % 11) + 3;
                let c = if on { (y % 251) as u8 } else { 255 };
                v.extend_from_slice(&[c, c / 2, 255 - c, 255]);
            }
        }
        v
    }

    fn view(page: &[u8], w: usize, h: usize, scroll: usize, header: usize, footer: usize) -> Frame {
        view_hover(page, w, h, scroll, header, footer, usize::MAX)
    }

    /// Like `view`, with a highlighted "taskbar icon" at column `hover` (changes per frame).
    fn view_hover(page: &[u8], w: usize, h: usize, scroll: usize, header: usize, footer: usize, hover: usize) -> Frame {
        let mut px = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            if y < header {
                px.extend(std::iter::repeat_n([10u8, 20, 30, 255], w).flatten()); // sticky header
            } else if y >= h - footer {
                for x in 0..w {
                    let icon = (x / 20) % 2 == 0 && y > h - footer + 5 && y < h - 5;
                    let lit = x / 40 == hover / 40;
                    let c = match (icon, lit) {
                        (true, true) => [255u8, 255, 255, 255],
                        (true, false) => [90, 90, 200, 255],
                        (false, true) => [240, 240, 240, 255],
                        _ => [200, 0, 0, 255],
                    };
                    px.extend_from_slice(&c); // taskbar with icons
                }
            } else {
                let src = y + scroll;
                px.extend_from_slice(&page[src * w * 4..(src + 1) * w * 4]);
            }
        }
        Frame::new(px, w, h)
    }

    #[test]
    fn stitches_scrolled_frames_with_header_and_taskbar() {
        let (w, h, header, footer) = (300, 400, 30, 40);
        let p = page(3000, w);
        let top = 50;
        let mut st = Stitcher::new(view(&p, w, h, 0, header, footer), top);
        let mut scroll = 0;
        for step in [37, 120, 5, 90, 200, 64] {
            scroll += step;
            st.push(view(&p, w, h, scroll, header, footer));
            st.push(view(&p, w, h, scroll, header, footer)); // duplicate frames are ignored
        }
        let cursor = h - 10; // released over the taskbar
        let (out, ow, oh) = st.finish(cursor).unwrap();
        assert_eq!(ow as usize, w);
        // Expected: page rows from `top` to the last visible content row.
        let expected_end = scroll + (h - footer);
        assert_eq!(oh as usize, expected_end - top);
        for (i, y) in (top..expected_end).enumerate() {
            assert_eq!(&out[i * w * 4..(i + 1) * w * 4], &p[y * w * 4..(y + 1) * w * 4], "row {i}");
        }
    }

    #[test]
    fn taskbar_that_changes_under_the_mouse_is_not_repeated() {
        let (w, h, footer) = (300, 400, 48);
        let p = page(3000, w);
        let top = 10;
        let mut st = Stitcher::new(view_hover(&p, w, h, 0, 0, footer, 0), top);
        let mut scroll = 0;
        for (i, step) in [19, 19, 38, 19, 57, 19, 19].iter().enumerate() {
            scroll += step;
            st.push(view_hover(&p, w, h, scroll, 0, footer, i * 45));
        }
        let (out, _, oh) = st.finish(h - 1).unwrap();
        let expected_end = scroll + (h - footer);
        assert_eq!(oh as usize, expected_end - top);
        for (i, y) in (top..expected_end).enumerate() {
            assert_eq!(&out[i * w * 4..(i + 1) * w * 4], &p[y * w * 4..(y + 1) * w * 4], "row {i}");
        }
    }

    #[test]
    fn no_scroll_is_a_plain_rectangle() {
        let (w, h) = (100, 200);
        let p = page(500, w);
        let st = Stitcher::new(view(&p, w, h, 0, 0, 0), 20);
        let (_, _, oh) = st.finish(150).unwrap();
        assert_eq!(oh, 130);
    }
}
