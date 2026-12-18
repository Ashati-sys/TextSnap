//! A simple image viewer: shows a capture at its natural size (pixel for pixel, exactly as
//! it looked on screen) with a vertical scrollbar when it is taller than the window.
//!
//! Scroll with the mouse wheel, drag the scrollbar, drag the picture itself (hand), or use
//! the keyboard (arrows, Page Up/Down, Space, Home/End). Esc closes.

use std::num::NonZeroU32;
use std::rc::Rc;
use tao::dpi::{PhysicalPosition, PhysicalSize};
use tao::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use tao::event_loop::EventLoopWindowTarget;
use tao::keyboard::KeyCode;
use tao::window::{CursorIcon, Icon, Window, WindowBuilder, WindowId};
use tiny_skia::Pixmap;

const BG: u32 = 0x1f1f1f;
const TRACK: u32 = 0x2b2b2b;
const THUMB: u32 = 0x7a7a7a;
const THUMB_ACTIVE: u32 = 0xa8a8a8;

pub enum Outcome {
    Continue,
    Close,
}

enum Drag {
    None,
    /// Dragging the scrollbar thumb; offset of the grab point inside the thumb.
    Thumb(f64),
    /// Dragging the picture; last cursor y.
    Pan(f64),
}

pub struct Viewer {
    window: Rc<Window>,
    _context: softbuffer::Context<Rc<Window>>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    /// Picture as 0x00RRGGBB, already at display size.
    img: Vec<u32>,
    iw: u32,
    ih: u32,
    scroll: f64,
    cursor: (f64, f64),
    drag: Drag,
    hover_thumb: bool,
}

impl Viewer {
    pub fn open_file<T: 'static>(
        target: &EventLoopWindowTarget<T>,
        path: &std::path::Path,
        icon: Option<Icon>,
    ) -> Result<Viewer, String> {
        let pix = Pixmap::load_png(path).map_err(|e| format!("Could not open the image: {e}"))?;
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        Self::open(target, &pix, &name, icon)
    }

    pub fn open<T: 'static>(
        target: &EventLoopWindowTarget<T>,
        pix: &Pixmap,
        name: &str,
        icon: Option<Icon>,
    ) -> Result<Viewer, String> {
        let cursor = target.cursor_position().unwrap_or(PhysicalPosition::new(0.0, 0.0));
        let monitor = target
            .monitor_from_point(cursor.x, cursor.y)
            .or_else(|| target.primary_monitor())
            .or_else(|| target.available_monitors().next())
            .ok_or("No screen found")?;
        let mpos = monitor.position();
        let msize = monitor.size();
        let sf = monitor.scale_factor();
        let bar = (14.0 * sf).round() as u32;

        // Natural size; only shrink if the picture is wider than the screen.
        let max_w = (msize.width as f64 * 0.94) as u32 - bar;
        let (iw, ih, img) = to_display(pix, max_w);

        let max_h = (msize.height as f64 * 0.86) as u32;
        let needs_bar = ih > max_h;
        let win_w = (iw + if needs_bar { bar } else { 0 }).max((360.0 * sf) as u32);
        let win_h = ih.min(max_h).max((160.0 * sf) as u32);
        let pos = PhysicalPosition::new(
            mpos.x + (msize.width as i32 - win_w as i32) / 2,
            mpos.y + ((msize.height as i32 - win_h as i32) / 2 - (20.0 * sf) as i32).max(0),
        );

        let window = Rc::new(
            WindowBuilder::new()
                .with_title(format!("TextSnap — {name}  ({}×{})", pix.width(), pix.height()))
                .with_inner_size(PhysicalSize::new(win_w, win_h))
                .with_min_inner_size(PhysicalSize::new((200.0 * sf) as u32, (120.0 * sf) as u32))
                .with_position(pos)
                .with_window_icon(icon)
                .with_focused(true)
                .build(target)
                .map_err(|e| format!("Could not open the viewer window: {e}"))?,
        );
        let context = softbuffer::Context::new(window.clone()).map_err(|e| e.to_string())?;
        let surface = softbuffer::Surface::new(&context, window.clone()).map_err(|e| e.to_string())?;
        let mut v = Viewer {
            window,
            _context: context,
            surface,
            img,
            iw,
            ih,
            scroll: 0.0,
            cursor: (0.0, 0.0),
            drag: Drag::None,
            hover_thumb: false,
        };
        v.redraw();
        v.window.set_focus();
        Ok(v)
    }

    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    fn bar_width(&self) -> u32 {
        (14.0 * self.window.scale_factor()).round() as u32
    }

    fn view(&self) -> (u32, u32) {
        let s = self.window.inner_size();
        (s.width.max(1), s.height.max(1))
    }

    fn max_scroll(&self) -> f64 {
        let (_, h) = self.view();
        (self.ih as f64 - h as f64).max(0.0)
    }

    fn scrollable(&self) -> bool {
        self.max_scroll() > 0.0
    }

    /// Scrollbar thumb: (top, height) in window pixels.
    fn thumb(&self) -> (f64, f64) {
        let (_, h) = self.view();
        let h = h as f64;
        let len = (h * h / self.ih as f64).max(32.0 * self.window.scale_factor()).min(h);
        let max = self.max_scroll();
        let top = if max > 0.0 { self.scroll / max * (h - len) } else { 0.0 };
        (top, len)
    }

    fn set_scroll(&mut self, y: f64) {
        let y = y.clamp(0.0, self.max_scroll()).round();
        if y != self.scroll {
            self.scroll = y;
            self.redraw();
        }
    }

    fn in_bar(&self, x: f64) -> bool {
        let (w, _) = self.view();
        self.scrollable() && x >= (w - self.bar_width()) as f64
    }

    pub fn redraw(&mut self) {
        let (w, h) = self.view();
        if let (Some(nw), Some(nh)) = (NonZeroU32::new(w), NonZeroU32::new(h)) {
            let _ = self.surface.resize(nw, nh);
        }
        self.scroll = self.scroll.clamp(0.0, self.max_scroll());
        let bar = if self.scrollable() { self.bar_width() } else { 0 };
        let area_w = w.saturating_sub(bar);
        let (thumb_top, thumb_len) = self.thumb();
        let thumb_color = if matches!(self.drag, Drag::Thumb(_)) || self.hover_thumb { THUMB_ACTIVE } else { THUMB };

        let Ok(mut buf) = self.surface.buffer_mut() else { return };
        let (w, h) = (w as usize, h as usize);
        if buf.len() < w * h {
            return;
        }
        buf.fill(BG);

        // Picture, centred if the window is wider than it.
        let x0 = (area_w.saturating_sub(self.iw) / 2) as usize;
        let y0 = if self.ih < h as u32 { (h as u32 - self.ih) as usize / 2 } else { 0 };
        let copy_w = (self.iw as usize).min(area_w as usize);
        let first = self.scroll as usize;
        for y in 0..h.saturating_sub(y0) {
            let src_y = first + y;
            if src_y >= self.ih as usize {
                break;
            }
            let src = &self.img[src_y * self.iw as usize..src_y * self.iw as usize + copy_w];
            let dst = (y0 + y) * w + x0;
            buf[dst..dst + copy_w].copy_from_slice(src);
        }

        // Scrollbar
        if bar > 0 {
            let bx = w - bar as usize;
            for y in 0..h {
                buf[y * w + bx..y * w + w].fill(TRACK);
            }
            let inset = (3.0 * self.window.scale_factor()) as usize;
            let t0 = thumb_top as usize;
            let t1 = ((thumb_top + thumb_len) as usize).min(h);
            for y in t0..t1 {
                let row = &mut buf[y * w..(y + 1) * w];
                for px in &mut row[bx + inset..w.saturating_sub(inset).max(bx + inset)] {
                    *px = thumb_color;
                }
            }
        }
        let _ = buf.present();
    }

    pub fn handle(&mut self, event: &WindowEvent) -> Outcome {
        let sf = self.window.scale_factor();
        let (_, h) = self.view();
        let page = (h as f64 * 0.9).max(40.0);
        match event {
            WindowEvent::CloseRequested => return Outcome::Close,
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => self.redraw(),
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => -(*y as f64) * 80.0 * sf,
                    MouseScrollDelta::PixelDelta(p) => -p.y,
                    _ => 0.0,
                };
                self.set_scroll(self.scroll + dy);
            }
            WindowEvent::CursorMoved { position, .. } => {
                let (x, y) = (position.x, position.y);
                self.cursor = (x, y);
                match self.drag {
                    Drag::Thumb(grab) => {
                        let (_, len) = self.thumb();
                        let track = h as f64 - len;
                        if track > 0.0 {
                            self.set_scroll((y - grab) / track * self.max_scroll());
                        }
                    }
                    Drag::Pan(last) => {
                        self.drag = Drag::Pan(y);
                        self.set_scroll(self.scroll - (y - last));
                    }
                    Drag::None => {
                        let (top, len) = self.thumb();
                        let over = self.in_bar(x) && y >= top && y <= top + len;
                        if over != self.hover_thumb {
                            self.hover_thumb = over;
                            self.redraw();
                        }
                    }
                }
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => match state {
                ElementState::Pressed => {
                    let (x, y) = self.cursor;
                    if self.in_bar(x) {
                        let (top, len) = self.thumb();
                        if y >= top && y <= top + len {
                            self.drag = Drag::Thumb(y - top);
                        } else {
                            // Click on the track: jump there.
                            let track = h as f64 - len;
                            if track > 0.0 {
                                self.set_scroll((y - len / 2.0) / track * self.max_scroll());
                            }
                            self.drag = Drag::Thumb(len / 2.0);
                        }
                        self.redraw();
                    } else if self.scrollable() {
                        self.drag = Drag::Pan(y);
                        self.window.set_cursor_icon(CursorIcon::Grabbing);
                    }
                }
                ElementState::Released => {
                    self.drag = Drag::None;
                    self.window.set_cursor_icon(CursorIcon::Default);
                    self.redraw();
                }
                _ => {}
            },
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                match event.physical_key {
                    KeyCode::Escape => return Outcome::Close,
                    KeyCode::ArrowDown => self.set_scroll(self.scroll + 60.0 * sf),
                    KeyCode::ArrowUp => self.set_scroll(self.scroll - 60.0 * sf),
                    KeyCode::PageDown | KeyCode::Space => self.set_scroll(self.scroll + page),
                    KeyCode::PageUp => self.set_scroll(self.scroll - page),
                    KeyCode::Home => self.set_scroll(0.0),
                    KeyCode::End => self.set_scroll(self.max_scroll()),
                    _ => {}
                }
            }
            _ => {}
        }
        Outcome::Continue
    }
}

/// Convert to 0x00RRGGBB, shrinking (box filter) only if wider than `max_w`.
fn to_display(pix: &Pixmap, max_w: u32) -> (u32, u32, Vec<u32>) {
    let (sw, sh) = (pix.width(), pix.height());
    let data = pix.data();
    // Premultiplied pixels shown over the dark background.
    let px = |i: usize| -> (u32, u32, u32) {
        let a = data[i + 3] as u32;
        let inv = 255 - a;
        let bg = |s: u32| (BG >> s) & 0xff;
        (
            data[i] as u32 + bg(16) * inv / 255,
            data[i + 1] as u32 + bg(8) * inv / 255,
            data[i + 2] as u32 + bg(0) * inv / 255,
        )
    };
    if sw <= max_w.max(1) {
        let mut out = Vec::with_capacity((sw * sh) as usize);
        for i in (0..data.len()).step_by(4) {
            let (r, g, b) = px(i);
            out.push((r.min(255) << 16) | (g.min(255) << 8) | b.min(255));
        }
        return (sw, sh, out);
    }
    let f = sw as f64 / max_w as f64;
    let (dw, dh) = (max_w, ((sh as f64 / f).round() as u32).max(1));
    let mut out = vec![0u32; (dw * dh) as usize];
    for y in 0..dh {
        let sy0 = (y as f64 * f) as u32;
        let sy1 = (((y + 1) as f64 * f) as u32).clamp(sy0 + 1, sh);
        for x in 0..dw {
            let sx0 = (x as f64 * f) as u32;
            let sx1 = (((x + 1) as f64 * f) as u32).clamp(sx0 + 1, sw);
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            for yy in sy0..sy1 {
                for xx in sx0..sx1 {
                    let (pr, pg, pb) = px(((yy * sw + xx) * 4) as usize);
                    r += pr;
                    g += pg;
                    b += pb;
                    n += 1;
                }
            }
            let n = n.max(1);
            out[(y * dw + x) as usize] = ((r / n).min(255) << 16) | ((g / n).min(255) << 8) | (b / n).min(255);
        }
    }
    (dw, dh, out)
}
