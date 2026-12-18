//! Delivering the finished image: clipboard and/or PNG file.

use crate::config::Config;
use crate::draw::to_rgba;
use arboard::{Clipboard, ImageData};
use std::borrow::Cow;
use std::path::PathBuf;
use tiny_skia::Pixmap;

pub fn copy_image(pix: &Pixmap) -> Result<(), String> {
    let mut cb = Clipboard::new().map_err(|e| format!("Could not open the clipboard: {e}"))?;
    cb.set_image(ImageData {
        width: pix.width() as usize,
        height: pix.height() as usize,
        bytes: Cow::Owned(to_rgba(pix)),
    })
    .map_err(|e| format!("Could not copy the image to the clipboard: {e}"))
}

pub fn save_png(pix: &Pixmap, cfg: &Config) -> Result<PathBuf, String> {
    let dir = cfg.output_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create the folder {}: {e}", dir.display()))?;
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    let mut path = dir.join(format!("TextSnap_{stamp}.png"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("TextSnap_{stamp}_{n}.png"));
        n += 1;
    }
    pix.save_png(&path).map_err(|e| format!("Could not save the image: {e}"))?;
    Ok(path)
}

/// Copy and/or save according to the settings. Returns the saved path, if any.
pub fn deliver(pix: &Pixmap, cfg: &Config) -> Result<Option<PathBuf>, String> {
    if cfg.copy_to_clipboard {
        copy_image(pix)?;
    }
    if cfg.save_to_file {
        return save_png(pix, cfg).map(Some);
    }
    Ok(None)
}

/// Wrap raw, opaque RGBA pixels (e.g. a screenshot) in a Pixmap.
pub fn rgba_to_pixmap(rgba: Vec<u8>, width: u32, height: u32) -> Result<Pixmap, String> {
    let size = tiny_skia::IntSize::from_wh(width, height).ok_or("The image is empty")?;
    // Opaque pixels are already "premultiplied", so they can go straight into a Pixmap.
    Pixmap::from_vec(rgba, size).ok_or_else(|| "Could not prepare the image".to_string())
}
