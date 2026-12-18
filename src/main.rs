// No console window on Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

//! TextSnap — press Ctrl+7, drag a rectangle anywhere on screen (scroll for more),
//! get exactly what's inside as an image.

mod region;
mod scroll;
mod viewer;

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use textsnap::config::Config;
use textsnap::draw::{rounded_rect, to_rgba};
use textsnap::output;
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

const APP: &str = "TextSnap";

enum UserEvent {
    HotKey(GlobalHotKeyEvent),
    Menu(MenuEvent),
    Done(Result<Captured, String>),
}

/// A finished capture: where it was saved, and the picture if it should be shown.
struct Captured {
    path: Option<PathBuf>,
    preview: Option<Pixmap>,
}

/// Pixels already captured: copy/save them off the UI thread.
struct Job {
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    /// Came from a scrolling capture.
    long: bool,
    cfg: Config,
}

fn main() {
    // `TextSnap.exe picture.png` (e.g. via "Open with") just shows the picture.
    if let Some(path) = std::env::args()
        .skip(1)
        .find(|a| a.to_lowercase().ends_with(".png") && Path::new(a).is_file())
    {
        run_viewer_only(PathBuf::from(path));
        return;
    }

    let (mut cfg, cfg_err) = Config::load_or_create();
    if let Some(e) = cfg_err {
        message(&e);
    }
    // `TextSnap.exe --region` starts a region capture right away (handy for a desktop shortcut).
    let region_now = std::env::args().any(|a| a == "--region");

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();

    // ---- Global shortcuts ----
    let manager = match GlobalHotKeyManager::new() {
        Ok(m) => m,
        Err(e) => {
            message(&format!("Could not enable global shortcuts: {e}"));
            return;
        }
    };
    let mut hotkey = register_hotkey(&manager, &cfg.region_hotkey, None);

    let proxy = event_loop.create_proxy();
    GlobalHotKeyEvent::set_event_handler(Some(move |e| {
        let _ = proxy.send_event(UserEvent::HotKey(e));
    }));
    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(Arc::new(move |e| {
        let _ = proxy.send_event(UserEvent::Menu(e));
    })));

    // ---- Worker thread: copying to the clipboard and saving happen off the UI thread ----
    let (job_tx, job_rx) = mpsc::channel::<Job>();
    let busy = Arc::new(AtomicBool::new(false));
    spawn_worker(job_rx, event_loop.create_proxy());

    // ---- Tray menu ----
    let header = MenuItem::new(header_text(&cfg), false, None);
    let item_region = MenuItem::new(region_item_text(&cfg), true, None);
    let item_last = MenuItem::new("Open last image", false, None);
    let item_folder = MenuItem::new("Open images folder", true, None);
    let item_settings = MenuItem::new("Settings…", true, None);
    let item_reload = MenuItem::new("Reload settings", true, None);
    let autostart = autolaunch();
    let item_startup = CheckMenuItem::new(
        "Start with Windows",
        autostart.is_some(),
        autostart.as_ref().and_then(|a| a.is_enabled().ok()).unwrap_or(false),
        None,
    );
    let item_quit = MenuItem::new("Exit", true, None);
    let menu = Menu::new();
    let _ = menu.append_items(&[
        &header,
        &PredefinedMenuItem::separator(),
        &item_region,
        &item_last,
        &item_folder,
        &PredefinedMenuItem::separator(),
        &item_settings,
        &item_reload,
        &item_startup,
        &PredefinedMenuItem::separator(),
        &item_quit,
    ]);

    let icon_normal = make_icon([0x76, 0x4b, 0xa2], [0x66, 0x7e, 0xea]);
    let window_icon = app_window_icon();
    let mut viewers: Vec<viewer::Viewer> = Vec::new();
    let icon_ok = make_icon([0x16, 0xa3, 0x4a], [0x22, 0xc5, 0x5e]);
    let icon_err = make_icon([0xdc, 0x26, 0x26], [0xf8, 0x71, 0x71]);

    let mut tray: Option<TrayIcon> = None;
    let mut menu_slot = Some(menu);
    let mut reset_icon_at: Option<Instant> = None;
    let mut last_image: Option<PathBuf> = None;
    let mut overlay: Option<region::Overlay> = None;
    // A region capture asked for from the tray menu waits a moment for the menu to disappear.
    let mut region_at: Option<Instant> = if region_now { Some(Instant::now()) } else { None };

    let submit = {
        let busy = busy.clone();
        move |job: Job| -> bool {
            if busy.swap(true, Ordering::SeqCst) {
                return false; // already working on one
            }
            let _ = job_tx.send(job);
            true
        }
    };

    let scroll_proxy = event_loop.create_proxy();

    event_loop.run(move |event, target, control_flow| {
        match event {
            Event::NewEvents(StartCause::Init) => {
                let mut b = TrayIconBuilder::new().with_tooltip(tooltip(&cfg));
                if let Some(m) = menu_slot.take() {
                    b = b.with_menu(Box::new(m));
                }
                if let Some(i) = icon_normal.clone() {
                    b = b.with_icon(i);
                }
                match b.build() {
                    Ok(t) => tray = Some(t),
                    Err(e) => eprintln!("tray icon: {e}"),
                }
            }

            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                let now = Instant::now();
                if reset_icon_at.is_some_and(|t| now >= t) {
                    reset_icon_at = None;
                    if let Some(t) = &tray {
                        let _ = t.set_icon(icon_normal.clone());
                        let _ = t.set_tooltip(Some(tooltip(&cfg)));
                    }
                }
                if region_at.is_some_and(|t| now >= t) {
                    region_at = None;
                    start_region(target, &mut overlay, &busy);
                }
            }

            Event::UserEvent(UserEvent::HotKey(e)) => {
                if hotkey.as_ref().is_some_and(|h| h.id() == e.id) && e.state == HotKeyState::Pressed {
                    start_region(target, &mut overlay, &busy);
                }
            }

            Event::WindowEvent { window_id, event, .. } => {
                if let Some(i) = viewers.iter().position(|v| v.id() == window_id) {
                    if let viewer::Outcome::Close = viewers[i].handle(&event) {
                        viewers.remove(i);
                    }
                } else if let Some(ov) = overlay.as_mut().filter(|o| o.id() == window_id) {
                    match ov.handle(&event) {
                        region::Outcome::Continue => {}
                        region::Outcome::Cancel => overlay = None,
                        region::Outcome::Done { rgba, width, height } => {
                            overlay = None; // closes the overlay window
                            submit(Job { rgba, width, height, long: false, cfg: cfg.clone() });
                        }
                        region::Outcome::Scroll(params) => {
                            // Close the overlay so the real page is visible and can scroll,
                            // then follow it in the background until the mouse is released.
                            overlay = None;
                            if !busy.swap(true, Ordering::SeqCst) {
                                let proxy = scroll_proxy.clone();
                                let cfg = cfg.clone();
                                std::thread::spawn(move || {
                                    let result = scroll::run(params)
                                        .and_then(|(rgba, w, h)| process(rgba, w, h, true, &cfg));
                                    let _ = proxy.send_event(UserEvent::Done(result));
                                });
                            }
                        }
                    }
                }
            }

            Event::RedrawRequested(window_id) => {
                if let Some(ov) = overlay.as_mut().filter(|o| o.id() == window_id) {
                    ov.redraw();
                }
                if let Some(v) = viewers.iter_mut().find(|v| v.id() == window_id) {
                    v.redraw();
                }
            }

            Event::UserEvent(UserEvent::Menu(e)) => {
                if e.id == *item_region.id() {
                    region_at = Some(Instant::now() + Duration::from_millis(300));
                } else if e.id == *item_last.id() {
                    if let Some(p) = &last_image {
                        match viewer::Viewer::open_file(target, p, window_icon.clone()) {
                            Ok(v) => viewers.push(v),
                            Err(_) => open_path(p),
                        }
                    }
                } else if e.id == *item_folder.id() {
                    let dir = cfg.output_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    open_path(&dir);
                } else if e.id == *item_settings.id() {
                    open_settings();
                } else if e.id == *item_reload.id() {
                    let (new_cfg, err) = Config::load_or_create();
                    if let Some(e) = err {
                        message(&e);
                    } else {
                        hotkey = register_hotkey(&manager, &new_cfg.region_hotkey, hotkey.take());
                        cfg = new_cfg;
                        header.set_text(header_text(&cfg));
                        item_region.set_text(region_item_text(&cfg));
                        if let Some(t) = &tray {
                            let _ = t.set_tooltip(Some(tooltip(&cfg)));
                        }
                    }
                } else if e.id == *item_startup.id() {
                    if let Some(a) = &autostart {
                        let res = if item_startup.is_checked() { a.enable() } else { a.disable() };
                        if let Err(err) = res {
                            message(&format!("Could not change the start-with-Windows setting: {err}"));
                        }
                        item_startup.set_checked(a.is_enabled().unwrap_or(false));
                    }
                } else if e.id == *item_quit.id() {
                    overlay = None;
                    tray = None;
                    *control_flow = ControlFlow::Exit;
                    return;
                }
            }

            Event::UserEvent(UserEvent::Done(result)) => {
                busy.store(false, Ordering::SeqCst);
                let (icon, tip) = match &result {
                    Ok(Captured { path, .. }) => {
                        if let Some(p) = path {
                            last_image = Some(p.clone());
                            item_last.set_enabled(true);
                            println!("saved {}", p.display());
                        }
                        let what = match (cfg.copy_to_clipboard, path) {
                            (true, Some(_)) => "Image copied and saved ✓",
                            (true, None) => "Image copied ✓",
                            (false, Some(_)) => "Image saved ✓",
                            (false, None) => "Done ✓",
                        };
                        if cfg.show_notification {
                            notify(what, path.as_ref().map(|p| p.display().to_string()).as_deref().unwrap_or(""));
                        }
                        (&icon_ok, what.to_string())
                    }
                    Err(msg) if msg == scroll::CANCELLED => {
                        (&icon_normal, msg.clone())
                    }
                    Err(msg) => {
                        eprintln!("error: {msg}");
                        if cfg.show_notification {
                            notify("No image was created", msg);
                        }
                        (&icon_err, msg.clone())
                    }
                };
                if let Some(t) = &tray {
                    let _ = t.set_icon(icon.clone());
                    let _ = t.set_tooltip(Some(format!("{APP} — {tip}")));
                }
                reset_icon_at = Some(Instant::now() + Duration::from_millis(1800));
                if let Ok(Captured { path, preview: Some(pix) }) = result {
                    let name = path
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    match viewer::Viewer::open(target, &pix, &name, window_icon.clone()) {
                        Ok(v) => viewers.push(v),
                        Err(e) => eprintln!("viewer: {e}"),
                    }
                }
            }

            _ => {}
        }

        let next = [reset_icon_at, region_at].into_iter().flatten().min();
        *control_flow = match next {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        };
    });
}

fn start_region<T: 'static>(
    target: &EventLoopWindowTarget<T>,
    overlay: &mut Option<region::Overlay>,
    busy: &AtomicBool,
) {
    if overlay.is_some() || busy.load(Ordering::SeqCst) {
        return;
    }
    match region::Overlay::open(target) {
        Ok(o) => *overlay = Some(o),
        Err(e) => {
            eprintln!("region: {e}");
            notify("Capture failed", &e);
        }
    }
}

fn spawn_worker(rx: mpsc::Receiver<Job>, proxy: EventLoopProxy<UserEvent>) {
    std::thread::spawn(move || {
        for job in rx {
            let result = process(job.rgba, job.width, job.height, job.long, &job.cfg);
            let _ = proxy.send_event(UserEvent::Done(result));
        }
    });
}

/// Copy/save a capture, and keep the picture if it should be shown in the viewer.
fn process(rgba: Vec<u8>, width: u32, height: u32, long: bool, cfg: &Config) -> Result<Captured, String> {
    let pix = output::rgba_to_pixmap(rgba, width, height)?;
    let path = output::deliver(&pix, cfg)?;
    let show = match cfg.show_preview.to_ascii_lowercase().as_str() {
        "always" => true,
        "never" => false,
        _ => long,
    };
    Ok(Captured { path, preview: show.then_some(pix) })
}

/// Viewer-only mode: show one picture, exit when its window closes.
fn run_viewer_only(path: PathBuf) {
    let event_loop = tao::event_loop::EventLoop::new();
    let mut view: Option<viewer::Viewer> = None;
    let icon = app_window_icon();
    event_loop.run(move |event, target, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => match viewer::Viewer::open_file(target, &path, icon.clone()) {
                Ok(v) => view = Some(v),
                Err(e) => {
                    message(&e);
                    *control_flow = ControlFlow::Exit;
                }
            },
            Event::WindowEvent { event, .. } => {
                if let Some(v) = view.as_mut() {
                    if let viewer::Outcome::Close = v.handle(&event) {
                        view = None;
                        *control_flow = ControlFlow::Exit;
                    }
                }
            }
            Event::RedrawRequested(_) => {
                if let Some(v) = view.as_mut() {
                    v.redraw();
                }
            }
            _ => {}
        }
    });
}

/// Register the shortcut, replacing the previous one. An empty string turns it off;
/// an invalid one falls back to Ctrl+7.
fn register_hotkey(manager: &GlobalHotKeyManager, spec: &str, previous: Option<HotKey>) -> Option<HotKey> {
    if let Some(p) = previous {
        let _ = manager.unregister(p);
    }
    if spec.trim().is_empty() {
        return None;
    }
    let hk = match HotKey::from_str(spec.trim()) {
        Ok(h) => h,
        Err(e) => {
            message(&format!("The shortcut \"{spec}\" is not valid ({e}). Using Ctrl+7 instead."));
            HotKey::from_str("ctrl+7").ok()?
        }
    };
    match manager.register(hk) {
        Ok(()) => Some(hk),
        Err(e) => {
            message(&format!(
                "Could not register the shortcut {}.\nAnother program may be using it, or TextSnap is already running.\n\nChange \"region_hotkey\" in Settings, then choose \"Reload settings\".\n\n({e})",
                spec.to_uppercase()
            ));
            None
        }
    }
}

fn header_text(cfg: &Config) -> String {
    format!("TextSnap  •  {}", cfg.region_hotkey.to_uppercase())
}

fn region_item_text(cfg: &Config) -> String {
    format!("Capture screen region ({})", cfg.region_hotkey.to_uppercase())
}

fn tooltip(cfg: &Config) -> String {
    format!("{APP} — press {} and drag a rectangle to capture it", cfg.region_hotkey.to_uppercase())
}

fn autolaunch() -> Option<auto_launch::AutoLaunch> {
    let exe = std::env::current_exe().ok()?;
    auto_launch::AutoLaunchBuilder::new()
        .set_app_name(APP)
        .set_app_path(exe.to_str()?)
        .build()
        .ok()
}

fn open_path(p: &Path) {
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(p).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(p).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(p).spawn();
}

fn open_settings() {
    let path = Config::config_path();
    if !path.exists() {
        let _ = Config::load_or_create();
    }
    #[cfg(windows)]
    let _ = std::process::Command::new("notepad").arg(&path).spawn();
    #[cfg(not(windows))]
    open_path(&path);
}

fn message(text: &str) {
    let _ = rfd::MessageDialog::new()
        .set_title(APP)
        .set_description(text)
        .set_level(rfd::MessageLevel::Warning)
        .show();
}

fn notify(summary: &str, body: &str) {
    let _ = notify_rust::Notification::new()
        .appname(APP)
        .summary(summary)
        .body(body)
        .timeout(notify_rust::Timeout::Milliseconds(2500))
        .show();
}

/// Small tray icon drawn in code: a rounded tile with a mini "window" on it.
fn make_icon(c1: [u8; 3], c2: [u8; 3]) -> Option<Icon> {
    Icon::from_rgba(icon_rgba(c1, c2)?, 32, 32).ok()
}

/// The same icon for the viewer window's title bar.
fn app_window_icon() -> Option<tao::window::Icon> {
    tao::window::Icon::from_rgba(icon_rgba([0x76, 0x4b, 0xa2], [0x66, 0x7e, 0xea])?, 32, 32).ok()
}

fn icon_rgba(c1: [u8; 3], c2: [u8; 3]) -> Option<Vec<u8>> {
    let size = 32u32;
    let mut pix = Pixmap::new(size, size)?;
    let mut p = Paint::default();
    p.anti_alias = true;
    p.shader = tiny_skia::LinearGradient::new(
        tiny_skia::Point::from_xy(0.0, 0.0),
        tiny_skia::Point::from_xy(32.0, 32.0),
        vec![
            tiny_skia::GradientStop::new(0.0, tiny_skia::Color::from_rgba8(c2[0], c2[1], c2[2], 255)),
            tiny_skia::GradientStop::new(1.0, tiny_skia::Color::from_rgba8(c1[0], c1[1], c1[2], 255)),
        ],
        tiny_skia::SpreadMode::Pad,
        Transform::identity(),
    )?;
    pix.fill_path(&rounded_rect(1.0, 1.0, 30.0, 30.0, 7.0)?, &p, FillRule::Winding, Transform::identity(), None);

    let mut w = Paint::default();
    w.anti_alias = true;
    w.set_color_rgba8(255, 255, 255, 240);
    for i in 0..3 {
        if let Some(c) = PathBuilder::from_circle(8.0 + i as f32 * 5.0, 9.0, 1.8) {
            pix.fill_path(&c, &w, FillRule::Winding, Transform::identity(), None);
        }
    }
    let stroke = Stroke { width: 2.6, line_cap: tiny_skia::LineCap::Round, ..Stroke::default() };
    for (y, len) in [(16.0, 16.0), (21.0, 11.0), (26.0, 14.0)] {
        let mut pb = PathBuilder::new();
        pb.move_to(7.5, y);
        pb.line_to(7.5 + len, y);
        if let Some(path) = pb.finish() {
            pix.stroke_path(&path, &w, &stroke, Transform::identity(), None);
        }
    }
    Some(to_rgba(&pix))
}
