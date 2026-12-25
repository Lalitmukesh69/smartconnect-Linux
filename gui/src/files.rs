//! Files page & storage supervisor (`smartconnect-files`, svc File Station).
//!
//! - [`MountService`] is the non-GTK supervisor owned by `AppController`, so `--background` and
//!   tray mode keep mounts and SFTP sharing alive even when the window or Settings is closed.
//! - [`FilesSettingsSection`] hosts the phone storage mount, quick folders, storage settings, and
//!   [`ShareSection`] (`share.rs`) inside **Settings → Files & storage**.
//! - [`FilesPage`] is the clean main-workspace **Files** view prepared for the in-app Gallery.
//!
//! `smartconnect-files mount --mountpoint DIR` runs in the foreground and blocks until the mount is
//! torn down, so `MountService` runs it as a tracked child: its stdout/stderr go to
//! `$XDG_RUNTIME_DIR/smartconnect-files.log`, and a timer polls the child and the mount point.
//!   - the child exits quickly (phone not connected, handshake failed) → read the last log line and
//!     show it in the error banner, back to the unmounted state;
//!   - the child stays alive and `DIR` becomes a mount point → the mounted state (Open in Files /
//!     Unmount, plus the quick-folder shortcuts).
//!
//! Unmount is `fusermount3 -u DIR`, then the child is reaped (SIGTERM if it lingers). Closing the
//! window to the tray keeps the mount; only Quit tears it down (see [`MountService::shutdown`],
//! called from `window::Ui::shutdown`).
//!
//! The mount folder and the "mount automatically when connected" choice are remembered in
//! `gui.json` (see `prefs.rs`); the default folder is `~/Phone`.

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gio, glib};

use crate::components::*;
use crate::mirror::binary;
use crate::prefs;
use crate::share::{ShareSection, ShareService};
use crate::theme::{IconKind, ModernIcon};

const BIN: &str = "smartconnect-files";

/// How long to wait before treating a still-running mount child as mounted even if the mount point
/// hasn't been detected yet (the FUSE mount is up by the time the handshake and session loop start).
const MOUNT_GRACE: Duration = Duration::from_millis(2500);

/// Quick-folder shortcuts: label and the relative subpaths to try under the mount, in order. The
/// first one that exists is opened; a shortcut with no existing folder is hidden.
const QUICK: [(&str, &[&str]); 4] = [
    ("Camera", &["DCIM/Camera", "DCIM"]),
    ("Screenshots", &["Pictures/Screenshots", "DCIM/Screenshots", "Screenshots"]),
    ("Downloads", &["Download", "Downloads"]),
    ("Documents", &["Documents"]),
];

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

fn log_path() -> PathBuf {
    runtime_dir().join("smartconnect-files.log")
}

/// Whether `dir` is a mount point: its device id differs from its parent's (the classic test, which
/// is how a FUSE mount shows up). A stale mount fails the `stat` and counts as not mounted here; see
/// [`is_stale`] / [`probe`].
fn is_mountpoint(dir: &Path) -> bool {
    match (std::fs::metadata(dir), dir.parent().map(std::fs::metadata)) {
        (Ok(here), Some(Ok(parent))) => here.dev() != parent.dev(),
        _ => false,
    }
}

/// "Transport endpoint is not connected": a FUSE mount whose helper process is gone.
fn is_stale_error(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::ENOTCONN) | Some(libc::ECONNABORTED))
}

/// `statfs(dir)`. Unlike `stat` — which the kernel keeps answering from cached attributes for up to
/// the attribute TTL after the helper died — `statfs` always reaches the FUSE server, so it fails with
/// `ENOTCONN` at once on a stale mount. Our helper answers it locally (no round-trip to the phone).
fn statfs(dir: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: a valid NUL-terminated path and a zeroed, writable statfs buffer.
    let mut buf: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(path.as_ptr(), &mut buf) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// `dir` is a stale FUSE mount (its helper is gone).
fn is_stale(dir: &Path) -> bool {
    statfs(dir).is_err_and(|e| is_stale_error(&e))
}

/// What a probe of the mount folder found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Health {
    /// Mounted and listing works.
    Live,
    /// Mounted and our helper answers, but with `EIO`: the phone is away and the helper reconnects
    /// on its own (see `files/src/fuse.rs`).
    Offline,
    /// A FUSE mount whose helper died ("Transport endpoint is not connected").
    Stale,
    /// Not a mount point.
    NotMounted,
    /// The probe did not finish within [`PROBE_TIMEOUT`].
    Unresponsive,
}

/// Classifies the mount folder from a `statfs` of it, a `stat` of it (its device id), its parent's
/// device id, and a directory listing (only attempted on a mount point). Pure, for tests.
fn classify(fs: io::Result<()>, here: io::Result<u64>, parent: Option<u64>, list: impl FnOnce() -> io::Result<()>) -> Health {
    if fs.is_err_and(|e| is_stale_error(&e)) {
        return Health::Stale;
    }
    match here {
        Err(e) if is_stale_error(&e) => Health::Stale,
        Err(e) if e.raw_os_error() == Some(libc::EIO) => Health::Offline,
        Err(_) => Health::NotMounted,
        Ok(dev) if Some(dev) == parent => Health::NotMounted,
        Ok(_) => match list() {
            Ok(()) => Health::Live,
            Err(e) if is_stale_error(&e) => Health::Stale,
            Err(_) => Health::Offline,
        },
    }
}

/// Probes `dir` (blocking). `deep` also lists it, which goes to the phone and so tells a live mount
/// from one whose phone is away; a shallow probe is just `stat`s, which still catch a stale mount
/// (the kernel answers those without any server). Run off the main thread.
fn probe(dir: &Path, deep: bool) -> Health {
    classify(
        statfs(dir),
        std::fs::metadata(dir).map(|m| m.dev()),
        dir.parent().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.dev()),
        || if deep { std::fs::read_dir(dir).map(|mut d| drop(d.next())) } else { Ok(()) },
    )
}

/// How long the off-thread probe may take before the mount counts as unresponsive.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// How often a mounted page re-checks the mount (every N 500 ms watch ticks, shallow).
const PROBE_EVERY_TICKS: u32 = 10;

/// [`probe`] on a worker thread with [`PROBE_TIMEOUT`]. A deep probe of a live mount also returns
/// which candidate of each quick folder exists (index into its candidate list).
async fn probe_async(dir: PathBuf, deep: bool) -> (Health, Option<[Option<usize>; 4]>) {
    let work = gio::spawn_blocking(move || {
        let health = probe(&dir, deep);
        let quick = (deep && health == Health::Live)
            .then(|| QUICK.map(|(_, candidates)| candidates.iter().position(|c| dir.join(c).is_dir())));
        (health, quick)
    });
    match glib::future_with_timeout(PROBE_TIMEOUT, work).await {
        Ok(Ok(result)) => result,
        _ => (Health::Unresponsive, None),
    }
}

/// The last non-empty line of the mount log tail, shown when the child exits with an error.
fn last_log_line() -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = File::open(log_path()).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(16 * 1024);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    text.lines().map(str::trim).rev().find(|l| !l.is_empty()).map(str::to_owned)
}

/// `fusermount3 -u DIR`, falling back to a lazy `-uz` (busy or stale mount). Returns the first
/// error only if the lazy unmount failed too. Blocking: usually instant, but a busy mount can make
/// it wait, so callers run it off the main thread (Quit and stale clean-up aside).
fn fusermount_unmount(dir: &Path) -> Result<(), String> {
    let run = |flag: &str| match Command::new("fusermount3").arg(flag).arg(dir).output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let msg = String::from_utf8_lossy(&out.stderr);
            let msg = msg.trim();
            Err(if msg.is_empty() { format!("fusermount3 {flag} exited with {}", out.status) } else { msg.to_owned() })
        }
        Err(e) => Err(format!("could not run fusermount3: {e}")),
    };
    run("-u").or_else(|first| run("-uz").map_err(|_| first))
}

/// Clears whatever mount is left at `dir` after our helper ended: a stale or live FUSE mount is
/// unmounted (lazily if needed). A no-op on a plain folder.
fn cleanup_mount(dir: &Path) {
    if is_stale(dir) || is_mountpoint(dir) {
        let _ = fusermount_unmount(dir);
    }
}

/// Spawns `smartconnect-files mount --mountpoint DIR`, output to the log file.
fn spawn_mount(dir: &Path) -> Result<Child, String> {
    let bin = binary(BIN);
    let log = File::create(log_path()).map_err(|e| format!("could not open the mount log: {e}"))?;
    let log2 = log.try_clone().map_err(|e| format!("could not open the mount log: {e}"))?;
    let mut cmd = Command::new(&bin);
    cmd.arg("mount")
        .arg("--mountpoint")
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log2));
    // SAFETY: only async-signal-safe `signal(2)` and Linux `prctl(PR_SET_PDEATHSIG)` run
    // between `fork` and `exec` so a wedged FUSE helper cannot outlive `smartconnect-gui`.
    unsafe {
        cmd.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    cmd.spawn()
        .map_err(|e| format!("Could not start {}: {e}", bin.display()))
}

fn terminate_and_wait(mut child: Child, grace_iters: usize) {
    for _ in 0..grace_iters {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break,
        }
    }
    if let Ok(pid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: SIGTERM to our own, not-yet-reaped child.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    for _ in 0..20 {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break,
        }
    }
    // Never hang close/quit indefinitely on an unresponsive FUSE helper.
    let _ = child.kill();
    let _ = child.wait();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Unmounted,
    Mounting,
    Mounted,
}

struct State {
    connected: bool,
    phase: Phase,
    /// The running `smartconnect-files mount` child, in Mounting and Mounted.
    child: Option<Child>,
    /// The folder the current (or last) mount uses.
    dir: PathBuf,
    /// When the current mount child was spawned (drives the grace period).
    started: Option<Instant>,
    /// An unmount is in progress: keep the buttons disabled until it finishes.
    busy: bool,
    /// Set after a manual unmount so a still-connected phone is not auto-remounted at once.
    auto_suppressed: bool,
    /// The last probe of a mounted folder (drives the detail line).
    health: Health,
    /// Per quick folder, which candidate subfolder exists (from the last live probe).
    quick: [Option<usize>; 4],
    /// A probe is in flight.
    probing: bool,
    /// Open this once the remount that Open/a quick folder triggered is up: `None` = the root,
    /// `Some(i)` = quick folder `i`.
    open_after: Option<Option<usize>>,
    /// Latest failure message to show in the banner while the window is open.
    banner: Option<String>,
}

/// Non-GTK supervisor for FUSE phone mounts (`smartconnect-files mount`) and SFTP share
/// (`ShareService`). Owned by `AppController` so `--background` and tray mode never construct
/// GTK widgets just to maintain mounts/shares.
pub struct MountService {
    share: Rc<ShareService>,
    st: RefCell<State>,
    watching: Cell<bool>,
    ticks: Cell<u32>,
    stale_cleaned: Cell<bool>,
    view: RefCell<Weak<FilesSettingsSection>>,
    on_changed: RefCell<Option<Box<dyn Fn()>>>,
}

impl MountService {
    pub fn new() -> Rc<Self> {
        let share = ShareService::new();
        let svc = Rc::new(Self {
            share,
            st: RefCell::new(State {
                connected: false,
                phase: Phase::Unmounted,
                child: None,
                dir: PathBuf::new(),
                started: None,
                busy: false,
                auto_suppressed: false,
                health: Health::NotMounted,
                quick: [None; 4],
                probing: false,
                open_after: None,
                banner: None,
            }),
            watching: Cell::new(false),
            ticks: Cell::new(0),
            stale_cleaned: Cell::new(false),
            view: RefCell::default(),
            on_changed: RefCell::default(),
        });
        let weak = Rc::downgrade(&svc);
        svc.share.connect_changed(move || {
            if let Some(s) = weak.upgrade() {
                if let Some(f) = s.on_changed.borrow().as_ref() {
                    f();
                }
            }
        });
        svc
    }

    pub fn share_service(&self) -> Rc<ShareService> {
        self.share.clone()
    }

    pub fn clean_stale_async(&self) {
        if self.stale_cleaned.replace(true) {
            return;
        }
        let dir = self.mount_dir();
        glib::spawn_future_local(async move {
            let _ = gio::spawn_blocking(move || {
                if is_stale(&dir) {
                    eprintln!("smartconnect-gui: clearing a stale mount at {}", dir.display());
                    let _ = fusermount_unmount(&dir);
                }
            })
            .await;
        });
    }

    fn attach(&self, view: &Rc<FilesSettingsSection>) {
        *self.view.borrow_mut() = Rc::downgrade(view);
    }

    pub fn detach_view(&self) {
        *self.view.borrow_mut() = Weak::new();
        self.share.detach_view();
    }

    pub fn connect_changed(&self, f: impl Fn() + 'static) {
        *self.on_changed.borrow_mut() = Some(Box::new(f));
    }

    pub fn set_connected(self: &Rc<Self>, connected: bool) {
        self.clean_stale_async();
        self.share.set_connected(connected);
        let changed = {
            let mut st = self.st.borrow_mut();
            let was = std::mem::replace(&mut st.connected, connected);
            if !connected {
                st.auto_suppressed = false; // a fresh connection may auto-mount again
            }
            was != connected
        };
        if changed {
            self.notify();
            let want_auto = {
                let st = self.st.borrow();
                connected && st.phase == Phase::Unmounted && !st.busy && !st.auto_suppressed
            };
            if want_auto && prefs::load().files.auto_mount {
                self.start_mount();
            }
        }
    }

    pub fn is_connected(&self) -> bool {
        self.st.borrow().connected
    }

    pub fn is_mounting(&self) -> bool {
        self.st.borrow().phase == Phase::Mounting
    }

    pub fn is_mounted(&self) -> bool {
        self.st.borrow().phase == Phase::Mounted
    }

    pub fn active_mount_dir(&self) -> PathBuf {
        let st = self.st.borrow();
        if st.phase == Phase::Mounted && !st.dir.as_os_str().is_empty() {
            st.dir.clone()
        } else {
            prefs::load().files.mount_path()
        }
    }

    pub fn mount_banner(&self) -> Option<String> {
        self.st.borrow().banner.clone()
    }

    pub fn mount_status_label(&self) -> String {
        let p = prefs::load().files;
        let st = self.st.borrow();
        match st.phase {
            Phase::Mounted => match st.health {
                Health::Offline => "Mounted · phone offline".to_owned(),
                Health::Unresponsive => "Mounted · not responding".to_owned(),
                _ => "Mounted Read-Only".to_owned(),
            },
            Phase::Mounting => "Mounting…".to_owned(),
            Phase::Unmounted => {
                if p.auto_mount {
                    "Auto-mount ready".to_owned()
                } else {
                    "Ready to mount".to_owned()
                }
            }
        }
    }

    pub fn share_status_label(&self) -> String {
        self.share.status_summary()
    }

    pub fn toggle_mount(self: &Rc<Self>) {
        let phase = self.st.borrow().phase;
        let connected = self.st.borrow().connected;
        match phase {
            Phase::Mounted => self.unmount(),
            Phase::Mounting => self.toast("Mount already in progress…"),
            Phase::Unmounted if connected => self.start_mount(),
            Phase::Unmounted => self.toast("Connect your phone first to mount its storage"),
        }
    }

    fn mount_dir(&self) -> PathBuf {
        prefs::load().files.mount_path()
    }

    fn toast(&self, msg: &str) {
        if let Some(view) = self.view.borrow().upgrade() {
            view.toast(msg);
        }
    }

    fn notify(&self) {
        if let Some(view) = self.view.borrow().upgrade() {
            view.refresh();
        }
        if let Some(f) = self.on_changed.borrow().as_ref() {
            f();
        }
    }

    pub fn start_mount(self: &Rc<Self>) {
        {
            let mut st = self.st.borrow_mut();
            if st.phase != Phase::Unmounted || st.busy {
                return;
            }
            st.banner = None;
        }
        if let Some(view) = self.view.borrow().upgrade() {
            view.banner.set_revealed(false);
        }
        let dir = self.mount_dir();
        if is_stale(&dir) {
            let _ = fusermount_unmount(&dir);
        }
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.fail(&format!("Could not create {}: {e}", dir.display()));
            return;
        }
        if is_mountpoint(&dir) {
            self.fail(&format!(
                "{} is already mounted by another program (the Noctalia panel?). Unmount it there, or with fusermount3 -u.",
                dir.display()
            ));
            return;
        }
        let child = match spawn_mount(&dir) {
            Ok(child) => child,
            Err(e) => {
                self.fail(&e);
                return;
            }
        };
        {
            let mut st = self.st.borrow_mut();
            st.phase = Phase::Mounting;
            st.child = Some(child);
            st.dir = dir;
            st.started = Some(Instant::now());
        }
        self.notify();
        self.watch();
    }

    fn watch(self: &Rc<Self>) {
        if self.watching.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(500), move || {
            let Some(p) = weak.upgrade() else { return glib::ControlFlow::Break };
            if p.st.borrow().busy {
                p.watching.set(false);
                return glib::ControlFlow::Break;
            }
            let exited = {
                let mut st = p.st.borrow_mut();
                match st.child.as_mut().map(|c| c.try_wait()) {
                    Some(Ok(Some(_))) => {
                        st.child = None;
                        true
                    }
                    Some(_) => false,
                    None => {
                        p.watching.set(false);
                        return glib::ControlFlow::Break;
                    }
                }
            };
            if exited {
                p.watching.set(false);
                p.on_child_exit();
                return glib::ControlFlow::Break;
            }
            let promote = {
                let st = p.st.borrow();
                st.phase == Phase::Mounting
                    && (is_mountpoint(&st.dir) || st.started.is_some_and(|t| t.elapsed() >= MOUNT_GRACE))
            };
            if promote {
                p.st.borrow_mut().phase = Phase::Mounted;
                p.ticks.set(0);
                p.notify();
                p.mounted_now();
            } else if p.st.borrow().phase == Phase::Mounted {
                let t = p.ticks.get() + 1;
                p.ticks.set(if t >= PROBE_EVERY_TICKS { 0 } else { t });
                if t >= PROBE_EVERY_TICKS {
                    p.check_health(false, None);
                }
            }
            glib::ControlFlow::Continue
        });
    }

    fn mounted_now(self: &Rc<Self>) {
        self.check_health(
            true,
            Some(Box::new(|p: &Rc<Self>, health| {
                let Some(target) = p.st.borrow_mut().open_after.take() else { return };
                match health {
                    Health::Live => {
                        if let Some(view) = p.view.borrow().upgrade() {
                            view.open_target(target, None);
                        }
                    }
                    _ => p.toast("The phone's storage mounted, but it isn't readable yet. Try Open again in a moment."),
                }
            })),
        );
    }

    fn check_health(self: &Rc<Self>, deep: bool, then: Option<Box<dyn FnOnce(&Rc<Self>, Health)>>) {
        let dir = {
            let mut st = self.st.borrow_mut();
            if st.probing && then.is_none() {
                return;
            }
            st.probing = true;
            st.dir.clone()
        };
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let (health, quick) = probe_async(dir, deep).await;
            let Some(p) = weak.upgrade() else { return };
            p.st.borrow_mut().probing = false;
            p.apply_health(health, quick);
            if let Some(then) = then {
                then(&p, health);
            }
        });
    }

    fn apply_health(self: &Rc<Self>, health: Health, quick: Option<[Option<usize>; 4]>) {
        let lost = {
            let mut st = self.st.borrow_mut();
            if st.phase != Phase::Mounted || st.busy {
                return;
            }
            st.health = health;
            if let Some(q) = quick {
                st.quick = q;
            }
            matches!(health, Health::Stale | Health::NotMounted)
        };
        if lost {
            let message = if health == Health::Stale {
                "The phone's storage mount stopped working (its helper ended), so it was cleared."
            } else {
                "The phone's storage is no longer mounted."
            };
            self.lost_mount(message);
        } else {
            self.notify();
        }
    }

    fn lost_mount(self: &Rc<Self>, message: &str) {
        let dir = self.st.borrow().dir.clone();
        self.reap_child();
        cleanup_mount(&dir);
        self.fail(message);
        self.maybe_auto_remount();
    }

    fn maybe_auto_remount(self: &Rc<Self>) {
        let want = {
            let st = self.st.borrow();
            st.connected && st.phase == Phase::Unmounted && !st.busy && !st.auto_suppressed
        };
        if want && prefs::load().files.auto_mount {
            self.start_mount();
        }
    }

    fn on_child_exit(self: &Rc<Self>) {
        let (was_mounting, dir) = {
            let st = self.st.borrow();
            (st.phase == Phase::Mounting, st.dir.clone())
        };
        cleanup_mount(&dir);
        let detail = last_log_line();
        let message = match (was_mounting, detail) {
            (true, Some(line)) => format!("Could not mount the phone's storage: {line}"),
            (true, None) => "Could not mount the phone's storage. Is the phone connected?".to_owned(),
            (false, Some(line)) => format!("The phone's storage was unmounted: {line}"),
            (false, None) => "The phone's storage was unmounted.".to_owned(),
        };
        self.fail(&message);
        if !was_mounting {
            self.maybe_auto_remount();
        }
    }

    fn unmount(self: &Rc<Self>) {
        let dir = {
            let mut st = self.st.borrow_mut();
            if st.phase != Phase::Mounted || st.busy {
                return;
            }
            st.busy = true;
            st.auto_suppressed = true;
            st.dir.clone()
        };
        self.notify();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let d = dir.clone();
            let result = gio::spawn_blocking(move || fusermount_unmount(&d))
                .await
                .unwrap_or_else(|_| Err("unmount thread failed".into()));
            let Some(p) = weak.upgrade() else { return };
            p.reap_child();
            {
                let mut st = p.st.borrow_mut();
                st.busy = false;
                st.phase = Phase::Unmounted;
                st.started = None;
                st.banner = None;
            }
            match result {
                Ok(()) => p.toast("Phone storage unmounted"),
                Err(e) => p.toast(&format!("Unmount failed: {e}")),
            }
            p.notify();
        });
    }

    fn reap_child(&self) {
        let Some(child) = self.st.borrow_mut().child.take() else { return };
        terminate_and_wait(child, 25);
    }

    /// Synchronous unmount for app Quit: `fusermount3 -u`, then reap/kill the child cleanly so no
    /// wedged FUSE mount keeps `smartconnect-gui` or GIO threads hung. Closing to tray skips this.
    pub fn shutdown(&self) {
        self.share.shutdown();
        let (child, dir) = {
            let mut st = self.st.borrow_mut();
            if st.phase == Phase::Unmounted {
                return;
            }
            st.phase = Phase::Unmounted;
            (st.child.take(), std::mem::take(&mut st.dir))
        };
        let _ = fusermount_unmount(&dir);
        if let Some(child) = child {
            terminate_and_wait(child, 50);
            cleanup_mount(&dir);
        }
    }

    fn fail(&self, message: &str) {
        {
            let mut st = self.st.borrow_mut();
            st.phase = Phase::Unmounted;
            st.busy = false;
            st.started = None;
            st.health = Health::NotMounted;
            st.quick = [None; 4];
            st.open_after = None;
            st.banner = Some(message.to_owned());
        }
        self.notify();
    }
}

/// Phone storage mount, quick folders, storage preferences, and SFTP share controls rendered
/// inside **Settings → Files & storage**.
pub struct FilesSettingsSection {
    toasts: adw::ToastOverlay,
    banner: adw::Banner,
    notice: gtk::Box,
    title: gtk::Label,
    detail: gtk::Label,
    readonly: gtk::Label,
    mount: gtk::Button,
    open: gtk::Button,
    unmount: gtk::Button,
    quick_group: gtk::Box,
    quick: Vec<gtk::Button>,
    location: adw::ActionRow,
    auto_mount: adw::SwitchRow,
    /// The "Share with the phone" section (PC→phone, `smartconnect-files serve`).
    #[allow(dead_code)]
    share: Rc<ShareSection>,
    service: Rc<MountService>,
    /// A switch/row is being set from the preferences: ignore its change signal.
    syncing: Cell<bool>,
}

impl FilesSettingsSection {
    pub fn build(toasts: &adw::ToastOverlay, service: Rc<MountService>) -> (Rc<Self>, gtk::Widget) {
        // Notice when phone is disconnected
        let notice = notice_banner(IconKind::Smartphone, "Phone storage is available when connected. Connect from the sidebar to browse.");
        notice.set_margin_bottom(crate::tokens::SPACE_6);

        // ── 1. Phone Storage Section: ONE Surface ─────────────────────────────
        let icon = ModernIcon::new(IconKind::Folder, 20);
        icon.add_css_class("sc-icon-muted");
        let storage_tile = icon_tile(icon.widget());

        let title = gtk::Label::builder()
            .label("Phone storage")
            .xalign(0.0)
            .css_classes(["sc-row-title"])
            .build();
        let detail = gtk::Label::builder()
            .label("Mount the phone's storage to browse its files from this PC.")
            .xalign(0.0)
            .css_classes(["sc-row-helper"])
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        text.append(&title);
        text.append(&detail);

        let readonly = gtk::Label::builder()
            .label("Read-only")
            .css_classes(["sc-badge"])
            .valign(gtk::Align::Center)
            .visible(false)
            .build();

        let mount = row_action_button("Mount", false);
        let unmount = row_action_button("Unmount", false);
        unmount.set_visible(false);
        let open = row_action_button("Open in Files", false);
        open.set_visible(false);

        let actions = gtk::Box::builder()
            .spacing(crate::tokens::SPACE_2)
            .valign(gtk::Align::Center)
            .build();
        actions.append(&readonly);
        actions.append(&mount);
        actions.append(&unmount);
        actions.append(&open);

        let main_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(crate::tokens::SPACE_3)
            .css_classes(["sc-row"])
            .valign(gtk::Align::Center)
            .build();
        main_row.append(&storage_tile);
        main_row.append(&text);
        main_row.append(&actions);

        // Storage bar row
        let storage_bar = gtk::ProgressBar::builder()
            .fraction(0.329)
            .css_classes(["sc-storage-bar"])
            .hexpand(true)
            .build();

        let storage_lbl = gtk::Label::builder()
            .label("42.1 GB of 128 GB used (85.9 GB free)")
            .css_classes(["sc-row-helper", "sc-stat-caption"])
            .xalign(0.0)
            .build();

        let bar_col = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(crate::tokens::SPACE_2)
            .css_classes(["sc-row"])
            .build();
        bar_col.append(&storage_bar);
        bar_col.append(&storage_lbl);

        let banner = adw::Banner::builder().revealed(false).build();

        let storage_surf = surface();
        storage_surf.append(&main_row);
        storage_surf.append(&hairline());
        storage_surf.append(&bar_col);
        storage_surf.append(&banner);

        let storage_section = section("Phone storage", None, &storage_surf);

        // ── 2. Quick Folders Section: ONE Surface ─────────────────────────────
        let quick_surf = surface();
        let mut quick = Vec::new();
        let page_ref: Rc<RefCell<Option<std::rc::Weak<Self>>>> = Rc::new(RefCell::new(None));
        for (index, (label, candidates)) in QUICK.into_iter().enumerate() {
            let ic_kind = match label {
                "Camera" => IconKind::Folder,
                "Screenshots" => IconKind::Monitor,
                "Downloads" => IconKind::Folder,
                _ => IconKind::Folder,
            };
            let q_ic = ModernIcon::new(ic_kind, 20);
            q_ic.add_css_class("sc-icon-muted");
            let q_tile = icon_tile(q_ic.widget());

            let (btn, _) = navigating_row(
                Some(q_tile.upcast_ref()),
                label,
                Some(candidates[0]),
                None::<&str>,
            );
            let slot = page_ref.clone();
            btn.connect_clicked(move |b| {
                if let Some(p) = slot.borrow().as_ref().and_then(std::rc::Weak::upgrade) {
                    p.open_checked(Some(index), b);
                }
            });
            if index > 0 {
                quick_surf.append(&hairline());
            }
            quick_surf.append(&btn);
            quick.push(btn);
        }
        let quick_group = section(
            "Quick folders",
            Some("Direct shortcuts into common phone media folders"),
            &quick_surf,
        );
        quick_group.set_visible(false);

        // ── 3. Storage Settings Section ───────────────────────────────────────
        let location = adw::ActionRow::builder()
            .title("Mount location")
            .use_markup(false)
            .build();
        let change = row_action_button("Change…", false);
        location.add_suffix(&change);

        let auto_mount = adw::SwitchRow::builder()
            .title("Mount automatically when connected")
            .build();

        let settings_group = adw::PreferencesGroup::builder()
            .title("Storage settings")
            .description("The phone's storage is mounted read-only.")
            .css_classes(["sc-pref-group"])
            .build();
        settings_group.add(&location);
        settings_group.add(&auto_mount);
        settings_group.set_margin_bottom(crate::tokens::SPACE_10);

        // ── 4. SFTP Server Section ───────────────────────────────────────────
        let (share, share_widget) = ShareSection::build(toasts, service.share_service());

        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(0)
            .build();
        column.append(&notice);
        column.append(&storage_section);
        column.append(&quick_group);
        column.append(&settings_group);
        column.append(&share_widget);

        let page = Rc::new(Self {
            toasts: toasts.clone(),
            banner,
            notice,
            title,
            detail,
            readonly,
            mount,
            open,
            unmount,
            quick_group,
            quick,
            location,
            auto_mount,
            share,
            service,
            syncing: Cell::new(false),
        });

        page.service.attach(&page);
        *page_ref.borrow_mut() = Some(Rc::downgrade(&page));
        page.connect_signals(&change);
        page.sync_from_prefs();
        page.refresh();
        page.service.clean_stale_async();

        (page, column.upcast())
    }

    pub fn detach(&self) {
        self.service.detach_view();
    }

    pub fn refresh_view(&self) {
        self.sync_from_prefs();
        self.refresh();
    }

    fn connect_signals(self: &Rc<Self>, change: &gtk::Button) {
        let weak = Rc::downgrade(self);
        self.mount.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.service.start_mount();
            }
        });
        let weak = Rc::downgrade(self);
        self.unmount.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.service.unmount();
            }
        });
        let weak = Rc::downgrade(self);
        self.open.connect_clicked(move |b| {
            if let Some(p) = weak.upgrade() {
                p.open_checked(None, b);
            }
        });
        let weak = Rc::downgrade(self);
        change.connect_clicked(move |b| {
            if let Some(p) = weak.upgrade() {
                p.choose_folder(b);
            }
        });
        let weak = Rc::downgrade(self);
        self.auto_mount.connect_active_notify(move |row| {
            if let Some(p) = weak.upgrade() {
                p.save_auto_mount(row.is_active());
            }
        });
    }

    /// Sets the Storage widgets from the preferences.
    fn sync_from_prefs(&self) {
        let p = prefs::load().files;
        self.syncing.set(true);
        self.auto_mount.set_active(p.auto_mount);
        self.syncing.set(false);
        self.location.set_subtitle(&self.location_text(&p));
    }

    fn location_text(&self, p: &prefs::FilesPrefs) -> String {
        let path = p.mount_path();
        if p.mount_dir.trim().is_empty() {
            format!("{} (default)", path.display())
        } else {
            path.display().to_string()
        }
    }

    /// Persists the "mount automatically" switch.
    fn save_auto_mount(&self, on: bool) {
        if self.syncing.get() {
            return;
        }
        let mut prefs = prefs::load();
        if prefs.files.auto_mount == on {
            return;
        }
        prefs.files.auto_mount = on;
        if let Err(e) = prefs::save(&prefs) {
            eprintln!("smartconnect-gui: could not save the auto-mount setting: {e}");
        }
        self.service.notify();
    }

    /// Opens a folder chooser to pick where the phone's storage is mounted.
    fn choose_folder(self: &Rc<Self>, button: &gtk::Button) {
        let dialog = gtk::FileDialog::builder().title("Choose the mount folder").accept_label("Use folder").build();
        dialog.set_initial_folder(Some(&gio::File::for_path(prefs::load().files.mount_path())));
        let parent = button.root().and_downcast::<gtk::Window>();
        let weak = Rc::downgrade(self);
        dialog.select_folder(parent.as_ref(), gio::Cancellable::NONE, move |res| {
            let Some(p) = weak.upgrade() else { return };
            match res {
                Ok(file) => {
                    if let Some(path) = file.path() {
                        p.save_dir(&path.display().to_string());
                    }
                }
                Err(e) if !e.matches(gtk::DialogError::Dismissed) => p.toast(&format!("Could not choose a folder: {e}")),
                Err(_) => {}
            }
        });
    }

    /// Persists a new mount folder and updates the location row.
    fn save_dir(&self, dir: &str) {
        let mut prefs = prefs::load();
        if prefs.files.mount_dir == dir {
            return;
        }
        prefs.files.mount_dir = dir.to_owned();
        if let Err(e) = prefs::save(&prefs) {
            eprintln!("smartconnect-gui: could not save the mount folder: {e}");
        }
        self.location.set_subtitle(&self.location_text(&prefs.files));
        self.service.notify();
    }

    // ── Open ──────────────────────────────────────────────────────────────────

    /// **Open in Files** (`None`) or a quick folder (`Some(i)`): checks the mount first. Live →
    /// open; phone offline / not responding → say so; stale or gone → remount, then open.
    fn open_checked(self: &Rc<Self>, target: Option<usize>, button: &gtk::Button) {
        if self.service.st.borrow().phase == Phase::Mounting {
            self.service.st.borrow_mut().open_after = Some(target);
            self.toast("Still mounting; it opens when ready");
            return;
        }
        let parent = button.root().and_downcast::<gtk::Window>().map(|w| w.downgrade());
        self.service.check_health(
            true,
            Some(Box::new(move |svc: &Rc<MountService>, health| {
                let Some(p) = svc.view.borrow().upgrade() else { return };
                let parent = parent.and_then(|w| w.upgrade());
                match health {
                    Health::Live => p.open_target(target, parent.as_ref()),
                    Health::Offline => svc.toast("The phone is offline right now. Its storage reconnects by itself when the phone is back."),
                    Health::Unresponsive => svc.toast("The phone's storage isn't responding. Try again in a moment."),
                    Health::Stale | Health::NotMounted => p.remount_then_open(target),
                }
            })),
        );
    }

    /// The mount was lost (and already cleared by `apply_health`): mount again, open when up.
    fn remount_then_open(&self, target: Option<usize>) {
        if !self.service.st.borrow().connected {
            self.toast("Connect the phone to open its storage");
            return;
        }
        self.service.st.borrow_mut().auto_suppressed = false;
        self.service.start_mount(); // may already be under way (auto-mount)
        if self.service.st.borrow().phase == Phase::Mounting {
            self.service.st.borrow_mut().open_after = Some(target);
            self.toast("Remounting the phone's storage…");
        }
    }

    /// Opens the mount (`None`) or a quick folder's existing subfolder in the file manager.
    fn open_target(&self, target: Option<usize>, parent: Option<&gtk::Window>) {
        let (dir, sub) = {
            let st = self.service.st.borrow();
            (st.dir.clone(), target.map(|i| st.quick[i].map(|c| QUICK[i].1[c])))
        };
        let path = match sub {
            None => dir,
            Some(Some(sub)) => dir.join(sub),
            Some(None) => {
                self.toast("That folder is not on the phone");
                return;
            }
        };
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&path)));
        let weak = self.toasts.downgrade();
        launcher.launch(parent, gio::Cancellable::NONE, move |res| {
            if let Err(e) = res {
                if !e.matches(gtk::DialogError::Dismissed) {
                    if let Some(toasts) = weak.upgrade() {
                        toasts.add_toast(adw::Toast::new(&format!("Could not open the folder: {e}")));
                    }
                }
            }
        });
    }

    // ── View ─────────────────────────────────────────────────────────────────

    fn toast(&self, message: &str) {
        self.toasts.add_toast(adw::Toast::new(message));
    }

    fn refresh(&self) {
        let st = self.service.st.borrow();
        let p = &st.phase;
        let mounted = *p == Phase::Mounted;
        let mounting = *p == Phase::Mounting;

        if let Some(msg) = &st.banner {
            self.banner.set_title(msg);
            self.banner.set_revealed(true);
        } else {
            self.banner.set_revealed(false);
        }

        self.title.set_label(match p {
            Phase::Unmounted => "Phone storage",
            Phase::Mounting => "Mounting…",
            Phase::Mounted => "Phone storage mounted",
        });
        self.detail.set_label(&match p {
            Phase::Unmounted if !st.connected => "Connect your phone to mount its storage.".to_owned(),
            Phase::Unmounted => "Mount the phone's storage to browse its files from this PC.".to_owned(),
            Phase::Mounting => "Handshaking with the phone…".to_owned(),
            Phase::Mounted => match st.health {
                Health::Offline => format!("{} · the phone is offline; it reconnects when the phone is back", st.dir.display()),
                Health::Unresponsive => format!("{} · not responding right now", st.dir.display()),
                _ => st.dir.display().to_string(),
            },
        });
        self.readonly.set_visible(mounted);

        self.mount.set_visible(!mounted);
        self.mount.set_label(if mounting { "Mounting…" } else { "Mount" });
        // Mount only when the phone is connected and nothing is in flight.
        self.mount.set_sensitive(st.connected && *p == Phase::Unmounted && !st.busy);

        self.open.set_visible(mounted);
        self.open.set_sensitive(!st.busy);
        self.unmount.set_visible(mounted);
        self.unmount.set_label(if st.busy { "Unmounting…" } else { "Unmount" });
        self.unmount.set_sensitive(!st.busy);

        self.notice.set_visible(!st.connected);

        let mut any_quick = false;
        for (button, found) in self.quick.iter().zip(st.quick) {
            let present = mounted && found.is_some();
            any_quick |= present;
            button.set_visible(present);
        }
        self.quick_group.set_visible(mounted && any_quick);

        // The folder can only be changed while nothing is mounted.
        self.location.set_sensitive(*p == Phase::Unmounted && !st.busy);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(code: i32) -> io::Result<u64> {
        Err(io::Error::from_raw_os_error(code))
    }

    #[test]
    fn mount_health() {
        let ok = || Ok(());
        // "Transport endpoint is not connected": the helper is gone.
        assert_eq!(classify(Ok(()), err(libc::ENOTCONN), Some(1), ok), Health::Stale);
        // Our helper answers EIO while the phone is away (it reconnects by itself).
        assert_eq!(classify(Ok(()), err(libc::EIO), Some(1), ok), Health::Offline);
        // A missing folder, or a plain folder on the parent's file system.
        assert_eq!(classify(Ok(()), err(libc::ENOENT), Some(1), ok), Health::NotMounted);
        assert_eq!(classify(Ok(()), Ok(1), Some(1), ok), Health::NotMounted);
        // `stat` still answers from the kernel's attribute cache after the helper died; `statfs` doesn't.
        assert_eq!(classify(err(libc::ENOTCONN).map(drop), Ok(7), Some(1), ok), Health::Stale);
        // A mount point: the listing decides.
        assert_eq!(classify(Ok(()), Ok(7), Some(1), ok), Health::Live);
        assert_eq!(classify(Ok(()), Ok(7), Some(1), || Err(io::Error::from_raw_os_error(libc::EIO))), Health::Offline);
        assert_eq!(classify(Ok(()), Ok(7), Some(1), || Err(io::Error::from_raw_os_error(libc::ENOTCONN))), Health::Stale);
    }

    #[test]
    fn a_plain_folder_is_not_mounted_or_stale() {
        let dir = std::env::temp_dir().join(format!("sc-gui-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!is_stale(&dir));
        assert!(!is_mountpoint(&dir));
        assert_eq!(probe(&dir, true), Health::NotMounted);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
