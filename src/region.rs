//! Screen-region capture: freeze the screen under the mouse, let the user drag a
//! translucent blue rectangle (like selecting icons on the desktop), and return exactly
//! the pixels inside it.

use std::num::NonZeroU32;
use std::rc::Rc;
use tao::dpi::PhysicalPosition;
use tao::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use tao::event_loop::EventLoopWindowTarget;
use tao::keyboard::KeyCode;
use tao::window::{CursorIcon, Fullscreen, Window, WindowBuilder, WindowId};

/// Selection colours, matching the Windows Explorer selection rectangle.
const SEL_RGB: (u32, u32, u32) = (0x00, 0x78, 0xd7);
const SEL_FILL_ALPHA: u32 = 64; // ~25 %
const EDGE_RGB: u32 = 0x0078d7;

pub enum Outcome {
    /// Still selecting.
    Continue,
    /// User cancelled (Esc, right-click, or a click without dragging).
    Cancel,
    /// Finished: straight RGBA bytes of the selected area.
    Done { rgba: Vec<u8>, width: u32, height: u32 },
    /// The user wants to go past the bottom of the screen: switch to a scrolling capture.
    Scroll(crate::scroll::Params),
}

pub struct Overlay {
    window: Rc<Window>,
    _context: softbuffer::Context<Rc<Window>>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    /// The frozen screenshot (physical pixels of the monitor).
    shot: xcap::image::RgbaImage,
    /// The screenshot converted to the window's pixel format and size.
    base: Vec<u32>,
    w: u32,
    h: u32,
    start: Option<(f64, f64)>,
    cur: (f64, f64),
    /// A point on this monitor, in global physical coordinates.
    monitor_point: (i32, i32),
}

impl Overlay {
    /// Take a screenshot of the monitor under the mouse and cover it with a selection overlay.
    pub fn open<T: 'static>(target: &EventLoopWindowTarget<T>) -> Result<Overlay, String> {
        let cursor = target
            .cursor_position()
            .unwrap_or(PhysicalPosition::new(0.0, 0.0));
        let monitor = target
            .monitor_from_point(cursor.x, cursor.y)
            .or_else(|| target.primary_monitor())
            .or_else(|| target.available_monitors().next())
            .ok_or("No screen found")?;
        let mpos = monitor.position();
        let msize = monitor.size();

        // Screenshot first, so the overlay itself is not in it.
        let shot = xcap::Monitor::from_point(
            mpos.x + (msize.width as i32) / 2,
            mpos.y + (msize.height as i32) / 2,
        )
        .and_then(|m| m.capture_image())
        .map_err(|e| format!("Could not capture the screen: {e}"))?;

        let mut builder = WindowBuilder::new()
            .with_title("TextSnap")
            .with_decorations(false)
            // Not resizable: otherwise pressing near a screen edge would start resizing the
            // borderless overlay instead of selecting.
            .with_resizable(false)
            .with_always_on_top(true)
            .with_position(mpos)
            .with_inner_size(msize)
            .with_fullscreen(Some(Fullscreen::Borderless(Some(monitor))))
            .with_focused(true)
            // Windows: stay hidden until the first frame is drawn (no flash).
            // GTK: the native handle only exists once the window is shown.
            .with_visible(!cfg!(windows));
        #[cfg(windows)]
        {
            use tao::platform::windows::WindowBuilderExtWindows;
            builder = builder.with_skip_taskbar(true);
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use tao::platform::unix::WindowBuilderExtUnix;
            builder = builder.with_skip_taskbar(true);
        }
        let window = Rc::new(
            builder
                .build(target)
                .map_err(|e| format!("Could not open the selection window: {e}"))?,
        );

        let context = softbuffer::Context::new(window.clone()).map_err(|e| e.to_string())?;
        let surface = softbuffer::Surface::new(&context, window.clone()).map_err(|e| e.to_string())?;

        let mut ov = Overlay {
            window,
            _context: context,
            surface,
            shot,
            base: Vec::new(),
            w: 0,
            h: 0,
            start: None,
            cur: (
                cursor.x - mpos.x as f64,
                cursor.y - mpos.y as f64,
            ),
            monitor_point: (
                mpos.x + (msize.width as i32) / 2,
                mpos.y + (msize.height as i32) / 2,
            ),
        };
        let size = ov.window.inner_size();
        ov.resize(size.width.max(1), size.height.max(1));
        ov.window.set_cursor_icon(CursorIcon::Crosshair);
        ov.redraw();
        ov.window.set_visible(true);
        ov.window.set_focus();
        ov.window.request_redraw();
        Ok(ov)
    }

    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    /// Convert the screenshot to the window size (normally 1:1).
    fn resize(&mut self, w: u32, h: u32) {
        if w == self.w && h == self.h && !self.base.is_empty() {
            return;
        }
        self.w = w;
        self.h = h;
        let (sw, sh) = (self.shot.width(), self.shot.height());
        let raw = self.shot.as_raw();
        let mut base = vec![0u32; (w * h) as usize];
        for y in 0..h {
            let sy = ((y as u64 * sh as u64) / h as u64).min(sh as u64 - 1) as u32;
            for x in 0..w {
                let sx = ((x as u64 * sw as u64) / w as u64).min(sw as u64 - 1) as u32;
                let i = ((sy * sw + sx) * 4) as usize;
                base[(y * w + x) as usize] =
                    ((raw[i] as u32) << 16) | ((raw[i + 1] as u32) << 8) | raw[i + 2] as u32;
            }
        }
        self.base = base;
        if let (Some(nw), Some(nh)) = (NonZeroU32::new(w), NonZeroU32::new(h)) {
            let _ = self.surface.resize(nw, nh);
        }
    }

    fn selection(&self) -> Option<(u32, u32, u32, u32)> {
        let (sx, sy) = self.start?;
        let (cx, cy) = self.cur;
        let x0 = sx.min(cx).max(0.0).floor() as u32;
        let y0 = sy.min(cy).max(0.0).floor() as u32;
        let x1 = (sx.max(cx).ceil() as u32).min(self.w);
        let y1 = (sy.max(cy).ceil() as u32).min(self.h);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some((x0, y0, x1 - x0, y1 - y0))
    }

    pub fn redraw(&mut self) {
        let size = self.window.inner_size();
        self.resize(size.width.max(1), size.height.max(1));
        let (w, h) = (self.w as usize, self.h as usize);
        let sel = self.selection();
        let Ok(mut buf) = self.surface.buffer_mut() else { return };
        if buf.len() != self.base.len() {
            return;
        }
        buf.copy_from_slice(&self.base);

        // Thin blue frame around the whole screen: "capture mode is on".
        for t in 0..2usize.min(w).min(h) {
            for x in 0..w {
                buf[t * w + x] = EDGE_RGB;
                buf[(h - 1 - t) * w + x] = EDGE_RGB;
            }
            for y in 0..h {
                buf[y * w + t] = EDGE_RGB;
                buf[y * w + (w - 1 - t)] = EDGE_RGB;
            }
        }

        if let Some((x0, y0, sw, sh)) = sel {
            let (x0, y0, sw, sh) = (x0 as usize, y0 as usize, sw as usize, sh as usize);
            let a = SEL_FILL_ALPHA;
            let inv = 255 - a;
            let (r, g, b) = SEL_RGB;
            for y in y0..(y0 + sh).min(h) {
                let row = &mut buf[y * w..(y + 1) * w];
                for px in &mut row[x0..(x0 + sw).min(w)] {
                    let pr = (*px >> 16) & 0xff;
                    let pg = (*px >> 8) & 0xff;
                    let pb = *px & 0xff;
                    *px = (((r * a + pr * inv) / 255) << 16)
                        | (((g * a + pg * inv) / 255) << 8)
                        | ((b * a + pb * inv) / 255);
                }
            }
            // 1-px border
            let x1 = (x0 + sw - 1).min(w - 1);
            let y1 = (y0 + sh - 1).min(h - 1);
            for x in x0..=x1 {
                buf[y0 * w + x] = EDGE_RGB;
                buf[y1 * w + x] = EDGE_RGB;
            }
            for y in y0..=y1 {
                buf[y * w + x0] = EDGE_RGB;
                buf[y * w + x1] = EDGE_RGB;
            }
        }
        let _ = buf.present();
    }

    pub fn handle(&mut self, event: &WindowEvent) -> Outcome {
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                self.cur = (position.x, position.y);
                if self.start.is_some() {
                    // Pushing against the bottom of the screen = keep going down the page.
                    if position.y >= self.h as f64 - 2.0 {
                        if let Some(p) = self.scroll_params(false) {
                            return Outcome::Scroll(p);
                        }
                    }
                    // Draw right away so the rectangle follows the mouse without lag.
                    self.redraw();
                }
            }
            WindowEvent::MouseInput { state, button, .. } => match (button, state) {
                (MouseButton::Left, ElementState::Pressed) => {
                    self.start = Some(self.cur);
                }
                (MouseButton::Left, ElementState::Released) => {
                    return match self.selection() {
                        Some((x, y, w, h)) if w >= 3 && h >= 3 => self.crop(x, y, w, h),
                        _ => Outcome::Cancel,
                    };
                }
                (MouseButton::Right, ElementState::Pressed) => return Outcome::Cancel,
                _ => {}
            },
            WindowEvent::MouseWheel { delta, .. } if self.start.is_some() => {
                let down = match delta {
                    MouseScrollDelta::LineDelta(_, y) => *y < 0.0,
                    MouseScrollDelta::PixelDelta(p) => p.y < 0.0,
                    _ => false,
                };
                if down {
                    if let Some(p) = self.scroll_params(true) {
                        return Outcome::Scroll(p);
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.physical_key == KeyCode::Escape && event.state == ElementState::Pressed =>
            {
                return Outcome::Cancel;
            }
            WindowEvent::CloseRequested => return Outcome::Cancel,
            WindowEvent::Resized(_) => self.window.request_redraw(),
            _ => {}
        }
        Outcome::Continue
    }

    /// Selection columns and top, converted to screenshot pixels, for a scrolling capture.
    fn scroll_params(&self, wheel_first: bool) -> Option<crate::scroll::Params> {
        let (x, y, w, _) = self.selection()?;
        if w < 3 {
            return None;
        }
        let fx = self.shot.width() as f64 / self.w as f64;
        let fy = self.shot.height() as f64 / self.h as f64;
        Some(crate::scroll::Params {
            monitor_point: self.monitor_point,
            x: (x as f64 * fx).floor() as u32,
            width: ((w as f64 * fx).round() as u32).max(1),
            top: (y as f64 * fy).floor() as u32,
            wheel_first,
        })
    }

    /// Cut the selected area out of the original screenshot (window → screenshot coordinates).
    fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Outcome {
        let (sw, sh) = (self.shot.width(), self.shot.height());
        let fx = sw as f64 / self.w as f64;
        let fy = sh as f64 / self.h as f64;
        let ix = ((x as f64 * fx).floor() as u32).min(sw - 1);
        let iy = ((y as f64 * fy).floor() as u32).min(sh - 1);
        let iw = ((w as f64 * fx).round() as u32).clamp(1, sw - ix);
        let ih = ((h as f64 * fy).round() as u32).clamp(1, sh - iy);
        let raw = self.shot.as_raw();
        let mut rgba = Vec::with_capacity((iw * ih * 4) as usize);
        for row in iy..iy + ih {
            let start = ((row * sw + ix) * 4) as usize;
            let line = &raw[start..start + (iw * 4) as usize];
            for px in line.chunks_exact(4) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        Outcome::Done { rgba, width: iw, height: ih }
    }
}
