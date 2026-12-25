//! Gallery view: lazy, folder-first browser for photos and videos on the connected phone's
//! mounted storage (`MountService::active_mount_dir`), plus a full-window media viewer overlay.
//!
//! Speed invariants:
//! - Zero filesystem calls before the user opens the **Gallery** tab.
//! - The root screen lists only direct subdirectories of the phone mount — never reading inside
//!   any folder, so no thumbnail covers or item counts are fetched before the user clicks one.
//! - Opening a folder reads only that single directory (subfolders stay browsable the same way
//!   under a **Folders** heading), sorts media newest-first across the whole folder under a
//!   **Photos and videos** heading, and renders the first [`PAGE_SIZE`] (50) matching items.
//!   Filters (`All`, `Photos`, `Videos`) affect only media, never subfolders.
//! - `"Show more"` appends the next [`PAGE_SIZE`] items without rebuilding existing tiles or
//!   moving the scroll position.
//! - Thumbnails load lazily as they approach the viewport (max [`MAX_CONCURRENT_THUMBS`] at once),
//!   cache on disk (`$XDG_CACHE_HOME/smartconnect-linux/gallery-thumbs/`), prefer JPEG embedded
//!   EXIF thumbnails (single 128 KB prefix read), and encode alpha-channel images (RGBA PNG/WebP/GIF)
//!   as PNG so `gdk-pixbuf`/`glycin` never fails trying to write `Rgba8` into JPEG.
//! - Full-resolution photos and videos are never preloaded; they load only when opened in the
//!   viewer (and videos start playing only when the user presses Play).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use adw::prelude::*;
use gtk::{cairo, gdk, gdk_pixbuf, gio, glib};

use crate::components::{primary_button, skeleton};
use crate::theme::{IconKind, ModernIcon};
use crate::tokens::{self, CONTENT_PAD_BOTTOM, CONTENT_PAD_HORIZ, CONTENT_PAD_TOP, SPACE_2, SPACE_3, SPACE_4, SPACE_6, SPACE_8};

const PAGE_SIZE: usize = 50;
const MAX_CONCURRENT_THUMBS: usize = 2;
const THUMB_MAX_PX: i32 = 320;
const EXIF_PREFIX_BYTES: usize = 128 * 1024;
const READ_CHUNK_BYTES: usize = 128 * 1024;
const MAX_THUMB_FALLBACK_BYTES: u64 = 25 * 1024 * 1024;
const MAX_VIEWER_IMAGE_BYTES: u64 = 50 * 1024 * 1024;
const MAX_CACHED_FOLDERS: usize = 24;
const FFPROBE_TIMEOUT: Duration = Duration::from_secs(6);
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(8);

const FOLDER_ICON_W: i32 = 96;
const FOLDER_ICON_H: i32 = 76;
const FOLDER_CELL_W: i32 = 120;
const FOLDER_GAP: i32 = 12;

const ROOT_FOLDER_ICON_W: i32 = 96;
const ROOT_FOLDER_ICON_H: i32 = 76;
const ROOT_FOLDER_CELL_W: i32 = 112;
const ROOT_FOLDER_GAP: i32 = 10;
const ROOT_FOLDER_ROW_GAP: i32 = 16;

const MEDIA_MIN_TILE: i32 = 140;
const MEDIA_GAP: i32 = 8;
const VIEWPORT_MARGIN_ABOVE: f64 = 260.0;
const VIEWPORT_MARGIN_BELOW: f64 = 380.0;

const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp", "heic", "heif", "avif", "dng"];
const VIDEO_EXTS: &[&str] = &["mp4", "mov", "mkv", "webm", "avi", "3gp", "m4v"];

// ── Pure data model & responsive grid math ──────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Photo,
    Video,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaFilter {
    All,
    Photos,
    Videos,
}

impl MediaFilter {
    fn matches(self, kind: MediaKind) -> bool {
        match self {
            Self::All => true,
            Self::Photos => kind == MediaKind::Photo,
            Self::Videos => kind == MediaKind::Video,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderEntry {
    pub name: String,
    pub rel_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaItem {
    pub name: String,
    pub rel_path: String,
    pub kind: MediaKind,
    pub size: u64,
    pub mtime_secs: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderListing {
    pub subdirs: Vec<FolderEntry>,
    pub media: Vec<MediaItem>,
}

/// Computes compact folder grid columns (~120px wide per column) inside folders.
pub fn folder_columns(avail_w: i32) -> i32 {
    let w = avail_w.max(FOLDER_CELL_W);
    ((w + FOLDER_GAP) / (FOLDER_CELL_W + FOLDER_GAP)).max(1)
}

/// Computes balanced full-width folder columns for the Gallery home screen.
pub fn root_folder_columns(avail_w: i32) -> i32 {
    let w = avail_w.max(ROOT_FOLDER_CELL_W);
    ((w + ROOT_FOLDER_GAP) / (ROOT_FOLDER_CELL_W + ROOT_FOLDER_GAP)).max(1)
}

/// Exact GTK equivalent of CSS `repeat(auto-fill, minmax(140px, 1fr))` with `gap: 8px`.
/// Returns `(columns, square_tile_side_px)`.
pub fn media_grid_metrics(avail_w: i32) -> (i32, i32) {
    let w = avail_w.max(MEDIA_MIN_TILE);
    let cols = ((w + MEDIA_GAP) / (MEDIA_MIN_TILE + MEDIA_GAP)).max(1);
    let side = ((w - MEDIA_GAP * (cols - 1)) / cols).max(100);
    (cols, side)
}

pub fn file_type_label(name: &str) -> String {
    Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "FILE".to_owned())
}

pub fn classify_media(name: &str) -> Option<MediaKind> {
    let ext = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    if IMAGE_EXTS.contains(&ext.as_str()) {
        Some(MediaKind::Photo)
    } else if VIDEO_EXTS.contains(&ext.as_str()) {
        Some(MediaKind::Video)
    } else {
        None
    }
}

pub fn is_ignored_dir(name: &str) -> bool {
    name.starts_with('.') || name == "$RECYCLE.BIN" || name == "System Volume Information"
}

fn safe_join(root: &Path, rel_path: &str) -> Option<PathBuf> {
    if rel_path.is_empty() {
        return Some(root.to_path_buf());
    }
    if rel_path.contains('\0') {
        return None;
    }
    let mut out = root.to_path_buf();
    for comp in Path::new(rel_path).components() {
        match comp {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

fn join_rel(parent: &str, child: &str) -> String {
    if parent.is_empty() {
        child.to_owned()
    } else {
        format!("{parent}/{child}")
    }
}

pub fn parent_rel(rel_path: &str) -> String {
    match rel_path.rsplit_once('/') {
        Some((parent, _)) => parent.to_owned(),
        None => String::new(),
    }
}

pub fn folder_display_name(rel_path: &str) -> &str {
    if rel_path.is_empty() {
        "Gallery"
    } else {
        rel_path.rsplit('/').next().unwrap_or(rel_path)
    }
}

/// Returns `(label, rel_path)` pairs starting with `("Gallery", "")`.
pub fn breadcrumb_parts(rel_path: &str) -> Vec<(String, String)> {
    let mut parts = vec![("Gallery".to_owned(), String::new())];
    if rel_path.is_empty() {
        return parts;
    }
    let mut acc = String::new();
    for seg in rel_path.split('/').filter(|s| !s.is_empty()) {
        acc = join_rel(&acc, seg);
        parts.push((seg.to_owned(), acc.clone()));
    }
    parts
}

/// Reads a single directory under `mount_root`. Never descends into subdirectories.
/// At the root (`rel_path == ""`), only subdirectories are returned.
pub fn list_folder(mount_root: &Path, rel_path: &str) -> Result<FolderListing, String> {
    let dir = safe_join(mount_root, rel_path).ok_or_else(|| "Invalid folder path".to_owned())?;
    let rd = std::fs::read_dir(&dir).map_err(|e| format!("{e}"))?;
    let is_root = rel_path.is_empty();
    let mut subdirs = Vec::new();
    let mut media = Vec::new();

    for entry in rd {
        let Ok(entry) = entry else { continue };
        let raw_name = entry.file_name();
        let name = raw_name.to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            if is_ignored_dir(&name) {
                continue;
            }
            subdirs.push(FolderEntry {
                rel_path: join_rel(rel_path, &name),
                name,
            });
            continue;
        }
        if is_root || !ft.is_file() {
            continue;
        }
        let Some(kind) = classify_media(&name) else { continue };
        let (size, mtime_secs) = match entry.metadata() {
            Ok(meta) => {
                let secs = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs());
                (meta.len(), secs)
            }
            Err(_) => (0, 0),
        };
        media.push(MediaItem {
            rel_path: join_rel(rel_path, &name),
            name,
            kind,
            size,
            mtime_secs,
        });
    }

    subdirs.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name)));
    media.sort_by(|a, b| b.mtime_secs.cmp(&a.mtime_secs).then_with(|| b.name.cmp(&a.name)));

    Ok(FolderListing { subdirs, media })
}

pub fn filter_media(items: &[MediaItem], filter: MediaFilter) -> Vec<usize> {
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| filter.matches(item.kind))
        .map(|(idx, _)| idx)
        .collect()
}

pub fn format_duration(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn format_date(epoch_secs: u64) -> String {
    if epoch_secs == 0 {
        return "Unknown date".to_owned();
    }
    glib::DateTime::from_unix_utc(epoch_secs as i64)
        .and_then(|dt| dt.to_local())
        .and_then(|dt| dt.format("%-d %B %Y, %-I:%M %p"))
        .map(|s| s.to_string())
        .unwrap_or_else(|_| "Unknown date".to_owned())
}

fn cache_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"))
        .join("smartconnect-linux/gallery-thumbs")
}

/// Deterministic FNV-1a 64-bit hash used for thumbnail & duration cache filenames.
pub fn thumb_cache_key(rel_path: &str, size: u64, mtime_secs: u64) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut push = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
    };
    push(rel_path.as_bytes());
    push(&[0]);
    push(&size.to_le_bytes());
    push(&mtime_secs.to_le_bytes());
    h
}

fn cache_paths(item: &MediaItem) -> (PathBuf, PathBuf, PathBuf) {
    let dir = cache_dir();
    let hex = format!("{:016x}", thumb_cache_key(&item.rel_path, item.size, item.mtime_secs));
    (dir.join(format!("{hex}.jpg")), dir.join(format!("{hex}.png")), dir.join(format!("{hex}.dur")))
}

// ── Original macOS-style layered folder artwork (theme-accent Cairo vector) ─

fn mix_rgb(a: (f64, f64, f64), b: (f64, f64, f64), t: f64) -> (f64, f64, f64) {
    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, a.2 + (b.2 - a.2) * t)
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
    cr.arc(x + r, y + r, r, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
    cr.close_path();
}

/// Draws an original wide macOS-style layered folder colored from the current theme's accent.
fn draw_macos_folder(cr: &cairo::Context, w: f64, h: f64) {
    let pal = tokens::active_palette();
    let dark = tokens::is_dark_active();
    let base = (pal.accent.0, pal.accent.1, pal.accent.2);
    let back_top = mix_rgb(base, (0.0, 0.0, 0.0), if dark { 0.30 } else { 0.22 });
    let back_bot = mix_rgb(base, (0.0, 0.0, 0.0), if dark { 0.42 } else { 0.32 });
    let front_top = mix_rgb(base, (1.0, 1.0, 1.0), if dark { 0.22 } else { 0.20 });
    let front_bot = mix_rgb(base, (0.0, 0.0, 0.0), if dark { 0.04 } else { 0.03 });

    cr.save().ok();
    cr.scale(w / 96.0, h / 76.0);

    // 1. Gentle ground shadow underneath the folder
    let shadow_a = if dark { 0.34 } else { 0.14 };
    rounded_rect(cr, 5.0, 19.0, 86.0, 53.0, 9.0);
    cr.set_source_rgba(0.0, 0.0, 0.0, shadow_a);
    let _ = cr.fill();

    // 2. Back panel with raised left tab and soft curved slope
    cr.new_path();
    cr.move_to(11.0, 7.0);
    cr.line_to(32.5, 7.0);
    cr.curve_to(36.0, 7.0, 38.2, 8.6, 40.2, 11.4);
    cr.line_to(41.8, 13.4);
    cr.curve_to(43.2, 15.0, 44.8, 15.6, 47.4, 15.6);
    cr.line_to(85.0, 15.6);
    cr.arc(85.0, 22.6, 7.0, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.line_to(92.0, 62.0);
    cr.arc(84.0, 62.0, 8.0, 0.0, std::f64::consts::FRAC_PI_2);
    cr.line_to(12.0, 70.0);
    cr.arc(12.0, 62.0, 8.0, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
    cr.line_to(4.0, 14.0);
    cr.arc(11.0, 14.0, 7.0, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
    cr.close_path();

    let back_grad = cairo::LinearGradient::new(0.0, 7.0, 0.0, 42.0);
    back_grad.add_color_stop_rgba(0.0, back_top.0, back_top.1, back_top.2, 1.0);
    back_grad.add_color_stop_rgba(1.0, back_bot.0, back_bot.1, back_bot.2, 1.0);
    let _ = cr.set_source(&back_grad);
    let _ = cr.fill();

    // Subtle sheen along top edge of raised tab
    cr.new_path();
    cr.move_to(10.5, 8.0);
    cr.line_to(32.5, 8.0);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.24);
    cr.set_line_width(1.1);
    let _ = cr.stroke();

    // 3. Soft seam shadow tucked just above front panel lip
    rounded_rect(cr, 4.0, 19.2, 88.0, 14.0, 7.0);
    cr.set_source_rgba(0.0, 0.0, 0.0, if dark { 0.24 } else { 0.12 });
    let _ = cr.fill();

    // 4. Slightly lighter overlapping front panel with gentle vertical gradient
    rounded_rect(cr, 4.0, 21.0, 88.0, 49.0, 8.0);
    let front_grad = cairo::LinearGradient::new(0.0, 21.0, 0.0, 70.0);
    front_grad.add_color_stop_rgba(0.0, front_top.0, front_top.1, front_top.2, 1.0);
    front_grad.add_color_stop_rgba(1.0, front_bot.0, front_bot.1, front_bot.2, 1.0);
    let _ = cr.set_source(&front_grad);
    let _ = cr.fill();

    // 5. Subtle top highlight along the front panel's upper rounded shoulder
    cr.new_path();
    cr.move_to(12.0, 22.0);
    cr.line_to(84.0, 22.0);
    cr.set_source_rgba(1.0, 1.0, 1.0, if dark { 0.34 } else { 0.38 });
    cr.set_line_width(1.2);
    let _ = cr.stroke();

    // 6. Quiet bottom rim for crisp grounding
    cr.new_path();
    cr.move_to(12.0, 69.2);
    cr.line_to(84.0, 69.2);
    cr.set_source_rgba(0.0, 0.0, 0.0, if dark { 0.20 } else { 0.10 });
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    cr.restore().ok();
}

fn build_folder_art(w: i32, h: i32) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder()
        .content_width(w)
        .content_height(h)
        .width_request(w)
        .height_request(h)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .hexpand(false)
        .vexpand(false)
        .build();
    area.set_draw_func(|_, cr, w, h| {
        if w > 0 && h > 0 {
            draw_macos_folder(cr, f64::from(w), f64::from(h));
        }
    });
    area
}

// ── Chunked file I/O (avoids single huge FUSE reads stalling) ───────────────

fn read_prefix(path: &Path, max_bytes: usize) -> io::Result<Vec<u8>> {
    let mut f = File::open(path)?;
    let mut buf = Vec::with_capacity(max_bytes.min(READ_CHUNK_BYTES));
    let mut chunk = vec![0u8; READ_CHUNK_BYTES];
    while buf.len() < max_bytes {
        let want = (max_bytes - buf.len()).min(chunk.len());
        let n = f.read(&mut chunk[..want])?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

fn read_file_chunked(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let mut f = File::open(path)?;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len == 0 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "empty file (0 bytes)"));
    }
    if len > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file size {len} exceeds preview limit {max_bytes}"),
        ));
    }
    let mut out = Vec::with_capacity(len as usize);
    let mut chunk = vec![0u8; READ_CHUNK_BYTES];
    loop {
        let n = f.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        if out.len() as u64 + n as u64 > max_bytes {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "file exceeds preview limit"));
        }
        out.extend_from_slice(&chunk[..n]);
    }
    Ok(out)
}

fn copy_file_chunked(src: &Path, dst: &Path) -> io::Result<()> {
    let mut reader = File::open(src)?;
    let tmp = dst.with_extension("sc-part");
    let res = (|| -> io::Result<()> {
        let mut writer = File::create(&tmp)?;
        let mut buf = vec![0u8; READ_CHUNK_BYTES];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n])?;
        }
        writer.flush()?;
        drop(writer);
        std::fs::rename(&tmp, dst)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

fn write_atomic_bytes(path: &Path, bytes: &[u8]) {
    let Some(parent) = path.parent() else { return };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

// ── EXIF orientation + embedded thumbnail parser (zero extra deps) ──────────

fn read_u16(bytes: &[u8], off: usize, le: bool) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(off..off + 2)?.try_into().ok()?;
    Some(if le { u16::from_le_bytes(slice) } else { u16::from_be_bytes(slice) })
}

fn read_u32(bytes: &[u8], off: usize, le: bool) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
    Some(if le { u32::from_le_bytes(slice) } else { u32::from_be_bytes(slice) })
}

fn parse_tiff_exif(tiff: &[u8]) -> (u16, Option<(usize, usize)>) {
    let le = match tiff.get(..2) {
        Some(b"II") => true,
        Some(b"MM") => false,
        _ => return (1, None),
    };
    if read_u16(tiff, 2, le) != Some(0x002A) {
        return (1, None);
    }
    let Some(ifd0_off) = read_u32(tiff, 4, le).map(|v| v as usize) else {
        return (1, None);
    };
    let Some(ifd0_count) = read_u16(tiff, ifd0_off, le).map(usize::from) else {
        return (1, None);
    };

    let mut orientation: u16 = 1;
    for i in 0..ifd0_count {
        let ent = ifd0_off + 2 + i * 12;
        let Some(tag) = read_u16(tiff, ent, le) else { break };
        if tag == 0x0112 {
            if let Some(val) = read_u16(tiff, ent + 8, le).filter(|v| (1..=8).contains(v)) {
                orientation = val;
            }
        }
    }

    let next_ptr = ifd0_off + 2 + ifd0_count * 12;
    let Some(ifd1_off) = read_u32(tiff, next_ptr, le).map(|v| v as usize).filter(|&v| v > 0) else {
        return (orientation, None);
    };
    let Some(ifd1_count) = read_u16(tiff, ifd1_off, le).map(usize::from) else {
        return (orientation, None);
    };

    let mut thumb_off: Option<usize> = None;
    let mut thumb_len: Option<usize> = None;
    for i in 0..ifd1_count {
        let ent = ifd1_off + 2 + i * 12;
        let Some(tag) = read_u16(tiff, ent, le) else { break };
        match tag {
            0x0201 => thumb_off = read_u32(tiff, ent + 8, le).map(|v| v as usize),
            0x0202 => thumb_len = read_u32(tiff, ent + 8, le).map(|v| v as usize),
            _ => {}
        }
    }
    let range = thumb_off.zip(thumb_len).filter(|(o, l)| *l >= 4 && o.checked_add(*l).is_some_and(|e| e <= tiff.len()));
    (orientation, range)
}

/// Extracts an embedded EXIF JPEG thumbnail and IFD0 orientation from a JPEG header prefix.
pub fn extract_exif_thumbnail_and_orientation(jpeg_prefix: &[u8]) -> Option<(Vec<u8>, u16)> {
    if jpeg_prefix.get(..2) != Some(&[0xFF, 0xD8]) {
        return None;
    }
    let mut pos = 2usize;
    while pos + 4 <= jpeg_prefix.len() {
        while pos < jpeg_prefix.len() && jpeg_prefix[pos] == 0xFF {
            pos += 1;
        }
        let marker = *jpeg_prefix.get(pos)?;
        pos += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if matches!(marker, 0x00 | 0xD0..=0xD8 | 0x01) {
            continue;
        }
        let seg_len = usize::from(u16::from_be_bytes([*jpeg_prefix.get(pos)?, *jpeg_prefix.get(pos + 1)?]));
        if seg_len < 2 || pos + seg_len > jpeg_prefix.len() {
            break;
        }
        let payload = &jpeg_prefix[pos + 2..pos + seg_len];
        if marker == 0xE1 && payload.starts_with(b"Exif\0\0") {
            let tiff = &payload[6..];
            let (orientation, range) = parse_tiff_exif(tiff);
            if let Some((off, len)) = range {
                let thumb = &tiff[off..off + len];
                if thumb.starts_with(&[0xFF, 0xD8]) {
                    return Some((thumb.to_vec(), orientation));
                }
            }
            return None;
        }
        pos += seg_len;
    }
    None
}

fn apply_orientation(pb: gdk_pixbuf::Pixbuf, orientation: u16) -> gdk_pixbuf::Pixbuf {
    use gdk_pixbuf::PixbufRotation;
    match orientation {
        2 => pb.flip(true).unwrap_or(pb),
        3 => pb.rotate_simple(PixbufRotation::Upsidedown).unwrap_or(pb),
        4 => pb.flip(false).unwrap_or(pb),
        5 => pb
            .flip(false)
            .and_then(|p| p.rotate_simple(PixbufRotation::Clockwise))
            .unwrap_or(pb),
        6 => pb.rotate_simple(PixbufRotation::Clockwise).unwrap_or(pb),
        7 => pb
            .flip(true)
            .and_then(|p| p.rotate_simple(PixbufRotation::Clockwise))
            .unwrap_or(pb),
        8 => pb.rotate_simple(PixbufRotation::Counterclockwise).unwrap_or(pb),
        _ => pb,
    }
}

fn scale_down_pixbuf(pb: gdk_pixbuf::Pixbuf, max_px: i32) -> gdk_pixbuf::Pixbuf {
    let (w, h) = (pb.width(), pb.height());
    let longest = w.max(h);
    if longest <= max_px || longest <= 0 {
        return pb;
    }
    let scale = f64::from(max_px) / f64::from(longest);
    let nw = (f64::from(w) * scale).round().max(1.0) as i32;
    let nh = (f64::from(h) * scale).round().max(1.0) as i32;
    pb.scale_simple(nw, nh, gdk_pixbuf::InterpType::Bilinear).unwrap_or(pb)
}

fn decode_bytes_to_pixbuf(bytes: &[u8], embedded_orientation: Option<u16>, max_px: Option<i32>) -> Result<gdk_pixbuf::Pixbuf, String> {
    let loader = gdk_pixbuf::PixbufLoader::new();
    let write_res = loader.write(bytes);
    let close_res = loader.close();
    write_res.map_err(|e| format!("decode write failed: {e}"))?;
    close_res.map_err(|e| format!("decode close failed: {e}"))?;
    let mut pb = loader.pixbuf().ok_or_else(|| "decoder produced no image".to_owned())?;
    if let Some(orient) = embedded_orientation {
        pb = apply_orientation(pb, orient);
    } else if let Some(rotated) = pb.apply_embedded_orientation() {
        pb = rotated;
    }
    if let Some(limit) = max_px {
        pb = scale_down_pixbuf(pb, limit);
    }
    Ok(pb)
}

/// Encodes a thumbnail preserving alpha: `glycin`'s JPEG encoder rejects `Rgba8` images
/// (such as screenshots and transparent PNGs/WebPs/GIFs), so alpha images are saved as PNG.
fn encode_thumb(pb: &gdk_pixbuf::Pixbuf) -> Result<(&'static str, Vec<u8>), String> {
    if pb.has_alpha() {
        return pb
            .save_to_bufferv("png", &[])
            .map(|b| ("png", b))
            .map_err(|e| format!("png encode failed: {e}"));
    }
    match pb.save_to_bufferv("jpeg", &[("quality", "82")]) {
        Ok(b) => Ok(("jpg", b)),
        Err(jpeg_err) => pb
            .save_to_bufferv("png", &[])
            .map(|b| ("png", b))
            .map_err(|png_err| format!("jpeg ({jpeg_err}) and png ({png_err}) encode failed")),
    }
}

// ── External media subprocesses with strict timeouts ────────────────────────

fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> Result<std::process::Output, String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("spawn failed: {e}"))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().map_err(|e| format!("wait failed: {e}")),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(40)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("timed out after {}s", timeout.as_secs()));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("try_wait failed: {e}"));
            }
        }
    }
}

fn probe_video_duration(path: &Path) -> Option<u64> {
    let mut cmd = Command::new("ffprobe");
    cmd.args(["-v", "error", "-show_entries", "format=duration", "-of", "default=noprint_wrappers=1:nokey=1"])
        .arg(path);
    let out = match run_with_timeout(&mut cmd, FFPROBE_TIMEOUT) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("smartconnect-gui: ffprobe failed for {}: {e}", path.display());
            return None;
        }
    };
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let secs = text.trim().parse::<f64>().ok()?;
    if secs.is_finite() && secs >= 0.0 { Some(secs.round() as u64) } else { None }
}

fn extract_video_poster(path: &Path, cache_jpg: &Path) -> Result<Vec<u8>, String> {
    let Some(parent) = cache_jpg.parent() else {
        return Err("invalid cache path".to_owned());
    };
    let _ = std::fs::create_dir_all(parent);
    let tmp = cache_jpg.with_extension("vid.tmp.jpg");
    let mut last_err = "no frame extracted".to_owned();
    for seek in ["1", "0"] {
        let _ = std::fs::remove_file(&tmp);
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-nostdin", "-loglevel", "error", "-y", "-ss", seek, "-i"])
            .arg(path)
            .args(["-frames:v", "1", "-vf", "scale=320:-2", "-q:v", "4"])
            .arg(&tmp);
        match run_with_timeout(&mut cmd, FFMPEG_TIMEOUT) {
            Ok(out) if out.status.success() => {
                if let Ok(bytes) = std::fs::read(&tmp) {
                    if !bytes.is_empty() {
                        let _ = std::fs::rename(&tmp, cache_jpg);
                        return Ok(bytes);
                    }
                }
            }
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr);
                let msg = err.trim();
                last_err = if msg.is_empty() {
                    format!("ffmpeg exited {}", out.status)
                } else {
                    msg.to_owned()
                };
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("ffmpeg {e}"));
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(last_err)
}

struct ThumbResult {
    thumb_bytes: Option<Vec<u8>>,
    duration_secs: Option<u64>,
}

fn load_cached_thumb(cache_jpg: &Path, cache_png: &Path) -> Option<Vec<u8>> {
    for p in [cache_png, cache_jpg] {
        if let Ok(bytes) = std::fs::read(p) {
            if !bytes.is_empty() {
                return Some(bytes);
            }
        }
    }
    None
}

fn load_thumbnail_blocking(path: PathBuf, item: MediaItem) -> ThumbResult {
    let (cache_jpg, cache_png, cache_dur) = cache_paths(&item);
    if item.size == 0 {
        eprintln!("smartconnect-gui: gallery thumb skipped (0 bytes): {}", item.rel_path);
        return ThumbResult { thumb_bytes: None, duration_secs: None };
    }
    match item.kind {
        MediaKind::Photo => {
            if let Some(cached) = load_cached_thumb(&cache_jpg, &cache_png) {
                return ThumbResult { thumb_bytes: Some(cached), duration_secs: None };
            }
            let lower = item.name.to_ascii_lowercase();
            if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
                if let Ok(prefix) = read_prefix(&path, EXIF_PREFIX_BYTES) {
                    if let Some((exif_jpg, orient)) = extract_exif_thumbnail_and_orientation(&prefix) {
                        if let Ok(pb) = decode_bytes_to_pixbuf(&exif_jpg, Some(orient), Some(THUMB_MAX_PX)) {
                            if let Ok((ext, encoded)) = encode_thumb(&pb) {
                                let dst = if ext == "png" { &cache_png } else { &cache_jpg };
                                write_atomic_bytes(dst, &encoded);
                                return ThumbResult { thumb_bytes: Some(encoded), duration_secs: None };
                            }
                        }
                    }
                }
            }
            let bytes = match read_file_chunked(&path, MAX_THUMB_FALLBACK_BYTES) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("smartconnect-gui: gallery thumb read failed for {} ({} B): {e}", item.rel_path, item.size);
                    return ThumbResult { thumb_bytes: None, duration_secs: None };
                }
            };
            let pb = match decode_bytes_to_pixbuf(&bytes, None, Some(THUMB_MAX_PX)) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("smartconnect-gui: gallery thumb decode failed for {} ({} B): {e}", item.rel_path, item.size);
                    return ThumbResult { thumb_bytes: None, duration_secs: None };
                }
            };
            match encode_thumb(&pb) {
                Ok((ext, encoded)) => {
                    let dst = if ext == "png" { &cache_png } else { &cache_jpg };
                    write_atomic_bytes(dst, &encoded);
                    ThumbResult { thumb_bytes: Some(encoded), duration_secs: None }
                }
                Err(e) => {
                    eprintln!("smartconnect-gui: gallery thumb encode failed for {} ({} B): {e}", item.rel_path, item.size);
                    ThumbResult { thumb_bytes: None, duration_secs: None }
                }
            }
        }
        MediaKind::Video => {
            let duration_secs = match std::fs::read_to_string(&cache_dur) {
                Ok(s) => s.trim().parse::<u64>().ok(),
                Err(_) => {
                    let dur = probe_video_duration(&path);
                    let marker = dur.map_or_else(|| "none".to_owned(), |d| d.to_string());
                    write_atomic_bytes(&cache_dur, marker.as_bytes());
                    dur
                }
            };
            let thumb_bytes = match load_cached_thumb(&cache_jpg, &cache_png) {
                Some(cached) => Some(cached),
                None => match extract_video_poster(&path, &cache_jpg) {
                    Ok(bytes) => Some(bytes),
                    Err(e) => {
                        eprintln!("smartconnect-gui: gallery video poster failed for {} ({} B): {e}", item.rel_path, item.size);
                        None
                    }
                },
            };
            ThumbResult { thumb_bytes, duration_secs }
        }
    }
}

fn load_full_image_blocking(path: PathBuf) -> Result<Vec<u8>, String> {
    read_file_chunked(&path, MAX_VIEWER_IMAGE_BYTES).map_err(|e| format!("{e}"))
}

fn texture_from_encoded(bytes: &[u8]) -> Result<gdk::Texture, String> {
    let gbytes = glib::Bytes::from(bytes);
    gdk::Texture::from_bytes(&gbytes).map_err(|e| format!("{e}"))
}

fn full_texture_from_bytes(bytes: &[u8]) -> Result<gdk::Texture, String> {
    let pb = decode_bytes_to_pixbuf(bytes, None, None)?;
    Ok(gdk::Texture::for_pixbuf(&pb))
}

// ── Full-window media viewer overlay ────────────────────────────────────────

struct ViewerItem {
    path: PathBuf,
    item: MediaItem,
    thumb: Option<gdk::Texture>,
}

pub struct GalleryViewer {
    pub root: gtk::Box,
    toasts: adw::ToastOverlay,
    title_lbl: gtk::Label,
    meta_lbl: gtk::Label,
    prev_btn: gtk::Button,
    next_btn: gtk::Button,
    close_btn: gtk::Button,
    stage: gtk::Stack,
    image_pic: gtk::Picture,
    poster_pic: gtk::Picture,
    video_widget: gtk::Video,
    fallback_poster: gtk::Picture,
    fallback_note: gtk::Label,
    error_lbl: gtk::Label,
    items: RefCell<Vec<ViewerItem>>,
    index: Cell<usize>,
    load_gen: Cell<u64>,
    open_flag: Cell<bool>,
    media_stream: RefCell<Option<gtk::MediaFile>>,
    on_closed: RefCell<Option<Box<dyn Fn(usize)>>>,
}

impl GalleryViewer {
    pub fn build(toasts: &adw::ToastOverlay) -> Rc<Self> {
        let title_lbl = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .css_classes(["sc-gallery-viewer-title"])
            .build();
        let meta_lbl = gtk::Label::builder()
            .xalign(0.0)
            .css_classes(["sc-gallery-viewer-meta"])
            .build();
        let meta_col = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        meta_col.append(&title_lbl);
        meta_col.append(&meta_lbl);

        let copy_btn = gtk::Button::builder()
            .label("Copy")
            .css_classes(["sc-gallery-viewer-btn"])
            .valign(gtk::Align::Center)
            .build();
        let save_btn = gtk::Button::builder()
            .label("Save to computer")
            .css_classes(["sc-gallery-viewer-btn"])
            .valign(gtk::Align::Center)
            .build();
        let open_btn = gtk::Button::builder()
            .label("Open")
            .css_classes(["sc-gallery-viewer-btn"])
            .valign(gtk::Align::Center)
            .build();
        let close_ic = ModernIcon::new(IconKind::Close, 16);
        let close_btn = gtk::Button::builder()
            .child(close_ic.widget())
            .css_classes(["sc-gallery-viewer-circle"])
            .tooltip_text("Close (Esc)")
            .valign(gtk::Align::Center)
            .build();
        close_btn.update_property(&[gtk::accessible::Property::Label("Close viewer")]);

        let actions = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(SPACE_2)
            .valign(gtk::Align::Center)
            .build();
        actions.append(&copy_btn);
        actions.append(&save_btn);
        actions.append(&open_btn);
        actions.append(&close_btn);

        let top_bar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(SPACE_4)
            .margin_top(SPACE_6)
            .margin_bottom(SPACE_3)
            .margin_start(SPACE_6)
            .margin_end(SPACE_6)
            .valign(gtk::Align::Start)
            .build();
        top_bar.append(&meta_col);
        top_bar.append(&actions);

        let prev_ic = ModernIcon::new(IconKind::ChevronLeft, 18);
        let prev_btn = gtk::Button::builder()
            .child(prev_ic.widget())
            .css_classes(["sc-gallery-viewer-circle"])
            .tooltip_text("Previous (Left arrow)")
            .valign(gtk::Align::Center)
            .halign(gtk::Align::Start)
            .build();
        prev_btn.update_property(&[gtk::accessible::Property::Label("Previous item")]);

        let next_ic = ModernIcon::new(IconKind::ChevronRight, 18);
        let next_btn = gtk::Button::builder()
            .child(next_ic.widget())
            .css_classes(["sc-gallery-viewer-circle"])
            .tooltip_text("Next (Right arrow)")
            .valign(gtk::Align::Center)
            .halign(gtk::Align::End)
            .build();
        next_btn.update_property(&[gtk::accessible::Property::Label("Next item")]);

        let loading_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(SPACE_3)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        loading_box.append(&adw::Spinner::builder().width_request(32).height_request(32).build());

        let image_pic = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Contain)
            .can_shrink(true)
            .hexpand(true)
            .vexpand(true)
            .css_classes(["sc-gallery-viewer-media"])
            .overflow(gtk::Overflow::Hidden)
            .build();

        let poster_pic = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Contain)
            .can_shrink(true)
            .hexpand(true)
            .vexpand(true)
            .css_classes(["sc-gallery-viewer-media"])
            .overflow(gtk::Overflow::Hidden)
            .build();
        let play_ic = ModernIcon::new(IconKind::Play, 26);
        let play_btn = gtk::Button::builder()
            .child(play_ic.widget())
            .css_classes(["sc-gallery-viewer-play"])
            .tooltip_text("Play video")
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        play_btn.update_property(&[gtk::accessible::Property::Label("Play video")]);
        let poster_overlay = gtk::Overlay::builder()
            .child(&poster_pic)
            .hexpand(true)
            .vexpand(true)
            .build();
        poster_overlay.add_overlay(&play_btn);

        let video_widget = gtk::Video::builder()
            .autoplay(true)
            .hexpand(true)
            .vexpand(true)
            .css_classes(["sc-gallery-viewer-media"])
            .overflow(gtk::Overflow::Hidden)
            .build();

        let fallback_poster = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Contain)
            .can_shrink(true)
            .hexpand(true)
            .vexpand(true)
            .css_classes(["sc-gallery-viewer-media"])
            .overflow(gtk::Overflow::Hidden)
            .build();
        let fallback_note = gtk::Label::builder()
            .label("In-app video playback requires the GTK4 media backend.")
            .wrap(true)
            .css_classes(["sc-gallery-viewer-meta"])
            .build();
        let fallback_open = gtk::Button::builder()
            .label("Open")
            .css_classes(["sc-gallery-viewer-btn"])
            .build();
        let fallback_bar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(SPACE_3)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::End)
            .margin_bottom(SPACE_6)
            .css_classes(["sc-gallery-viewer-note"])
            .build();
        fallback_bar.append(&fallback_note);
        fallback_bar.append(&fallback_open);
        let fallback_overlay = gtk::Overlay::builder()
            .child(&fallback_poster)
            .hexpand(true)
            .vexpand(true)
            .build();
        fallback_overlay.add_overlay(&fallback_bar);

        let err_ic = ModernIcon::new(IconKind::ImageOff, 32);
        err_ic.add_css_class("sc-gallery-viewer-meta");
        let error_lbl = gtk::Label::builder()
            .label("Could not load this file.")
            .wrap(true)
            .css_classes(["sc-gallery-viewer-meta"])
            .build();
        let retry_btn = gtk::Button::builder()
            .label("Try again")
            .css_classes(["sc-gallery-viewer-btn"])
            .build();
        let err_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(SPACE_3)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        err_box.append(err_ic.widget());
        err_box.append(&error_lbl);
        err_box.append(&retry_btn);

        let stage = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::None)
            .hexpand(true)
            .vexpand(true)
            .build();
        stage.add_named(&loading_box, Some("loading"));
        stage.add_named(&image_pic, Some("image"));
        stage.add_named(&poster_overlay, Some("video_poster"));
        stage.add_named(&video_widget, Some("video_player"));
        stage.add_named(&fallback_overlay, Some("video_fallback"));
        stage.add_named(&err_box, Some("error"));

        let center_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(SPACE_6)
            .margin_start(SPACE_6)
            .margin_end(SPACE_6)
            .margin_bottom(SPACE_8)
            .hexpand(true)
            .vexpand(true)
            .build();
        center_row.append(&prev_btn);
        center_row.append(&stage);
        center_row.append(&next_btn);

        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .vexpand(true)
            .visible(false)
            .css_classes(["sc-gallery-viewer"])
            .build();
        root.append(&top_bar);
        root.append(&center_row);

        let viewer = Rc::new(Self {
            root,
            toasts: toasts.clone(),
            title_lbl,
            meta_lbl,
            prev_btn,
            next_btn,
            close_btn,
            stage,
            image_pic,
            poster_pic,
            video_widget,
            fallback_poster,
            fallback_note,
            error_lbl,
            items: RefCell::new(Vec::new()),
            index: Cell::new(0),
            load_gen: Cell::new(0),
            open_flag: Cell::new(false),
            media_stream: RefCell::new(None),
            on_closed: RefCell::new(None),
        });

        viewer.connect_signals(&copy_btn, &save_btn, &open_btn, &fallback_open, &play_btn, &retry_btn);
        viewer
    }

    fn connect_signals(
        self: &Rc<Self>,
        copy_btn: &gtk::Button,
        save_btn: &gtk::Button,
        open_btn: &gtk::Button,
        fallback_open: &gtk::Button,
        play_btn: &gtk::Button,
        retry_btn: &gtk::Button,
    ) {
        let weak = Rc::downgrade(self);
        self.close_btn.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.close();
            }
        });
        let weak = Rc::downgrade(self);
        self.prev_btn.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.step(-1);
            }
        });
        let weak = Rc::downgrade(self);
        self.next_btn.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.step(1);
            }
        });
        let weak = Rc::downgrade(self);
        copy_btn.connect_clicked(move |b| {
            if let Some(v) = weak.upgrade() {
                v.copy_current(b);
            }
        });
        let weak = Rc::downgrade(self);
        save_btn.connect_clicked(move |b| {
            if let Some(v) = weak.upgrade() {
                v.save_current(b);
            }
        });
        for btn in [open_btn, fallback_open] {
            let weak = Rc::downgrade(self);
            btn.connect_clicked(move |b| {
                if let Some(v) = weak.upgrade() {
                    v.open_current_external(b);
                }
            });
        }
        let weak = Rc::downgrade(self);
        play_btn.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.play_current_video();
            }
        });
        let weak = Rc::downgrade(self);
        retry_btn.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.show_current();
            }
        });

        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        click.connect_released(move |_, _, x, y| {
            let Some(v) = weak.upgrade() else { return };
            if !v.is_open() {
                return;
            }
            let pt = gtk::graphene::Point::new(x as f32, y as f32);
            let inside_stage = v.stage.compute_bounds(&v.root).is_some_and(|b| b.contains_point(&pt));
            let inside_controls = v.prev_btn.compute_bounds(&v.root).is_some_and(|b| b.contains_point(&pt))
                || v.next_btn.compute_bounds(&v.root).is_some_and(|b| b.contains_point(&pt))
                || v.close_btn.compute_bounds(&v.root).is_some_and(|b| b.contains_point(&pt));
            if !inside_stage && !inside_controls && y > 80.0 {
                v.close();
            }
        });
        self.root.add_controller(click);
    }

    pub fn is_open(&self) -> bool {
        self.open_flag.get()
    }

    fn open_with(self: &Rc<Self>, items: Vec<ViewerItem>, start_index: usize, on_closed: Box<dyn Fn(usize)>) {
        if items.is_empty() {
            return;
        }
        let idx = start_index.min(items.len() - 1);
        *self.items.borrow_mut() = items;
        *self.on_closed.borrow_mut() = Some(on_closed);
        self.index.set(idx);
        self.open_flag.set(true);
        self.root.set_visible(true);
        self.show_current();
        self.close_btn.grab_focus();
    }

    pub fn close(&self) {
        if !self.open_flag.replace(false) {
            return;
        }
        self.load_gen.set(self.load_gen.get().wrapping_add(1));
        self.stop_video();
        self.image_pic.set_paintable(None::<&gdk::Paintable>);
        self.poster_pic.set_paintable(None::<&gdk::Paintable>);
        self.fallback_poster.set_paintable(None::<&gdk::Paintable>);
        self.root.set_visible(false);
        let idx = self.index.get();
        self.items.borrow_mut().clear();
        if let Some(cb) = self.on_closed.borrow_mut().take() {
            cb(idx);
        }
    }

    pub fn step(self: &Rc<Self>, delta: isize) {
        if !self.is_open() {
            return;
        }
        let len = self.items.borrow().len();
        if len == 0 {
            return;
        }
        let cur = self.index.get() as isize;
        let next = cur + delta;
        if next < 0 || next >= len as isize {
            return;
        }
        self.index.set(next as usize);
        self.show_current();
    }

    fn stop_video(&self) {
        if let Some(stream) = self.media_stream.borrow_mut().take() {
            stream.pause();
        }
        self.video_widget.set_media_stream(None::<&gtk::MediaStream>);
    }

    fn show_current(self: &Rc<Self>) {
        self.stop_video();
        let gen = self.load_gen.get().wrapping_add(1);
        self.load_gen.set(gen);

        let (path, item, thumb, len, idx) = {
            let items = self.items.borrow();
            let idx = self.index.get().min(items.len().saturating_sub(1));
            let Some(v) = items.get(idx) else { return };
            (v.path.clone(), v.item.clone(), v.thumb.clone(), items.len(), idx)
        };

        self.title_lbl.set_label(&item.name);
        self.meta_lbl.set_label(&format_date(item.mtime_secs));
        self.prev_btn.set_sensitive(idx > 0);
        self.next_btn.set_sensitive(idx + 1 < len);

        match item.kind {
            MediaKind::Photo => {
                self.image_pic.set_paintable(None::<&gdk::Paintable>);
                self.stage.set_visible_child_name("loading");
                let weak = Rc::downgrade(self);
                glib::spawn_future_local(async move {
                    let res = gio::spawn_blocking(move || load_full_image_blocking(path))
                        .await
                        .unwrap_or_else(|_| Err("Image loader failed".to_owned()));
                    let Some(v) = weak.upgrade() else { return };
                    if !v.is_open() || v.load_gen.get() != gen {
                        return;
                    }
                    match res.and_then(|bytes| full_texture_from_bytes(&bytes)) {
                        Ok(tex) => {
                            v.image_pic.set_paintable(Some(&tex));
                            v.stage.set_visible_child_name("image");
                        }
                        Err(err) => {
                            v.error_lbl.set_label(&format!("Could not load image: {err}"));
                            v.stage.set_visible_child_name("error");
                        }
                    }
                });
            }
            MediaKind::Video => {
                self.poster_pic.set_paintable(thumb.as_ref());
                self.fallback_poster.set_paintable(thumb.as_ref());
                self.stage.set_visible_child_name("video_poster");
                if thumb.is_none() {
                    let weak = Rc::downgrade(self);
                    let p = path.clone();
                    let it = item.clone();
                    glib::spawn_future_local(async move {
                        let res = gio::spawn_blocking(move || load_thumbnail_blocking(p, it)).await;
                        let Some(v) = weak.upgrade() else { return };
                        if !v.is_open() || v.load_gen.get() != gen {
                            return;
                        }
                        if let Ok(ThumbResult { thumb_bytes: Some(bytes), .. }) = res {
                            if let Ok(tex) = texture_from_encoded(&bytes) {
                                v.poster_pic.set_paintable(Some(&tex));
                                v.fallback_poster.set_paintable(Some(&tex));
                            }
                        }
                    });
                }
            }
        }
    }

    fn play_current_video(self: &Rc<Self>) {
        let Some((path, item)) = self.items.borrow().get(self.index.get()).map(|v| (v.path.clone(), v.item.clone())) else {
            return;
        };
        if item.kind != MediaKind::Video {
            return;
        }
        self.stop_video();
        let gen = self.load_gen.get();
        let media = gtk::MediaFile::for_filename(&path);
        let weak = Rc::downgrade(self);
        media.connect_error_notify(move |m| {
            let Some(v) = weak.upgrade() else { return };
            if !v.is_open() || v.load_gen.get() != gen {
                return;
            }
            if let Some(err) = m.error() {
                v.stop_video();
                v.fallback_note.set_label(&format!("Can't play here ({err}). Open it in your video player."));
                v.stage.set_visible_child_name("video_fallback");
            }
        });
        if let Some(err) = media.error() {
            self.fallback_note.set_label(&format!("Can't play here ({err}). Open it in your video player."));
            self.stage.set_visible_child_name("video_fallback");
            return;
        }
        self.video_widget.set_media_stream(Some(&media));
        *self.media_stream.borrow_mut() = Some(media.clone());
        self.stage.set_visible_child_name("video_player");
        media.play();
    }

    fn copy_current(self: &Rc<Self>, btn: &gtk::Button) {
        let Some((path, item)) = self.items.borrow().get(self.index.get()).map(|v| (v.path.clone(), v.item.clone())) else {
            return;
        };
        let clipboard = gtk::prelude::WidgetExt::display(btn).clipboard();
        if item.kind == MediaKind::Video {
            let file = gio::File::for_path(&path);
            let provider = gdk::ContentProvider::for_value(&file.to_value());
            match clipboard.set_content(Some(&provider)) {
                Ok(()) => self.toasts.add_toast(adw::Toast::new(&format!("Copied {}", item.name))),
                Err(e) => self.toasts.add_toast(adw::Toast::new(&format!("Could not copy {}: {e}", item.name))),
            }
            return;
        }
        if let Some(tex) = self.image_pic.paintable().and_downcast::<gdk::Texture>() {
            clipboard.set_texture(&tex);
            self.toasts.add_toast(adw::Toast::new(&format!("Copied {}", item.name)));
            return;
        }
        let gen = self.load_gen.get();
        let weak = Rc::downgrade(self);
        let toasts = self.toasts.clone();
        glib::spawn_future_local(async move {
            let res = gio::spawn_blocking(move || load_full_image_blocking(path))
                .await
                .unwrap_or_else(|_| Err("Image loader failed".to_owned()));
            let Some(v) = weak.upgrade() else { return };
            if !v.is_open() || v.load_gen.get() != gen {
                return;
            }
            match res.and_then(|bytes| full_texture_from_bytes(&bytes)) {
                Ok(tex) => {
                    clipboard.set_texture(&tex);
                    toasts.add_toast(adw::Toast::new(&format!("Copied {}", item.name)));
                }
                Err(e) => {
                    toasts.add_toast(adw::Toast::new(&format!("Could not copy {}: {e}", item.name)));
                }
            }
        });
    }

    fn save_current(&self, btn: &gtk::Button) {
        let Some((src, name)) = self.items.borrow().get(self.index.get()).map(|v| (v.path.clone(), v.item.name.clone())) else {
            return;
        };
        let dialog = gtk::FileDialog::builder()
            .title("Save to computer")
            .initial_name(&name)
            .build();
        let parent = btn.root().and_downcast::<gtk::Window>();
        let toasts = self.toasts.clone();
        dialog.save(parent.as_ref(), gio::Cancellable::NONE, move |res| match res {
            Ok(file) => {
                let Some(dst) = file.path() else {
                    toasts.add_toast(adw::Toast::new("Could not save to that location"));
                    return;
                };
                let t = toasts.clone();
                let n = name.clone();
                glib::spawn_future_local(async move {
                    let copied = gio::spawn_blocking(move || copy_file_chunked(&src, &dst))
                        .await
                        .unwrap_or_else(|_| Err(io::Error::other("copy thread failed")));
                    match copied {
                        Ok(()) => t.add_toast(adw::Toast::new(&format!("Saved {n}"))),
                        Err(e) => t.add_toast(adw::Toast::new(&format!("Could not save {n}: {e}"))),
                    }
                });
            }
            Err(e) if !e.matches(gtk::DialogError::Dismissed) => {
                toasts.add_toast(adw::Toast::new(&format!("Could not open save dialog: {e}")));
            }
            Err(_) => {}
        });
    }

    fn open_current_external(&self, btn: &gtk::Button) {
        let Some(path) = self.items.borrow().get(self.index.get()).map(|v| v.path.clone()) else {
            return;
        };
        let parent = btn.root().and_downcast::<gtk::Window>();
        let toasts = self.toasts.clone();
        gtk::FileLauncher::new(Some(&gio::File::for_path(&path))).launch(
            parent.as_ref(),
            gio::Cancellable::NONE,
            move |res| {
                if let Err(e) = res {
                    if !e.matches(gtk::DialogError::Dismissed) {
                        toasts.add_toast(adw::Toast::new(&format!("Could not open file: {e}")));
                    }
                }
            },
        );
    }
}

// ── Gallery Page ────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum ThumbLoadState {
    Idle,
    Queued,
    Done,
}

struct ThumbSlot {
    button: gtk::Button,
    overlay: gtk::Overlay,
    stack: gtk::Stack,
    picture: gtk::Picture,
    badge: gtk::Box,
    badge_lbl: gtk::Label,
    item: MediaItem,
    path: PathBuf,
    texture: RefCell<Option<gdk::Texture>>,
    load_state: Cell<ThumbLoadState>,
}

struct ThumbJob {
    gen: u64,
    slot_idx: usize,
    path: PathBuf,
    item: MediaItem,
}

struct GalleryState {
    active: bool,
    dirty: bool,
    connected: bool,
    mounted: bool,
    mounting: bool,
    mount_dir: PathBuf,
    mount_banner: Option<String>,
    current_rel: String,
    filter: MediaFilter,
    loaded: Option<FolderListing>,
    filtered_indices: Vec<usize>,
    shown_count: usize,
    cache: HashMap<String, FolderListing>,
    cache_order: VecDeque<String>,
    loading_folder: bool,
    load_error: Option<String>,
    loading_more: bool,
    batch_pending: usize,
    gen: u64,
    in_flight: usize,
    queue: VecDeque<ThumbJob>,
    layout_avail_w: i32,
    folder_cols: i32,
    media_cols: i32,
    media_tile_side: i32,
    relayout_scheduled: bool,
    scan_scheduled: bool,
}

pub struct GalleryCallbacks {
    pub on_connect: Box<dyn Fn()>,
    pub on_mount: Box<dyn Fn()>,
}

pub struct GalleryPage {
    pub widget: gtk::Widget,
    viewer: Rc<GalleryViewer>,
    scroller: gtk::ScrolledWindow,
    // Header
    back_btn: gtk::Button,
    title_lbl: gtk::Label,
    subtitle_lbl: gtk::Label,
    crumb_box: gtk::Box,
    filter_row: gtk::Box,
    filter_all: gtk::ToggleButton,
    filter_photos: gtk::ToggleButton,
    filter_videos: gtk::ToggleButton,
    // States
    stack: gtk::Stack,
    // Disconnected / Unmounted
    unmounted_desc: gtk::Label,
    mount_btn: gtk::Button,
    mount_btn_spinner: adw::Spinner,
    mount_btn_lbl: gtk::Label,
    // Loading skeleton
    skeleton_folder_grid: gtk::Grid,
    skeleton_media_grid: gtk::Grid,
    // Error
    error_desc: gtk::Label,
    // Content
    column: gtk::Box,
    content_box: gtk::Box,
    folders_section: gtk::Box,
    folders_heading: gtk::Label,
    folder_grid: gtk::Grid,
    media_section: gtk::Box,
    media_grid: gtk::Grid,
    media_empty_lbl: gtk::Label,
    empty_box: gtk::Box,
    empty_lbl: gtk::Label,
    more_wrap: gtk::Box,
    more_btn: gtk::Button,
    more_spinner: adw::Spinner,
    more_lbl: gtk::Label,
    // Dynamic widgets
    folder_buttons: RefCell<Vec<(gtk::Button, gtk::DrawingArea)>>,
    slots: RefCell<Vec<Rc<ThumbSlot>>>,
    dark_notify_id: RefCell<Option<glib::SignalHandlerId>>,
    st: RefCell<GalleryState>,
    syncing_filter: Cell<bool>,
}

impl GalleryPage {
    pub fn build(toasts: &adw::ToastOverlay, cb: GalleryCallbacks) -> (Rc<Self>, gtk::Widget, Rc<GalleryViewer>) {
        let cb = Rc::new(cb);
        let viewer = GalleryViewer::build(toasts);

        // ── Header ──────────────────────────────────────────────────────────
        let back_ic = ModernIcon::new(IconKind::ArrowLeft, 18);
        let back_btn = gtk::Button::builder()
            .child(back_ic.widget())
            .css_classes(["sc-gallery-back"])
            .tooltip_text("Back (Esc)")
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        back_btn.update_property(&[gtk::accessible::Property::Label("Back to parent folder")]);

        let title_lbl = gtk::Label::builder()
            .label("Gallery")
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["sc-page-title"])
            .build();
        let subtitle_lbl = gtk::Label::builder()
            .label("Folders on your phone. Photos load when you open one.")
            .xalign(0.0)
            .wrap(true)
            .css_classes(["sc-page-desc"])
            .build();
        let crumb_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(2)
            .valign(gtk::Align::Center)
            .visible(false)
            .build();

        let title_col = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        title_col.append(&title_lbl);
        title_col.append(&subtitle_lbl);
        title_col.append(&crumb_box);

        let filter_all = gtk::ToggleButton::builder()
            .label("All")
            .active(true)
            .css_classes(["sc-gallery-filter"])
            .build();
        let filter_photos = gtk::ToggleButton::builder()
            .label("Photos")
            .group(&filter_all)
            .css_classes(["sc-gallery-filter"])
            .build();
        let filter_videos = gtk::ToggleButton::builder()
            .label("Videos")
            .group(&filter_all)
            .css_classes(["sc-gallery-filter"])
            .build();
        let filter_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(SPACE_2)
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        filter_row.append(&filter_all);
        filter_row.append(&filter_photos);
        filter_row.append(&filter_videos);

        let header_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(SPACE_4)
            .margin_bottom(SPACE_6)
            .valign(gtk::Align::Center)
            .build();
        header_row.append(&back_btn);
        header_row.append(&title_col);
        header_row.append(&filter_row);

        // ── Disconnected Screen ─────────────────────────────────────────────
        let disc_ic = ModernIcon::new(IconKind::Smartphone, 32);
        disc_ic.add_css_class("sc-icon-muted");
        let disc_title = gtk::Label::builder()
            .label("Phone disconnected")
            .css_classes(["sc-gallery-state-title"])
            .build();
        let disc_desc = gtk::Label::builder()
            .label("Connect your phone to browse its photos and videos.")
            .wrap(true)
            .justify(gtk::Justification::Center)
            .css_classes(["sc-gallery-state-desc"])
            .build();
        let connect_btn = primary_button("Connect phone");
        connect_btn.set_halign(gtk::Align::Center);
        {
            let cb = cb.clone();
            connect_btn.connect_clicked(move |_| (cb.on_connect)());
        }
        let disc_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(SPACE_3)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .margin_top(SPACE_8)
            .margin_bottom(SPACE_8)
            .build();
        disc_box.append(disc_ic.widget());
        disc_box.append(&disc_title);
        disc_box.append(&disc_desc);
        disc_box.append(&connect_btn);

        // ── Unmounted Screen ────────────────────────────────────────────────
        let unmnt_ic = ModernIcon::new(IconKind::Folder, 32);
        unmnt_ic.add_css_class("sc-icon-muted");
        let unmnt_title = gtk::Label::builder()
            .label("Phone storage isn't mounted")
            .css_classes(["sc-gallery-state-title"])
            .build();
        let unmounted_desc = gtk::Label::builder()
            .label("Mount your phone's storage to browse folders and media.")
            .wrap(true)
            .justify(gtk::Justification::Center)
            .max_width_chars(54)
            .css_classes(["sc-gallery-state-desc"])
            .build();
        let mount_btn_spinner = adw::Spinner::builder()
            .width_request(16)
            .height_request(16)
            .visible(false)
            .build();
        let mount_btn_lbl = gtk::Label::builder().label("Mount storage").build();
        let mount_btn_inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(SPACE_2)
            .halign(gtk::Align::Center)
            .build();
        mount_btn_inner.append(&mount_btn_spinner);
        mount_btn_inner.append(&mount_btn_lbl);
        let mount_btn = gtk::Button::builder()
            .child(&mount_btn_inner)
            .css_classes(["sc-btn-primary"])
            .height_request(crate::tokens::HEIGHT_BTN_DEFAULT)
            .halign(gtk::Align::Center)
            .build();
        {
            let cb = cb.clone();
            mount_btn.connect_clicked(move |_| (cb.on_mount)());
        }
        let unmnt_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(SPACE_3)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .margin_top(SPACE_8)
            .margin_bottom(SPACE_8)
            .build();
        unmnt_box.append(unmnt_ic.widget());
        unmnt_box.append(&unmnt_title);
        unmnt_box.append(&unmounted_desc);
        unmnt_box.append(&mount_btn);

        // ── Skeleton Loading Grids ──────────────────────────────────────────
        let skeleton_folder_grid = gtk::Grid::builder()
            .row_spacing(FOLDER_GAP)
            .column_spacing(FOLDER_GAP)
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .build();
        for i in 0..8 {
            let wrap = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(SPACE_2)
                .width_request(FOLDER_CELL_W)
                .halign(gtk::Align::Center)
                .build();
            let art = skeleton(ROOT_FOLDER_ICON_W, ROOT_FOLDER_ICON_H);
            art.set_halign(gtk::Align::Center);
            let line = skeleton(78, 12);
            line.set_halign(gtk::Align::Center);
            wrap.append(&art);
            wrap.append(&line);
            skeleton_folder_grid.attach(&wrap, i % 6, i / 6, 1, 1);
        }

        let skeleton_media_grid = gtk::Grid::builder()
            .row_spacing(MEDIA_GAP)
            .column_spacing(MEDIA_GAP)
            .column_homogeneous(true)
            .row_homogeneous(true)
            .hexpand(true)
            .valign(gtk::Align::Start)
            .visible(false)
            .build();
        for i in 0..12 {
            let s = skeleton(MEDIA_MIN_TILE, MEDIA_MIN_TILE);
            s.add_css_class("sc-gallery-tile-frame");
            skeleton_media_grid.attach(&s, i % 6, i / 6, 1, 1);
        }

        let loading_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(SPACE_4)
            .valign(gtk::Align::Start)
            .build();
        loading_box.append(&skeleton_folder_grid);
        loading_box.append(&skeleton_media_grid);

        // ── Error State ─────────────────────────────────────────────────────
        let err_ic = ModernIcon::new(IconKind::ImageOff, 32);
        err_ic.add_css_class("sc-icon-muted");
        let err_title = gtk::Label::builder()
            .label("Couldn't load this folder")
            .css_classes(["sc-gallery-state-title"])
            .build();
        let error_desc = gtk::Label::builder()
            .label("")
            .wrap(true)
            .justify(gtk::Justification::Center)
            .max_width_chars(56)
            .css_classes(["sc-gallery-state-desc"])
            .build();
        let retry_btn = primary_button("Try again");
        retry_btn.set_halign(gtk::Align::Center);
        let err_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(SPACE_3)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .margin_top(SPACE_8)
            .margin_bottom(SPACE_8)
            .build();
        err_box.append(err_ic.widget());
        err_box.append(&err_title);
        err_box.append(&error_desc);
        err_box.append(&retry_btn);

        // ── Loaded Content: Separate Folders + Photos and videos ────────────
        let folders_heading = gtk::Label::builder()
            .label("Folders")
            .xalign(0.0)
            .css_classes(["sc-gallery-section-title"])
            .visible(false)
            .build();
        let folder_grid = gtk::Grid::builder()
            .row_spacing(FOLDER_GAP)
            .column_spacing(FOLDER_GAP)
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .build();
        let folders_section = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(SPACE_3)
            .valign(gtk::Align::Start)
            .visible(false)
            .build();
        folders_section.append(&folders_heading);
        folders_section.append(&folder_grid);

        let media_heading = gtk::Label::builder()
            .label("Photos and videos")
            .xalign(0.0)
            .css_classes(["sc-gallery-section-title"])
            .build();
        let media_meta = gtk::Label::builder()
            .label("Newest first")
            .xalign(0.0)
            .css_classes(["sc-gallery-section-meta"])
            .build();
        let media_head_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(SPACE_2)
            .valign(gtk::Align::Baseline)
            .build();
        media_head_row.append(&media_heading);
        media_head_row.append(&media_meta);

        let media_grid = gtk::Grid::builder()
            .row_spacing(MEDIA_GAP)
            .column_spacing(MEDIA_GAP)
            .column_homogeneous(true)
            .row_homogeneous(true)
            .hexpand(true)
            .valign(gtk::Align::Start)
            .visible(false)
            .build();

        let media_empty_lbl = gtk::Label::builder()
            .label("")
            .xalign(0.0)
            .margin_top(SPACE_2)
            .margin_bottom(SPACE_2)
            .css_classes(["sc-gallery-state-desc"])
            .visible(false)
            .build();

        let more_spinner = adw::Spinner::builder()
            .width_request(16)
            .height_request(16)
            .visible(false)
            .build();
        let more_lbl = gtk::Label::builder().label("Show more").build();
        let more_inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(SPACE_2)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        more_inner.append(&more_spinner);
        more_inner.append(&more_lbl);
        let more_btn = gtk::Button::builder()
            .child(&more_inner)
            .css_classes(["sc-gallery-more"])
            .halign(gtk::Align::Center)
            .build();
        let more_wrap = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .halign(gtk::Align::Center)
            .margin_top(SPACE_6)
            .margin_bottom(SPACE_4)
            .visible(false)
            .build();
        more_wrap.append(&more_btn);

        let media_section = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(SPACE_3)
            .valign(gtk::Align::Start)
            .visible(false)
            .build();
        media_section.append(&media_head_row);
        media_section.append(&media_grid);
        media_section.append(&media_empty_lbl);
        media_section.append(&more_wrap);

        let empty_ic = ModernIcon::new(IconKind::Folder, 24);
        empty_ic.add_css_class("sc-icon-muted");
        let empty_lbl = gtk::Label::builder()
            .label("This folder is empty.")
            .css_classes(["sc-gallery-state-desc"])
            .build();
        let empty_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(SPACE_3)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .margin_top(SPACE_8)
            .margin_bottom(SPACE_8)
            .visible(false)
            .build();
        empty_box.append(empty_ic.widget());
        empty_box.append(&empty_lbl);

        let content_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(SPACE_6)
            .valign(gtk::Align::Start)
            .hexpand(true)
            .build();
        content_box.append(&folders_section);
        content_box.append(&media_section);
        content_box.append(&empty_box);

        // ── State Stack (`vhomogeneous = false` avoids blank vertical gaps) ─
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::None)
            .vhomogeneous(false)
            .hhomogeneous(false)
            .hexpand(true)
            .vexpand(true)
            .build();
        stack.add_named(&disc_box, Some("disconnected"));
        stack.add_named(&unmnt_box, Some("unmounted"));
        stack.add_named(&loading_box, Some("loading"));
        stack.add_named(&err_box, Some("error"));
        stack.add_named(&content_box, Some("content"));

        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(0)
            .margin_top(CONTENT_PAD_TOP)
            .margin_bottom(CONTENT_PAD_BOTTOM)
            .margin_start(CONTENT_PAD_HORIZ)
            .margin_end(CONTENT_PAD_HORIZ)
            .hexpand(true)
            .vexpand(true)
            .build();
        column.append(&header_row);
        column.append(&stack);

        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::External)
            .min_content_width(240)
            .propagate_natural_width(false)
            .vexpand(true)
            .hexpand(true)
            .child(&column)
            .build();

        let (initial_m_cols, initial_side) = media_grid_metrics(920);
        let page = Rc::new(Self {
            widget: scroller.clone().upcast(),
            viewer: viewer.clone(),
            scroller,
            back_btn,
            title_lbl,
            subtitle_lbl,
            crumb_box,
            filter_row,
            filter_all,
            filter_photos,
            filter_videos,
            stack,
            unmounted_desc,
            mount_btn,
            mount_btn_spinner,
            mount_btn_lbl,
            skeleton_folder_grid,
            skeleton_media_grid,
            error_desc,
            column,
            content_box,
            folders_section,
            folders_heading,
            folder_grid,
            media_section,
            media_grid,
            media_empty_lbl,
            empty_box,
            empty_lbl,
            more_wrap,
            more_btn,
            more_spinner,
            more_lbl,
            folder_buttons: RefCell::new(Vec::new()),
            slots: RefCell::new(Vec::new()),
            dark_notify_id: RefCell::new(None),
            st: RefCell::new(GalleryState {
                active: false,
                dirty: true,
                connected: false,
                mounted: false,
                mounting: false,
                mount_dir: PathBuf::new(),
                mount_banner: None,
                current_rel: String::new(),
                filter: MediaFilter::All,
                loaded: None,
                filtered_indices: Vec::new(),
                shown_count: 0,
                cache: HashMap::new(),
                cache_order: VecDeque::new(),
                loading_folder: false,
                load_error: None,
                loading_more: false,
                batch_pending: 0,
                gen: 0,
                in_flight: 0,
                queue: VecDeque::new(),
                layout_avail_w: 920,
                folder_cols: folder_columns(920),
                media_cols: initial_m_cols,
                media_tile_side: initial_side,
                relayout_scheduled: false,
                scan_scheduled: false,
            }),
            syncing_filter: Cell::new(false),
        });

        page.connect_signals(&retry_btn);
        let w = page.widget.clone();
        (page, w, viewer)
    }

    fn connect_signals(self: &Rc<Self>, retry_btn: &gtk::Button) {
        let weak = Rc::downgrade(self);
        self.back_btn.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.go_back();
            }
        });
        let weak = Rc::downgrade(self);
        retry_btn.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                let rel = p.st.borrow().current_rel.clone();
                p.load_folder_fresh(&rel, true);
            }
        });
        let weak = Rc::downgrade(self);
        self.more_btn.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.show_more();
            }
        });
        for (btn, filter) in [
            (&self.filter_all, MediaFilter::All),
            (&self.filter_photos, MediaFilter::Photos),
            (&self.filter_videos, MediaFilter::Videos),
        ] {
            let weak = Rc::downgrade(self);
            btn.connect_toggled(move |b| {
                if !b.is_active() {
                    return;
                }
                if let Some(p) = weak.upgrade() {
                    if !p.syncing_filter.get() {
                        p.set_filter(filter);
                    }
                }
            });
        }

        // Responsive column reflow via ScrolledWindow's hadjustment page-size (0 idle CPU).
        let weak = Rc::downgrade(self);
        self.scroller.hadjustment().connect_page_size_notify(move |_| {
            if let Some(p) = weak.upgrade() {
                p.schedule_relayout();
            }
        });

        // Viewport-aware lazy thumbnail loading on scroll or viewport height resize.
        let weak = Rc::downgrade(self);
        self.scroller.vadjustment().connect_value_changed(move |_| {
            if let Some(p) = weak.upgrade() {
                p.schedule_visible_scan();
            }
        });
        let weak = Rc::downgrade(self);
        self.scroller.vadjustment().connect_page_size_notify(move |_| {
            if let Some(p) = weak.upgrade() {
                p.schedule_visible_scan();
            }
        });

        // Live theme switch redraws all macOS-style accent folders immediately.
        let weak = Rc::downgrade(self);
        let id = adw::StyleManager::default().connect_dark_notify(move |_| {
            if let Some(p) = weak.upgrade() {
                for (_, art) in p.folder_buttons.borrow().iter() {
                    art.queue_draw();
                }
            }
        });
        *self.dark_notify_id.borrow_mut() = Some(id);
    }

    fn current_avail_width(&self) -> i32 {
        let sc_w = self.scroller.width();
        let raw = if sc_w > 0 {
            sc_w
        } else {
            self.scroller.hadjustment().page_size().round() as i32
        };
        if raw <= 0 {
            920
        } else {
            (raw - CONTENT_PAD_HORIZ * 2).max(MEDIA_MIN_TILE)
        }
    }

    fn schedule_relayout(self: &Rc<Self>) {
        if self.st.borrow().relayout_scheduled {
            return;
        }
        self.st.borrow_mut().relayout_scheduled = true;
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(p) = weak.upgrade() else { return };
            p.st.borrow_mut().relayout_scheduled = false;
            p.apply_responsive_layout(false);
        });
    }

    fn apply_responsive_layout(self: &Rc<Self>, force: bool) {
        let avail_w = self.current_avail_width();
        let is_root = self.st.borrow().current_rel.is_empty();
        let f_cols = if is_root { root_folder_columns(avail_w) } else { folder_columns(avail_w) };
        let (m_cols, tile_side) = media_grid_metrics(avail_w);

        let changed = {
            let mut st = self.st.borrow_mut();
            let diff = st.folder_cols != f_cols || st.media_cols != m_cols || (st.media_tile_side - tile_side).abs() >= 2;
            st.layout_avail_w = avail_w;
            st.folder_cols = f_cols;
            st.media_cols = m_cols;
            st.media_tile_side = tile_side;
            diff
        };
        if !force && !changed {
            return;
        }

        self.relayout_folder_grid(&self.folder_grid, f_cols);
        self.relayout_grid_children(&self.skeleton_folder_grid, f_cols, None);
        self.relayout_grid_children(&self.skeleton_media_grid, m_cols, Some(tile_side));
        self.relayout_media_grid(m_cols, tile_side);
        self.scroller.hadjustment().set_value(0.0);
        self.schedule_visible_scan();
    }

    fn relayout_folder_grid(&self, grid: &gtk::Grid, cols: i32) {
        while let Some(child) = grid.first_child() {
            grid.remove(&child);
        }
        let buttons = self.folder_buttons.borrow();
        for (i, (btn, _)) in buttons.iter().enumerate() {
            let idx = i as i32;
            grid.attach(btn, idx % cols, idx / cols, 1, 1);
        }
    }

    fn relayout_grid_children(&self, grid: &gtk::Grid, cols: i32, square_side: Option<i32>) {
        let mut children = Vec::new();
        let mut cur = grid.first_child();
        while let Some(w) = cur {
            cur = w.next_sibling();
            children.push(w);
        }
        for w in &children {
            grid.remove(w);
        }
        for (i, w) in children.into_iter().enumerate() {
            if let Some(side) = square_side {
                w.set_size_request(side, side);
            }
            let idx = i as i32;
            grid.attach(&w, idx % cols, idx / cols, 1, 1);
        }
    }

    fn relayout_media_grid(&self, cols: i32, tile_side: i32) {
        while let Some(child) = self.media_grid.first_child() {
            self.media_grid.remove(&child);
        }
        let slots = self.slots.borrow();
        for (i, slot) in slots.iter().enumerate() {
            slot.overlay.set_size_request(tile_side, tile_side);
            slot.button.set_size_request(tile_side, tile_side);
            let idx = i as i32;
            self.media_grid.attach(&slot.button, idx % cols, idx / cols, 1, 1);
        }
    }

    /// Called by `Ui` when Gallery becomes visible or hidden.
    /// Zero filesystem I/O happens while `active == false`.
    pub fn set_active(self: &Rc<Self>, active: bool) {
        let should_refresh = {
            let mut st = self.st.borrow_mut();
            let was = std::mem::replace(&mut st.active, active);
            if !active {
                false
            } else {
                !was && (st.dirty || (!st.loading_folder && st.loaded.is_none()))
            }
        };
        if should_refresh {
            self.sync_view_for_state();
        } else if active {
            self.apply_responsive_layout(false);
            self.update_more_button();
            self.schedule_visible_scan();
            self.pump_thumb_queue();
        }
    }

    /// Updates connection / mount state from `Ui` / `MountService`.
    /// Never probes disk unless the Gallery tab is currently active.
    pub fn notify_link_changed(
        self: &Rc<Self>,
        connected: bool,
        mounted: bool,
        mounting: bool,
        mount_dir: PathBuf,
        banner: Option<String>,
    ) {
        let (active, need_sync, lost_mount) = {
            let mut st = self.st.borrow_mut();
            let changed = st.connected != connected
                || st.mounted != mounted
                || st.mounting != mounting
                || st.mount_dir != mount_dir
                || st.mount_banner != banner;
            let lost_mount = (st.mounted && !mounted) || (st.connected && !connected) || st.mount_dir != mount_dir;
            st.connected = connected;
            st.mounted = mounted;
            st.mounting = mounting;
            st.mount_dir = mount_dir;
            st.mount_banner = banner;
            if lost_mount {
                st.cache.clear();
                st.cache_order.clear();
                st.loaded = None;
                st.filtered_indices.clear();
                st.shown_count = 0;
                st.load_error = None;
                st.queue.clear();
                st.gen = st.gen.wrapping_add(1);
                st.dirty = true;
            } else if changed {
                st.dirty = true;
            }
            (st.active, changed, lost_mount)
        };
        if lost_mount && self.viewer.is_open() {
            self.viewer.close();
        }
        if active && need_sync {
            self.sync_view_for_state();
        }
    }

    /// Goes back one folder level if inside a subfolder; returns `true` if handled.
    pub fn go_back(self: &Rc<Self>) -> bool {
        let current = self.st.borrow().current_rel.clone();
        if current.is_empty() {
            return false;
        }
        let parent = parent_rel(&current);
        self.open_folder(&parent);
        true
    }

    fn sync_view_for_state(self: &Rc<Self>) {
        let (connected, mounted, mounting, banner, rel) = {
            let mut st = self.st.borrow_mut();
            st.dirty = false;
            (st.connected, st.mounted, st.mounting, st.mount_banner.clone(), st.current_rel.clone())
        };

        if !connected {
            self.render_header("", false);
            self.stack.set_visible_child_name("disconnected");
            return;
        }
        if !mounted {
            self.render_header("", false);
            self.mount_btn.set_sensitive(!mounting);
            self.mount_btn_spinner.set_visible(mounting);
            self.mount_btn_lbl.set_label(if mounting { "Mounting…" } else { "Mount storage" });
            let msg = banner.unwrap_or_else(|| "Mount your phone's storage to browse folders and media.".to_owned());
            self.unmounted_desc.set_label(&msg);
            self.stack.set_visible_child_name("unmounted");
            return;
        }

        let cached = self.st.borrow().cache.get(&rel).cloned();
        if let Some(listing) = cached {
            self.apply_listing(&rel, listing, false);
        } else {
            self.load_folder_fresh(&rel, false);
        }
    }

    fn open_folder(self: &Rc<Self>, rel: &str) {
        let cached = {
            let mut st = self.st.borrow_mut();
            if st.current_rel != rel {
                st.filter = MediaFilter::All;
                self.sync_filter_buttons(MediaFilter::All);
            }
            st.current_rel = rel.to_owned();
            st.load_error = None;
            st.gen = st.gen.wrapping_add(1);
            st.queue.clear();
            st.loading_more = false;
            st.batch_pending = 0;
            st.cache.get(rel).cloned()
        };
        if let Some(listing) = cached {
            self.apply_listing(rel, listing, true);
        } else {
            self.load_folder_fresh(rel, true);
        }
    }

    fn load_folder_fresh(self: &Rc<Self>, rel: &str, reset_scroll: bool) {
        let (mount_root, gen) = {
            let mut st = self.st.borrow_mut();
            if !st.connected || !st.mounted {
                return;
            }
            st.current_rel = rel.to_owned();
            st.loading_folder = true;
            st.load_error = None;
            st.loaded = None;
            st.filtered_indices.clear();
            st.shown_count = 0;
            st.loading_more = false;
            st.batch_pending = 0;
            st.queue.clear();
            st.gen = st.gen.wrapping_add(1);
            (st.mount_dir.clone(), st.gen)
        };

        if reset_scroll {
            self.scroller.vadjustment().set_value(0.0);
        }
        self.clear_media_grid();
        self.clear_folder_grid();
        self.more_wrap.set_visible(false);
        self.render_header(rel, false);
        self.apply_responsive_layout(false);
        let is_root = rel.is_empty();
        self.skeleton_folder_grid.set_visible(is_root);
        self.skeleton_media_grid.set_visible(!is_root);
        self.stack.set_visible_child_name("loading");

        let rel_owned = rel.to_owned();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let r = rel_owned.clone();
            let result = gio::spawn_blocking(move || list_folder(&mount_root, &r))
                .await
                .unwrap_or_else(|_| Err("Folder reader failed".to_owned()));
            let Some(p) = weak.upgrade() else { return };
            if p.st.borrow().gen != gen {
                return;
            }
            p.st.borrow_mut().loading_folder = false;
            match result {
                Ok(listing) => {
                    p.store_folder_cache(&rel_owned, &listing);
                    p.apply_listing(&rel_owned, listing, reset_scroll);
                }
                Err(err) => {
                    eprintln!("smartconnect-gui: gallery list_folder failed for '{rel_owned}': {err}");
                    p.st.borrow_mut().load_error = Some(err.clone());
                    p.error_desc.set_label(&err);
                    p.stack.set_visible_child_name("error");
                }
            }
        });
    }

    fn store_folder_cache(&self, rel: &str, listing: &FolderListing) {
        let mut st = self.st.borrow_mut();
        st.cache.insert(rel.to_owned(), listing.clone());
        st.cache_order.retain(|k| k != rel);
        st.cache_order.push_back(rel.to_owned());
        while st.cache_order.len() > MAX_CACHED_FOLDERS {
            if let Some(evicted) = st.cache_order.pop_front() {
                st.cache.remove(&evicted);
            }
        }
    }

    fn set_filter(self: &Rc<Self>, filter: MediaFilter) {
        let (rel, listing) = {
            let mut st = self.st.borrow_mut();
            if st.filter == filter {
                return;
            }
            st.filter = filter;
            let Some(loaded) = st.loaded.clone() else { return };
            (st.current_rel.clone(), loaded)
        };
        self.apply_listing(&rel, listing, true);
    }

    fn sync_filter_buttons(&self, filter: MediaFilter) {
        self.syncing_filter.set(true);
        self.filter_all.set_active(filter == MediaFilter::All);
        self.filter_photos.set_active(filter == MediaFilter::Photos);
        self.filter_videos.set_active(filter == MediaFilter::Videos);
        self.syncing_filter.set(false);
    }

    fn apply_listing(self: &Rc<Self>, rel: &str, listing: FolderListing, reset_scroll: bool) {
        let is_root = rel.is_empty();
        let avail_w = self.current_avail_width();
        let f_cols = if is_root { root_folder_columns(avail_w) } else { folder_columns(avail_w) };
        let (m_cols, tile_side) = media_grid_metrics(avail_w);

        let (filter, _gen) = {
            let mut st = self.st.borrow_mut();
            st.gen = st.gen.wrapping_add(1);
            st.queue.clear();
            st.loading_more = false;
            st.batch_pending = 0;
            st.layout_avail_w = avail_w;
            st.folder_cols = f_cols;
            st.media_cols = m_cols;
            st.media_tile_side = tile_side;
            st.filtered_indices = filter_media(&listing.media, st.filter);
            st.shown_count = 0;
            st.loaded = Some(listing.clone());
            (st.filter, st.gen)
        };

        if reset_scroll {
            self.scroller.vadjustment().set_value(0.0);
        }

        let has_subdirs = !listing.subdirs.is_empty();
        let has_any_media = !listing.media.is_empty();

        self.configure_folder_grid_mode(is_root);
        self.render_header(rel, !is_root && has_any_media);
        self.sync_filter_buttons(filter);

        // 1. Folders section (home fills evenly; inside folders stays compact 120px columns)
        self.clear_folder_grid();
        self.folders_heading.set_visible(!is_root && has_subdirs);
        if has_subdirs {
            let mut btns = Vec::with_capacity(listing.subdirs.len());
            for (i, dir) in listing.subdirs.iter().enumerate() {
                let (btn, art) = self.build_folder_tile(dir, is_root);
                let idx = i as i32;
                self.folder_grid.attach(&btn, idx % f_cols, idx / f_cols, 1, 1);
                btns.push((btn, art));
            }
            *self.folder_buttons.borrow_mut() = btns;
        }
        self.folders_section.set_visible(has_subdirs);

        // 2. Photos and videos section (first PAGE_SIZE matching items, newest first)
        self.clear_media_grid();
        let initial_added = if is_root { 0 } else { self.append_next_page(m_cols, tile_side) };
        if !is_root && has_any_media {
            self.media_section.set_visible(true);
            self.media_grid.set_visible(initial_added > 0);
            if initial_added == 0 {
                self.media_empty_lbl.set_label(match filter {
                    MediaFilter::Photos => "No photos in this folder.",
                    MediaFilter::Videos => "No videos in this folder.",
                    MediaFilter::All => "No photos or videos in this folder.",
                });
                self.media_empty_lbl.set_visible(true);
            } else {
                self.media_empty_lbl.set_visible(false);
            }
        } else {
            self.media_section.set_visible(false);
            self.media_grid.set_visible(false);
            self.media_empty_lbl.set_visible(false);
        }

        // 3. Entirely empty state
        let completely_empty = !has_subdirs && (is_root || !has_any_media);
        self.empty_box.set_visible(completely_empty);
        if completely_empty {
            self.empty_lbl.set_label(if is_root {
                "No folders found on this phone."
            } else {
                "This folder is empty."
            });
        }

        self.update_more_button();
        self.stack.set_visible_child_name("content");
        // Queue only thumbnails near the viewport once layout settles.
        self.schedule_visible_scan();
    }

    fn show_more(self: &Rc<Self>) {
        let (m_cols, tile_side) = {
            let mut st = self.st.borrow_mut();
            if st.loading_more || st.shown_count >= st.filtered_indices.len() {
                return;
            }
            st.loading_more = true;
            (st.media_cols, st.media_tile_side)
        };
        self.update_more_button();
        // Append the next 50 tiles underneath without rebuilding existing tiles or scrolling.
        let start_idx = self.slots.borrow().len();
        let added = self.append_next_page(m_cols, tile_side);
        if added == 0 {
            self.st.borrow_mut().loading_more = false;
            self.update_more_button();
            return;
        }
        self.media_grid.set_visible(true);
        // Queue visible newly appended tiles immediately; clear spinner when that batch finishes.
        let queued = self.enqueue_visible_thumbs(Some(start_idx));
        if queued > 0 {
            self.st.borrow_mut().batch_pending = queued;
        } else {
            self.st.borrow_mut().loading_more = false;
        }
        self.update_more_button();
        self.pump_thumb_queue();
    }

    fn append_next_page(self: &Rc<Self>, m_cols: i32, tile_side: i32) -> usize {
        let to_append: Vec<(MediaItem, PathBuf)> = {
            let mut st = self.st.borrow_mut();
            let Some(loaded) = st.loaded.as_ref() else { return 0 };
            let start = st.shown_count;
            let end = (start + PAGE_SIZE).min(st.filtered_indices.len());
            if start >= end {
                return 0;
            }
            let mount_dir = st.mount_dir.clone();
            let mut out = Vec::with_capacity(end - start);
            for offset in start..end {
                let item = loaded.media[st.filtered_indices[offset]].clone();
                if let Some(path) = safe_join(&mount_dir, &item.rel_path) {
                    out.push((item, path));
                }
            }
            st.shown_count = end;
            out
        };

        let count = to_append.len();
        for (item, path) in to_append {
            let slot_idx = self.slots.borrow().len();
            let slot = self.build_media_tile(slot_idx, item, path, tile_side);
            let idx = slot_idx as i32;
            self.media_grid.attach(&slot.button, idx % m_cols, idx / m_cols, 1, 1);
            self.slots.borrow_mut().push(slot);
        }
        count
    }

    fn schedule_visible_scan(self: &Rc<Self>) {
        if !self.st.borrow().active || self.st.borrow().scan_scheduled {
            return;
        }
        self.st.borrow_mut().scan_scheduled = true;
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(p) = weak.upgrade() else { return };
            p.st.borrow_mut().scan_scheduled = false;
            p.enqueue_visible_thumbs(None);
            p.pump_thumb_queue();
        });
    }

    /// Queues only `Idle` thumbnails whose row intersects the viewport (+ preload margin).
    fn enqueue_visible_thumbs(&self, force_from_idx: Option<usize>) -> usize {
        let (active, gen, cols, tile_side) = {
            let st = self.st.borrow();
            (st.active, st.gen, st.media_cols.max(1) as usize, st.media_tile_side.max(100))
        };
        if !active {
            return 0;
        }
        let vadj = self.scroller.vadjustment();
        let scroll_top = vadj.value();
        let page_h = vadj.page_size().max(720.0);
        let grid_y = self
            .media_grid
            .compute_bounds(&self.scroller)
            .map_or(0.0, |b| f64::from(b.y()) + scroll_top);

        let vis_top = (scroll_top - VIEWPORT_MARGIN_ABOVE).max(0.0);
        let vis_bot = scroll_top + page_h + VIEWPORT_MARGIN_BELOW;
        let row_pitch = f64::from(tile_side + MEDIA_GAP);
        let tile_h = f64::from(tile_side);

        let slots = self.slots.borrow();
        let mut to_queue = Vec::new();
        for (idx, slot) in slots.iter().enumerate() {
            if slot.load_state.get() != ThumbLoadState::Idle {
                continue;
            }
            let row = idx / cols;
            let y_top = grid_y + (row as f64) * row_pitch;
            let y_bot = y_top + tile_h;
            let near_screen = y_bot >= vis_top && y_top <= vis_bot;
            let is_fresh_page = force_from_idx.is_some_and(|start| idx >= start && idx < start + cols * 2);
            if near_screen || is_fresh_page {
                slot.load_state.set(ThumbLoadState::Queued);
                to_queue.push(ThumbJob {
                    gen,
                    slot_idx: idx,
                    path: slot.path.clone(),
                    item: slot.item.clone(),
                });
            }
        }
        let queued = to_queue.len();
        if queued > 0 {
            self.st.borrow_mut().queue.extend(to_queue);
        }
        queued
    }

    fn pump_thumb_queue(self: &Rc<Self>) {
        loop {
            let job = {
                let mut st = self.st.borrow_mut();
                if !st.active || st.in_flight >= MAX_CONCURRENT_THUMBS {
                    return;
                }
                let Some(next) = st.queue.pop_front() else { return };
                if next.gen != st.gen {
                    continue;
                }
                st.in_flight += 1;
                next
            };

            let weak = Rc::downgrade(self);
            glib::spawn_future_local(async move {
                let res = gio::spawn_blocking(move || load_thumbnail_blocking(job.path, job.item))
                    .await
                    .unwrap_or(ThumbResult { thumb_bytes: None, duration_secs: None });
                let Some(p) = weak.upgrade() else { return };
                let (stale, finish_batch) = {
                    let mut st = p.st.borrow_mut();
                    st.in_flight = st.in_flight.saturating_sub(1);
                    let stale = job.gen != st.gen;
                    let mut finish_batch = false;
                    if !stale && st.loading_more && st.batch_pending > 0 {
                        st.batch_pending -= 1;
                        if st.batch_pending == 0 {
                            st.loading_more = false;
                            finish_batch = true;
                        }
                    }
                    (stale, finish_batch)
                };
                if !stale {
                    p.apply_thumb_result(job.slot_idx, res);
                    if finish_batch {
                        p.update_more_button();
                    }
                }
                p.pump_thumb_queue();
            });
        }
    }

    fn apply_thumb_result(&self, slot_idx: usize, res: ThumbResult) {
        let Some(slot) = self.slots.borrow().get(slot_idx).cloned() else { return };
        slot.load_state.set(ThumbLoadState::Done);
        if let Some(secs) = res.duration_secs {
            slot.badge_lbl.set_label(&format_duration(secs));
            slot.badge_lbl.set_visible(true);
            slot.badge.set_visible(true);
        }
        match res.thumb_bytes.and_then(|b| texture_from_encoded(&b).ok()) {
            Some(tex) => {
                slot.picture.set_paintable(Some(&tex));
                *slot.texture.borrow_mut() = Some(tex);
                slot.stack.set_visible_child_name("image");
            }
            None => {
                slot.stack.set_visible_child_name("failed");
            }
        }
    }

    fn update_more_button(&self) {
        let st = self.st.borrow();
        let has_more = st.shown_count < st.filtered_indices.len();
        let loading = st.loading_more;
        self.more_wrap.set_visible(has_more || loading);
        self.more_btn.set_sensitive(!loading && has_more);
        self.more_spinner.set_visible(loading);
        self.more_lbl.set_label(if loading { "Loading…" } else { "Show more" });
    }

    fn render_header(self: &Rc<Self>, rel: &str, show_filters: bool) {
        let is_root = rel.is_empty();
        self.back_btn.set_visible(!is_root);
        self.filter_row.set_visible(show_filters);
        self.title_lbl.set_label(folder_display_name(rel));
        self.subtitle_lbl.set_visible(is_root);
        self.crumb_box.set_visible(!is_root);

        if !is_root {
            while let Some(child) = self.crumb_box.first_child() {
                self.crumb_box.remove(&child);
            }
            let parts = breadcrumb_parts(rel);
            let last = parts.len() - 1;
            for (i, (label, path)) in parts.into_iter().enumerate() {
                if i > 0 {
                    self.crumb_box.append(
                        &gtk::Label::builder()
                            .label("/")
                            .css_classes(["sc-gallery-crumb-sep"])
                            .build(),
                    );
                }
                if i == last {
                    self.crumb_box.append(
                        &gtk::Label::builder()
                            .label(&label)
                            .css_classes(["sc-gallery-crumb-current"])
                            .build(),
                    );
                } else {
                    let btn = gtk::Button::builder()
                        .label(&label)
                        .css_classes(["sc-gallery-crumb"])
                        .build();
                    let weak = Rc::downgrade(self);
                    btn.connect_clicked(move |_| {
                        if let Some(p) = weak.upgrade() {
                            p.open_folder(&path);
                        }
                    });
                    self.crumb_box.append(&btn);
                }
            }
        }
    }

    /// Home screen distributes folders evenly across full width and height (zero dead bands).
    /// Inside folders, keeps the compact ~120px left-aligned grid unchanged.
    fn configure_folder_grid_mode(&self, is_root: bool) {
        if is_root {
            self.column.set_margin_bottom(SPACE_6);
            self.content_box.set_valign(gtk::Align::Fill);
            self.content_box.set_vexpand(true);
            self.folders_section.set_valign(gtk::Align::Fill);
            self.folders_section.set_vexpand(true);
            self.folder_grid.set_column_homogeneous(true);
            self.folder_grid.set_row_homogeneous(true);
            self.folder_grid.set_column_spacing(ROOT_FOLDER_GAP as u32);
            self.folder_grid.set_row_spacing(ROOT_FOLDER_ROW_GAP as u32);
            self.folder_grid.set_halign(gtk::Align::Fill);
            self.folder_grid.set_valign(gtk::Align::Fill);
            self.folder_grid.set_hexpand(true);
            self.folder_grid.set_vexpand(true);
        } else {
            self.column.set_margin_bottom(CONTENT_PAD_BOTTOM);
            self.content_box.set_valign(gtk::Align::Start);
            self.content_box.set_vexpand(false);
            self.folders_section.set_valign(gtk::Align::Start);
            self.folders_section.set_vexpand(false);
            self.folder_grid.set_column_homogeneous(false);
            self.folder_grid.set_row_homogeneous(false);
            self.folder_grid.set_column_spacing(FOLDER_GAP as u32);
            self.folder_grid.set_row_spacing(FOLDER_GAP as u32);
            self.folder_grid.set_halign(gtk::Align::Start);
            self.folder_grid.set_valign(gtk::Align::Start);
            self.folder_grid.set_hexpand(false);
            self.folder_grid.set_vexpand(false);
        }
    }

    fn build_folder_tile(self: &Rc<Self>, dir: &FolderEntry, is_root: bool) -> (gtk::Button, gtk::DrawingArea) {
        let (icon_w, icon_h, cell_w) = if is_root {
            (ROOT_FOLDER_ICON_W, ROOT_FOLDER_ICON_H, ROOT_FOLDER_CELL_W)
        } else {
            (FOLDER_ICON_W, FOLDER_ICON_H, FOLDER_CELL_W)
        };
        let art = build_folder_art(icon_w, icon_h);
        let name = gtk::Label::builder()
            .label(&dir.name)
            .xalign(0.5)
            .justify(gtk::Justification::Center)
            .halign(gtk::Align::Center)
            .max_width_chars(if is_root { 13 } else { 14 })
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .lines(2)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["sc-gallery-folder-name"])
            .build();

        let inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(SPACE_2)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        inner.append(&art);
        inner.append(&name);

        let classes: &[&str] = if is_root {
            &["sc-gallery-folder", "sc-gallery-folder-root"]
        } else {
            &["sc-gallery-folder"]
        };
        let btn = gtk::Button::builder()
            .child(&inner)
            .css_classes(classes)
            .tooltip_text(&dir.name)
            .width_request(if is_root { -1 } else { cell_w })
            .halign(if is_root { gtk::Align::Fill } else { gtk::Align::Center })
            .valign(if is_root { gtk::Align::Center } else { gtk::Align::Start })
            .hexpand(is_root)
            .build();
        btn.update_property(&[gtk::accessible::Property::Label(&dir.name)]);
        let weak = Rc::downgrade(self);
        let target = dir.rel_path.clone();
        btn.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.open_folder(&target);
            }
        });
        (btn, art)
    }

    fn build_media_tile(self: &Rc<Self>, slot_idx: usize, item: MediaItem, path: PathBuf, tile_side: i32) -> Rc<ThumbSlot> {
        let skel = skeleton(tile_side, tile_side);
        skel.set_hexpand(true);
        skel.set_vexpand(true);
        skel.add_css_class("sc-gallery-tile-frame");

        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Cover)
            .can_shrink(true)
            .hexpand(true)
            .vexpand(true)
            .build();

        // Quiet unpreviewable tile with file type + filename (still opens on click).
        let fail_ic = ModernIcon::new(
            if item.kind == MediaKind::Video { IconKind::Film } else { IconKind::ImageOff },
            20,
        );
        let fail_ext = gtk::Label::builder()
            .label(&file_type_label(&item.name))
            .css_classes(["sc-gallery-fail-ext"])
            .halign(gtk::Align::Center)
            .build();
        let fail_name = gtk::Label::builder()
            .label(&item.name)
            .xalign(0.5)
            .justify(gtk::Justification::Center)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .lines(2)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .css_classes(["sc-gallery-fail-name"])
            .build();
        let fail_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .halign(gtk::Align::Fill)
            .valign(gtk::Align::Center)
            .hexpand(true)
            .vexpand(true)
            .css_classes(["sc-gallery-tile-failed"])
            .build();
        fail_box.append(fail_ic.widget());
        fail_box.append(&fail_ext);
        fail_box.append(&fail_name);

        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::None)
            .hexpand(true)
            .vexpand(true)
            .build();
        stack.add_named(&skel, Some("skeleton"));
        stack.add_named(&picture, Some("image"));
        stack.add_named(&fail_box, Some("failed"));
        stack.set_visible_child_name("skeleton");

        let play_ic = ModernIcon::new(IconKind::Play, 10);
        let badge_lbl = gtk::Label::builder()
            .label("")
            .visible(false)
            .build();
        let badge = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .halign(gtk::Align::End)
            .valign(gtk::Align::End)
            .margin_end(6)
            .margin_bottom(6)
            .css_classes(["sc-gallery-video-badge"])
            .visible(item.kind == MediaKind::Video)
            .build();
        badge.append(play_ic.widget());
        badge.append(&badge_lbl);

        let overlay = gtk::Overlay::builder()
            .child(&stack)
            .overflow(gtk::Overflow::Hidden)
            .width_request(tile_side)
            .height_request(tile_side)
            .hexpand(true)
            .vexpand(true)
            .css_classes(["sc-gallery-tile-frame"])
            .build();
        overlay.add_overlay(&badge);

        // No filename tooltip on media thumbnails so it never covers neighboring items.
        let button = gtk::Button::builder()
            .child(&overlay)
            .css_classes(["sc-gallery-thumb"])
            .width_request(tile_side)
            .height_request(tile_side)
            .hexpand(true)
            .vexpand(false)
            .build();
        button.update_property(&[gtk::accessible::Property::Label(&item.name)]);

        let weak = Rc::downgrade(self);
        button.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.open_viewer_at(slot_idx);
            }
        });

        Rc::new(ThumbSlot {
            button,
            overlay,
            stack,
            picture,
            badge,
            badge_lbl,
            item,
            path,
            texture: RefCell::new(None),
            load_state: Cell::new(ThumbLoadState::Idle),
        })
    }

    fn open_viewer_at(self: &Rc<Self>, idx: usize) {
        let items: Vec<ViewerItem> = self
            .slots
            .borrow()
            .iter()
            .map(|s| ViewerItem {
                path: s.path.clone(),
                item: s.item.clone(),
                thumb: s.texture.borrow().clone(),
            })
            .collect();
        let weak = Rc::downgrade(self);
        self.viewer.open_with(
            items,
            idx,
            Box::new(move |last_idx| {
                if let Some(p) = weak.upgrade() {
                    if let Some(slot) = p.slots.borrow().get(last_idx) {
                        slot.button.grab_focus();
                    }
                }
            }),
        );
    }

    fn clear_folder_grid(&self) {
        while let Some(child) = self.folder_grid.first_child() {
            self.folder_grid.remove(&child);
        }
        self.folder_buttons.borrow_mut().clear();
    }

    fn clear_media_grid(&self) {
        while let Some(child) = self.media_grid.first_child() {
            self.media_grid.remove(&child);
        }
        self.slots.borrow_mut().clear();
    }
}

impl Drop for GalleryPage {
    fn drop(&mut self) {
        if let Some(id) = self.dark_notify_id.borrow_mut().take() {
            adw::StyleManager::default().disconnect(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_media_and_ignores_hidden_or_system_dirs() {
        assert_eq!(classify_media("IMG_001.JPG"), Some(MediaKind::Photo));
        assert_eq!(classify_media("shot.png"), Some(MediaKind::Photo));
        assert_eq!(classify_media("clip.MP4"), Some(MediaKind::Video));
        assert_eq!(classify_media("movie.mkv"), Some(MediaKind::Video));
        assert_eq!(classify_media("notes.pdf"), None);
        assert_eq!(file_type_label("photo.jpeg"), "JPEG");
        assert_eq!(file_type_label("README"), "FILE");
        assert!(is_ignored_dir(".thumbnails"));
        assert!(is_ignored_dir("$RECYCLE.BIN"));
        assert!(is_ignored_dir("System Volume Information"));
        assert!(!is_ignored_dir("Camera"));
    }

    #[test]
    fn responsive_grid_math_fills_width_without_wide_gaps() {
        assert_eq!(folder_columns(1000), 7);
        assert_eq!(folder_columns(400), 3);
        assert_eq!(folder_columns(120), 1);

        // Root folder columns must never overflow the available viewport width (96px art + 16px pad = 112px).
        for width in (240..=2000).step_by(20) {
            let r_cols = root_folder_columns(width);
            let min_used = r_cols * (ROOT_FOLDER_ICON_W + 16) + (r_cols - 1) * ROOT_FOLDER_GAP;
            assert!(min_used <= width, "root overflow: width={width} r_cols={r_cols} min_used={min_used}");
        }
        assert_eq!(root_folder_columns(982), 8);

        for width in [320, 400, 600, 880, 1000, 1366] {
            let (cols, side) = media_grid_metrics(width);
            assert!(cols >= 1);
            assert!(side >= 140 || width < 140, "width={width} cols={cols} side={side}");
            let used = cols * side + (cols - 1) * MEDIA_GAP;
            assert!(used <= width && width - used < cols, "width={width} used={used} cols={cols}");
        }
    }

    #[test]
    fn breadcrumb_and_parent_paths_work_for_nested_folders() {
        assert_eq!(parent_rel(""), "");
        assert_eq!(parent_rel("Camera"), "");
        assert_eq!(parent_rel("DCIM/Camera"), "DCIM");
        assert_eq!(
            breadcrumb_parts("Download/ADM"),
            vec![
                ("Gallery".into(), "".into()),
                ("Download".into(), "Download".into()),
                ("ADM".into(), "Download/ADM".into()),
            ]
        );
        assert_eq!(safe_join(Path::new("/mnt"), "../etc"), None);
        assert_eq!(safe_join(Path::new("/mnt"), "/etc"), None);
        assert_eq!(safe_join(Path::new("/mnt"), "DCIM/Camera"), Some(PathBuf::from("/mnt/DCIM/Camera")));
    }

    #[test]
    fn lists_root_dirs_only_and_sorts_folder_media_newest_first() {
        let base = std::env::temp_dir().join(format!("sc-gui-gallery-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("Pictures/Screenshots")).unwrap();
        std::fs::create_dir_all(base.join("DCIM")).unwrap();
        std::fs::create_dir_all(base.join(".thumbnails")).unwrap();
        std::fs::write(base.join("loose.jpg"), b"abc").unwrap();
        std::fs::write(base.join("Pictures/a.jpg"), b"123").unwrap();
        std::fs::write(base.join("Pictures/b.mp4"), b"1234").unwrap();
        std::fs::write(base.join("Pictures/note.txt"), b"skip").unwrap();

        let root = list_folder(&base, "").unwrap();
        assert_eq!(root.subdirs.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), vec!["DCIM", "Pictures"]);
        assert!(root.media.is_empty(), "root must not list loose media files");

        let pics = list_folder(&base, "Pictures").unwrap();
        assert_eq!(pics.subdirs.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), vec!["Screenshots"]);
        assert_eq!(pics.media.len(), 2);
        assert_eq!(filter_media(&pics.media, MediaFilter::Photos).len(), 1);
        assert_eq!(filter_media(&pics.media, MediaFilter::Videos).len(), 1);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn encodes_rgba_pixbuf_as_png_and_rgb_as_jpeg() {
        let rgba = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, true, 8, 32, 32).unwrap();
        rgba.fill(0x20808dff);
        let (ext, bytes) = encode_thumb(&rgba).expect("RGBA thumbnail must encode cleanly");
        assert_eq!(ext, "png");
        assert!(bytes.starts_with(b"\x89PNG"));

        let rgb = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, 32, 32).unwrap();
        rgb.fill(0x20808dff);
        let (ext2, bytes2) = encode_thumb(&rgb).expect("RGB thumbnail must encode cleanly");
        assert_eq!(ext2, "jpg");
        assert!(bytes2.starts_with(&[0xFF, 0xD8]));
    }

    #[test]
    fn extracts_exif_thumbnail_and_orientation_safely() {
        let thumb = [0xFF, 0xD8, 0xFF, 0xE0, 0xFF, 0xD9];
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&0x002Au16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x0112u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&6u16.to_le_bytes());
        tiff.extend_from_slice(&0u16.to_le_bytes());
        tiff.extend_from_slice(&26u32.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&0x0201u16.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&56u32.to_le_bytes());
        tiff.extend_from_slice(&0x0202u16.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&(thumb.len() as u32).to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(tiff.len(), 56);
        tiff.extend_from_slice(&thumb);

        let mut payload = b"Exif\0\0".to_vec();
        payload.extend_from_slice(&tiff);
        let seg_len = (payload.len() + 2) as u16;
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend_from_slice(&seg_len.to_be_bytes());
        jpeg.extend_from_slice(&payload);

        assert_eq!(extract_exif_thumbnail_and_orientation(&jpeg), Some((thumb.to_vec(), 6)));
        assert_eq!(extract_exif_thumbnail_and_orientation(&jpeg[..10]), None);
    }

    #[test]
    fn formats_duration_and_hash_deterministically() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(17), "0:17");
        assert_eq!(format_duration(125), "2:05");
        assert_eq!(format_duration(3725), "1:02:05");
        assert_eq!(
            thumb_cache_key("DCIM/Camera/a.jpg", 10, 20),
            thumb_cache_key("DCIM/Camera/a.jpg", 10, 20)
        );
        assert_ne!(
            thumb_cache_key("DCIM/Camera/a.jpg", 10, 20),
            thumb_cache_key("DCIM/Camera/a.jpg", 10, 21)
        );
    }

    #[test]
    fn gallery_sections_filters_and_empty_states_behave_correctly() {
        crate::theme::run_gtk_test(|| {
            crate::theme::init_theme(crate::theme::ThemeMode::Night);
            let toasts = adw::ToastOverlay::new();
            let (page, _w, viewer) = GalleryPage::build(
                &toasts,
                GalleryCallbacks {
                    on_connect: Box::new(|| {}),
                    on_mount: Box::new(|| {}),
                },
            );
            assert!(!viewer.is_open());
            page.notify_link_changed(false, false, false, PathBuf::from("/nonexistent"), None);
            assert!(!page.st.borrow().active);
            page.set_active(true);
            assert_eq!(page.stack.visible_child_name().as_deref(), Some("disconnected"));
            page.notify_link_changed(true, false, false, PathBuf::from("/nonexistent"), None);
            assert_eq!(page.stack.visible_child_name().as_deref(), Some("unmounted"));
            page.notify_link_changed(true, false, true, PathBuf::from("/nonexistent"), None);
            assert_eq!(page.mount_btn_lbl.text(), "Mounting…");
            assert!(!page.mount_btn.is_sensitive());

            // Root screen: folders only, no section headings, no filters
            page.st.borrow_mut().mounted = true;
            page.st.borrow_mut().mounting = false;
            page.apply_listing(
                "",
                FolderListing {
                    subdirs: vec![FolderEntry { name: "DCIM".into(), rel_path: "DCIM".into() }],
                    media: Vec::new(),
                },
                false,
            );
            assert!(page.folders_section.is_visible());
            assert!(!page.folders_heading.is_visible());
            assert!(page.folder_grid.is_column_homogeneous());
            assert!(page.folder_grid.is_row_homogeneous());
            assert!(!page.media_section.is_visible());
            assert!(!page.filter_row.is_visible());

            // Inside mixed folder: both headings visible, filters affect media only, no tooltip on media
            let media: Vec<MediaItem> = (0..60)
                .map(|i| MediaItem {
                    name: format!("IMG_{i:04}.jpg"),
                    rel_path: format!("Download/IMG_{i:04}.jpg"),
                    kind: if i < 55 { MediaKind::Photo } else { MediaKind::Video },
                    size: 100,
                    mtime_secs: 1_700_000_000 + i,
                })
                .collect();
            page.st.borrow_mut().current_rel = "Download".into();
            page.apply_listing(
                "Download",
                FolderListing {
                    subdirs: vec![FolderEntry { name: "ADM".into(), rel_path: "Download/ADM".into() }],
                    media,
                },
                true,
            );
            assert!(page.folders_section.is_visible());
            assert!(page.folders_heading.is_visible());
            assert!(!page.folder_grid.is_column_homogeneous());
            assert!(!page.folder_grid.is_row_homogeneous());
            assert!(page.media_section.is_visible());
            assert!(page.filter_row.is_visible());
            assert_eq!(page.slots.borrow().len(), 50);
            assert!(page.more_wrap.is_visible());
            assert!(page.slots.borrow()[0].button.tooltip_text().is_none());

            // Video filter applies to whole folder (finds all 5 videos past index 50), keeps subfolders visible
            page.set_filter(MediaFilter::Videos);
            assert!(page.folders_section.is_visible());
            assert_eq!(page.slots.borrow().len(), 5);
            assert!(!page.more_wrap.is_visible());

            // Empty folder: hides both sections and filters
            page.st.borrow_mut().current_rel = "Empty".into();
            page.apply_listing("Empty", FolderListing::default(), true);
            assert!(!page.folders_section.is_visible());
            assert!(!page.media_section.is_visible());
            assert!(!page.filter_row.is_visible());
            assert!(page.empty_box.is_visible());

            // Scroller must never lock min width to folder grid column count (sidebar collapse/expand bug).
            assert_eq!(page.scroller.hscrollbar_policy(), gtk::PolicyType::External);
            assert!(!page.scroller.propagates_natural_width());
        });
    }
}
