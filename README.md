# TextSnap

A tiny Windows tray app for screenshots of exactly what you select.

Press **Ctrl+7** anywhere, drag a translucent blue rectangle (like selecting icons on the desktop), and everything inside it is captured as an image, exactly as it looks: text, pictures and colours.

- The image is **copied to the clipboard**, ready to paste with Ctrl+V into Telegram, Discord, Word…
- A **PNG copy is saved** to `Pictures\TextSnap`.
- Need more than fits on screen? Keep dragging and **the page scrolls**, just like selecting text, and TextSnap stitches everything into one tall image.

## Usage

1. Press **Ctrl+7**. The screen freezes, a thin blue frame appears around it, and the cursor becomes a crosshair.
2. Drag a rectangle around what you want and release the mouse button.
3. To cancel: **Esc** or right-click.

### Long (scrolling) capture
While drawing the rectangle, keep the mouse button held and either:
- roll the **mouse wheel** down, or
- drag the cursor to the **bottom of the screen** and the page scrolls by itself (like selecting text).

The blue rectangle disappears and the page becomes live. TextSnap captures it while it scrolls and joins the pieces into a single image. Move the cursor to where the image should end and **release the button**. Press Esc before releasing to cancel.

The taskbar and sticky footers are left out automatically. Moving content (videos, animated ads) inside the area can confuse the stitching.

### Image viewer
After every long capture, TextSnap opens the image in its own viewer, at its **natural size**, exactly as it looked on screen (no zooming needed). If it is taller than the window, a **scrollbar** appears on the right:
- **Mouse wheel** to scroll.
- **Drag the scrollbar**, or click anywhere on it to jump there.
- **Drag the image** itself up and down.
- Keyboard: arrows, Page Up/Down, Space, Home/End. Esc closes the viewer.

Images wider than the screen are shrunk to fit the width only.

To open any PNG in this viewer: right-click it → **Open with** → **Choose another app** → pick `TextSnap.exe`.

### Tray menu (right-click the icon)
Capture screen region, Open last image (in the viewer), Open images folder, Settings, Reload settings, Start with Windows, Exit.

### Notes
- The capture uses the monitor the mouse is on.
- While TextSnap runs, Ctrl+7 belongs to it (so it no longer switches to the 7th browser tab).
- `TextSnap.exe --region` starts a capture right away, handy for a desktop shortcut.

## Settings

Tray menu → **Settings…** opens `%APPDATA%\TextSnap\config.json` in Notepad. Edit, save, then choose **Reload settings**.

| Key | Default | Description |
|---|---|---|
| `region_hotkey` | `"ctrl+7"` | The shortcut, e.g. `"ctrl+shift+s"` or `"alt+F9"` |
| `copy_to_clipboard` | `true` | Copy the image to the clipboard |
| `save_to_file` | `true` | Save it as a PNG file |
| `show_notification` | `true` | Show a notification after each capture |
| `save_dir` | `""` | Folder for the PNG files (empty = `Pictures\TextSnap`) |
| `show_preview` | `"long"` | When to open the viewer: `"long"` after long captures, `"always"`, or `"never"` |

## Building

You need [Rust](https://rustup.rs) and the Visual Studio C++ build tools ("Desktop development with C++"). Then, in the project folder:

```
cargo build --release
```

The program is `target\release\TextSnap.exe`. It is a single file with nothing else to install.

To keep it permanently, copy it somewhere stable (for example `%LOCALAPPDATA%\Programs\TextSnap`), run it from there, and tick **Start with Windows** in the tray menu.

> **Note:** On Windows 11 with **Smart App Control** turned on, the build and the program are blocked because they are not digitally signed. Other users downloading the `.exe` will see a SmartScreen warning for the same reason.

## Project layout

```
src/main.rs     tray icon, global shortcut, menu, notifications
src/region.rs   frozen screen, blue selection rectangle, cropping
src/scroll.rs   long capture: scrolling the page, capturing and stitching
src/viewer.rs   natural-size image viewer with a scrollbar
src/output.rs   copying to the clipboard and saving PNG files
src/config.rs   settings
src/draw.rs     small drawing helpers (app icon)
```

Built with: `xcap` (screen capture), `softbuffer` (drawing the selection and viewer windows), `global-hotkey`, `tray-icon` and `tao` (shortcut, tray icon, windows), `arboard` (clipboard), `device_query` (following the mouse during long captures) and `tiny-skia` (PNG).
