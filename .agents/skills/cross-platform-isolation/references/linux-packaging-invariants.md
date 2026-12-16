# Linux Packaging & Build Invariants

Every Linux packaging script in `packaging/` builds from the unified workspace root. Changing `Cargo.toml` or workspace crates **must never** violate these verified invariants.

---

## 1. Root `Cargo.toml` Contract

- `[package]` **must** keep `name = "smartconnect-linux"` (required by `packaging/deb/make-deb.sh` running `cargo deb -p smartconnect-linux`).
- `[package]`'s `version = "X.Y.Z"` **must remain the first `version = "..."` line** in root `Cargo.toml` (`make-rpm.sh`, `make-flatpak.sh`, `appimage/build-in-container.sh`, and AUR PKGBUILDs parse version with `awk -F'"' '/^version/ {print $2; exit}' Cargo.toml`).
- `[profile.*]` belongs **only** in root `Cargo.toml` (Cargo forbids workspace profiles in member manifests).
- No committed `.cargo/config.toml` may override `build.target-dir` or `[source.*]` (`smartconnect-linux.spec` and `dev.smartconnect.Linux.json` read `target/release/<bin>`, and offline RPM/Flatpak builds generate `.cargo/config.toml` dynamically).

---

## 2. The 8 Canonical Linux Binaries

All of the following binaries must build into `target/release/` on Linux (`x86_64` and `aarch64`):
1. `smartconnectd`
2. `smartconnect-mirror`
3. `smartconnect-crosscontrol`
4. `smartconnect-display`
5. `smartconnect-webcam`
6. `smartconnect-files`
7. `smartconnect-fex`
8. `smartconnect-gui`

Referenced across:
- `Cargo.toml` (`[package.metadata.deb].assets`)
- `packaging/common.sh` (`BINS=(...)`)
- `packaging/rpm/smartconnect-linux.spec` (`%install`)
- `packaging/arch/PKGBUILD`, `packaging/arch/aur/smartconnect-linux/PKGBUILD`, `packaging/arch/aur/smartconnect-linux-git/PKGBUILD` (`_bins=(...)`)
- `packaging/flatpak/dev.smartconnect.Linux.json` (`build-commands`)
- `packaging/appimage/build-in-container.sh`

---

## 3. Packaging Commands & Offline Container Rules

| Packager | Cargo Build / Test Flags | Key Constraints |
|---|---|---|
| `packaging/install.sh` | `cargo build --release --workspace --locked` | Expects `gtk4`, `libadwaita-1`, `gstreamer-webrtc-1.0`, `dbus-1` via `pkg-config`. |
| `packaging/rpm/make-rpm.sh` + `.spec` | `cargo vendor --offline --locked` -> `cargo build --release --workspace --frozen` -> `cargo test --release --workspace --frozen` | **No `cmake`/`nasm`/`clang`**, offline headless `%check`, `ExclusiveArch: x86_64 aarch64`, validates `.desktop` files. |
| `packaging/flatpak/make-flatpak.sh` + `.json` | `cargo vendor --offline --locked` -> `cargo build --release --workspace --offline --locked` | GNOME 50 SDK + `rust-stable`; container mode has **no online vendor fallback**. |
| `packaging/arch/PKGBUILD` + `make-arch.sh` | `cargo fetch --locked --target <host>` -> `cargo build --frozen --release --workspace` -> `cargo test --frozen --release --workspace` | Relies on `options=('!lto')` due to `ring` C objects under GCC LTO. |
| `packaging/deb/make-deb.sh` | `cargo build --release --workspace --locked` -> `cargo deb --no-build --no-strip -p smartconnect-linux` | Reads root `[package.metadata.deb]`. |
| `packaging/appimage/build-in-container.sh` | `cargo build --release --workspace --locked` | Uses `Cargo.lock` SHA-256 prefix as `build-id`. |

---

## 4. Template `sed` Anchors (Do Not Break)

Packaging install hooks rewrite paths using literal strings:
- `packaging/dev.smartconnect.Linux.desktop`: `Exec=smartconnect-gui`
- `packaging/dev.smartconnect.Display.desktop`: `Exec=smartconnect-display`
- `packaging/systemd/smartconnectd.service`: `%h/.local/bin/` and `%h/.local/share/doc/smartconnect-linux/`

---

## 5. Offline Vendor & Workspace Crate Rules

1. Every crate in root `[workspace].members` must compile and pass `cargo test --release --workspace --frozen` on headless Linux (`x86_64` and `aarch64`) without Windows SDKs, display servers, or network access.
2. Windows-only subprojects (COM Virtual Webcam DLL, `IddCx` driver, standalone Windows installer helpers) **must stay out of root `[workspace].members`** (e.g., under `[workspace].exclude` or separate Cargo manifest) so they never enter Linux `--workspace` builds or bloat root `Cargo.lock` / `cargo vendor`.
3. Every crate in `[workspace].members` must live inside the repository root (no `../` external path deps) and stay strictly synced in `Cargo.lock`.
4. Never pull `aws-lc-rs`/`aws-lc-sys` (keep `default-features = false` + `ring` on `rustls`/`tokio-rustls`) or `ashpd/tokio`.
