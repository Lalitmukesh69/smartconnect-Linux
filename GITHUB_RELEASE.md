# Smart Connect for Linux v0.6.0

You can now browse your phone's photos and videos inside the app. This release adds a Gallery and a full-window viewer, moves file and storage options into Settings, and fixes problems in the Flatpak and Arch Linux packages.

## What's new

### Gallery (`Ctrl+4`)

Gallery replaces the old **Files** tab and reads from your phone's mounted storage. Nothing is scanned until you open it. The first screen lists only your top-level folders, and thumbnails load as you scroll to them.

### Full-window viewer

Click a photo or video to open it in a translucent overlay. `Left` and `Right` move between items, and `Esc` closes it. Full resolution loads only when you open an item. Videos play in the app through `gtk::Video`, with your external player as a fallback. You can also **Copy**, **Save to computer** or **Open** the file.

### File settings have moved

Phone storage mounting, quick folders, storage preferences and PC folder sharing are now in **Settings → Files & storage**. They still work in tray and `--background` mode.

### Better Flatpak support

The Flatpak now handles system tools and FUSE mounts the way a native install does, and **Start at login** works. To support this, it has access to your home folder.

### Arch installs what it needs

The Arch package now pulls in the components the app needs to run, so you don't have to add them by hand.

### Round window buttons

The highlight on minimize, maximize and close now stays a `28×28` circle.

## Download

Installing from source is recommended:

```sh
./packaging/install.sh --enable
```

### Standalone updater binary

- File: `smartconnect-gui`
- Version: `0.6.0` (`x86_64`)
- Size: `5,719,416 B` (`5.45 MiB`)
- SHA-256: `1b9e93284ff0b1b114f2f449763b7d0670b9d7506f748480ced9839570a79621`

### Prebuilt packages

These were built from the same codebase right before the `0.6.0` version bump, so their filenames say `0.5.0`.

- Flatpak: `Smart_Connect-0.5.0-x86_64.flatpak`
  SHA-256: `21a7962d5037fe406bda0f0338ba0833c74d5c2c9479317aae9d9145ab12c826`
- Arch Linux: `smartconnect-linux-0.5.0-1-x86_64.pkg.tar.zst`
  SHA-256: `12934c6ca5f163e39725d562db4175abb17703cff92de94d2df6c0b47566da7e`

### Verify your download

Every asset has a matching `.sha256` file. Download both into the same folder and run the check. For the standalone binary:

```sh
sha256sum -c smartconnect-gui.sha256
```

## Requirements

- 64-bit Linux (`x86_64`), Wayland or X11
- GTK4 >= `4.18`, libadwaita >= `1.7`, GStreamer (`gst-plugins-good`, `gst-plugins-bad`, `libnice`, `gst-libav`), Avahi (`avahi-tools` / `avahi-utils`), BlueZ, `wl-clipboard`
- Optional, for video thumbnails and durations in Gallery: `ffmpeg` / `ffprobe`
- Optional, for Cast to TV (Miracast): `gnome-network-displays` (native or `org.gnome.NetworkDisplays` Flatpak), `NetworkManager`, `wpa_supplicant`, PipeWire, `xdg-desktop-portal`, and a Wi-Fi adapter that supports `P2P-client`/`P2P-GO`

## Technical details

### Gallery and viewer

- Open Gallery with `Ctrl+4` / `Alt+4`, or `"Go to Gallery — Phone Photos & Videos"` in the Command Palette. It uses `IconKind::Image`.
- The root view shows direct subdirectories only and ignores dotfiles, `$RECYCLE.BIN` and `System Volume Information`.
- Folder artwork is layered Cairo vector art in your theme color, updated live when you switch between Day and Night.
- You can filter by **All**, **Photos** (`jpg`, `jpeg`, `png`, `webp`, `gif`, `bmp`, `heic`, `heif`, `avif`, `dng`) or **Videos** (`mp4`, `mov`, `mkv`, `webm`, `avi`, `3gp`, `m4v`). Each page has `50` items, with **Show more** for the next set.
- `2` workers load thumbnails as they come into view and cache them in `$XDG_CACHE_HOME/smartconnect-linux/gallery-thumbs/`, keyed by FNV-1a hash.
- JPEG thumbnails use a `128 KB` EXIF prefix read, and PNG encoding preserves transparency. `ffprobe` and `ffmpeg` supply video posters and duration badges.
- `GalleryViewer` caps full-resolution images at `50 MB`.

### Files and storage

- `FilesSettingsSection` now lives in **Settings → Files & storage**, and `MountService` is still supervised in `AppController`.
- `MountService` has new helpers: `is_connected`, `is_mounting`, `active_mount_dir` and `mount_banner`.
- Also added: `detach()` / `refresh_view()` hooks, `SettingsView::switch_tab("files" | "storage")`, and an `action:files-settings` entry in the Command Palette.

### Flatpak packaging

Files: `packaging/flatpak/host-exec.sh`, `packaging/flatpak/fusermount3-host.sh`, `dev.smartconnect.Linux.json`, `make-flatpak.sh`

- Standalone bundles embed `--runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo`.
- New permissions: `--filesystem=home` and `--filesystem=/run/NetworkManager/devices:ro`.
- Host wrappers in `/app/bin/` cover `nmcli`, `iw`, `loginctl`, `ip`, `niri`, `hyprctl`, `swaymsg` and `fusermount3` (which forwards `_FUSE_COMMFD`).
- Firewall checks in `setup.rs` now run through `flatpak-spawn --host`.
- Fixed **Start at login** autostart and made the Flatpak bundle messages in `updater.rs` clearer.

### Arch Linux packaging

Files: `packaging/arch/PKGBUILD`, `packaging/arch/aur/*/PKGBUILD`, `packaging/arch/make-arch.sh`

- Now in `depends`: `bluez`, `fuse3`, `gst-libav`, `gst-plugin-pipewire`, `gst-plugins-ugly` and `wl-clipboard`.
- Added to `optdepends`: `ffmpeg`, `iw` and `gnome-network-displays`.
- `make-arch.sh` has curl failover timeouts.

### Polish and housekeeping

- The window button fix applies to the `windowcontrols button > image` hover and active highlight.
- Pinned the `v0.5.0` AUR tarball checksum (`08d295e`) and committed the demo videos (`5f9842a`).
- Bumped all 8 workspace crates, `Cargo.lock`, the Noctalia plugin and packaging manifests to `0.6.0`.

## Test results

- `verify_os_isolation.py`, which includes `cargo check --workspace --locked` and `cargo test --workspace --locked`: **274 passed, 0 failed, 21 ignored**. All 29 pure shared Rust modules are 100% OS-agnostic, and the 8-binary Linux packaging inventory is intact.
- Host release install (`./packaging/install.sh --enable`): all 8 `0.6.0` binaries installed to `~/.local/bin/`, the Noctalia plugin updated, and `smartconnectd` restarted (`active`).
- The staged `dist/smartconnect-gui` (`5,719,416 B`, stripped) passed `sha256sum -c`.