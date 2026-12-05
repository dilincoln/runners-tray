mod config;
mod demo;
mod github;
mod pool;
mod sys;
mod tray;
mod ui;
mod util;

use config::Config;
use github::{Gh, GhSnapshot, Poller, RunEvent};
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
use gpui_kit::*;
use ksni::blocking::TrayMethods as _;
use pool::{Cmd, Pool, PoolSnapshot};
use std::borrow::Cow;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use sys::{SysSampler, SysStats};
use tray::{Mood, RunnersTray, TrayEvent};

/// Only the icons the popover draws are embedded, not the full Lucide catalog.
struct Assets;

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        const ICONS: &[(&str, &[u8])] = &[
            $((concat!("icons/", $name, ".svg"), include_bytes!(concat!("../assets/icons/", $name, ".svg")))),*
        ];
    };
}

icons!(
    "server", "refresh-cw", "settings", "square", "play", "minus", "plus", "loader-circle",
    "circle", "git-branch", "hourglass", "triangle-alert", "circle-check", "circle-x", "github",
    "file-text", "pause", "bell", "bell-off", "x",
);

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS.iter().find(|(p, _)| *p == path).map(|(_, b)| Cow::Borrowed(*b)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(p, _)| p.starts_with(path))
            .map(|(p, _)| SharedString::from(*p))
            .collect())
    }
}

pub enum AppEvent {
    Pool,
    Gh(GhSnapshot),
    Run(RunEvent),
}

/// App-wide state; the popover view renders from it.
pub struct Model {
    pub cfg: Config,
    pub pool: Arc<Pool>,
    pub pool_snap: PoolSnapshot,
    pub gh: GhSnapshot,
    pub sys: SysStats,
    pub font_ui: SharedString,
    pub font_mono: SharedString,
    sampler: SysSampler,
    gh_req: std::sync::mpsc::Sender<bool>,
    tray: Option<ksni::blocking::Handle<RunnersTray>>,
    window: Option<AnyWindowHandle>,
    /// When the popover last closed by losing focus; a tray click right after that is the
    /// same click that took the focus away, and must not reopen it.
    closed_at: Option<Instant>,
    /// Newest last.
    pub toasts: Vec<ui::Toast>,
    /// The pointer is over the toast stack: their timers pause, as in Sonner.
    pub toast_hover: bool,
    toast_window: Option<AnyWindowHandle>,
    toast_ticking: bool,
    next_toast: u64,
    /// Shared with the GitHub thread, which watches runs in the background while set.
    notify: Arc<AtomicBool>,
}

const TOAST_TICK: Duration = Duration::from_millis(200);

impl Model {
    fn on_event(&mut self, ev: AppEvent, cx: &mut Context<Self>) {
        if demo::enabled() {
            return;
        }
        match ev {
            AppEvent::Pool => {
                self.pool_snap = self.pool.snapshot();
                self.update_tray();
            }
            AppEvent::Gh(snap) => self.gh = snap,
            AppEvent::Run(ev) => {
                if self.cfg.notifications {
                    self.push_toast(ev, cx);
                }
            }
        }
        cx.notify();
    }

    fn on_tray(&mut self, ev: TrayEvent, cx: &mut Context<Self>) {
        match ev {
            TrayEvent::Toggle => self.toggle_window(cx),
            TrayEvent::Start => self.set_running(true),
            TrayEvent::Stop => self.set_running(false),
            TrayEvent::Quit => self.quit(cx),
        }
    }

    fn update_tray(&self) {
        let snap = &self.pool_snap;
        let mood = if snap.error.is_some() {
            Mood::Error
        } else if !snap.running {
            Mood::Stopped
        } else if snap.busy() > 0 {
            Mood::Busy
        } else {
            Mood::Idle
        };
        let summary = if snap.standby() {
            format!("Standby · starts when a job is queued · {} jobs today", snap.jobs_today)
        } else if snap.running {
            format!("{} of {} busy · {} jobs today", snap.busy(), snap.target, snap.jobs_today)
        } else {
            "Stopped".to_string()
        };
        let running = snap.running;
        if let Some(tray) = &self.tray {
            tray.update(|t| {
                t.mood = mood;
                t.summary = summary;
                t.running = running;
            });
        }
    }

    pub fn window_open(&self, cx: &App) -> bool {
        self.window.is_some_and(|w| cx.windows().iter().any(|x| x.window_id() == w.window_id()))
    }

    pub fn set_running(&mut self, running: bool) {
        self.cfg.was_running = running;
        self.cfg.save();
        self.pool.send(if running { Cmd::Start } else { Cmd::Stop });
        if running {
            // Look at the queue now rather than at the next background check.
            let _ = self.gh_req.send(false);
        }
    }

    pub fn set_instances(&mut self, n: u32) {
        let n = n.clamp(1, config::MAX_INSTANCES);
        if n == self.cfg.instances {
            return;
        }
        self.cfg.instances = n;
        self.cfg.save();
        self.pool.send(Cmd::SetInstances(n));
    }

    pub fn refresh(&self) {
        let _ = self.gh_req.send(true);
    }

    pub fn sample_sys(&mut self) {
        self.sys = if demo::enabled() { demo::sys() } else { self.sampler.sample() };
    }

    pub fn quit(&mut self, cx: &mut Context<Self>) {
        self.toasts.clear();
        self.close_toasts(cx);
        self.close_window(cx);
        if let Some(tray) = self.tray.take() {
            tray.shutdown().wait();
        }
        // Stops every runner gracefully, so in-flight jobs are reported as cancelled
        // instead of hanging on GitHub until the runner times out.
        self.pool.shutdown();
        cx.quit();
    }

    pub fn toggle_notifications(&mut self, cx: &mut Context<Self>) {
        self.cfg.notifications = !self.cfg.notifications;
        self.cfg.save();
        self.notify.store(self.cfg.notifications, Ordering::Relaxed);
        if !self.cfg.notifications {
            self.toasts.clear();
            self.close_toasts(cx);
        }
        cx.notify();
    }

    fn push_toast(&mut self, ev: RunEvent, cx: &mut Context<Self>) {
        self.next_toast += 1;
        self.toasts.push(ui::Toast::new(self.next_toast, ev));
        let excess = self.toasts.len().saturating_sub(ui::TOASTS_SHOWN);
        self.toasts.drain(..excess);
        if !self.window_open(cx) {
            self.open_toasts(cx);
        }
        self.start_toast_timer(cx);
        cx.notify();
    }

    /// Starts the toast's exit animation; the timer removes it when that ends.
    pub fn dismiss_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(t) = self.toasts.iter_mut().find(|t| t.id == id && t.leaving.is_none()) {
            t.leaving = Some(ui::TOAST_EXIT);
            cx.notify();
        }
    }

    fn open_toasts(&mut self, cx: &mut Context<Self>) {
        let open = self.toast_window.is_some_and(|w| cx.windows().iter().any(|x| x.window_id() == w.window_id()));
        if open {
            return;
        }
        let options = toast_options(&self.cfg, ui::toast_window_h(self.toasts.len()), cx);
        let model = cx.entity();
        // Deferred for the same reason as the popover: the first frame reads this model.
        cx.defer(move |cx| {
            let view_model = model.clone();
            match cx.open_window(options, |_, cx| cx.new(|cx| ui::ToastStack::new(view_model, cx))) {
                Ok(handle) => model.update(cx, |m, _| m.toast_window = Some(handle.into())),
                Err(e) => eprintln!("could not open the toasts: {e:#}"),
            }
        });
    }

    fn close_toasts(&mut self, cx: &mut App) {
        self.toast_hover = false;
        if let Some(w) = self.toast_window.take() {
            let _ = w.update(cx, |_, window, _| window.remove_window());
        }
    }

    /// Counts the toasts down while any are shown; stops with the last one.
    fn start_toast_timer(&mut self, cx: &mut Context<Self>) {
        if self.toast_ticking {
            return;
        }
        self.toast_ticking = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(TOAST_TICK).await;
            let more = this.update(cx, |m, cx| m.tick_toasts(cx)).unwrap_or(false);
            if !more {
                break;
            }
        })
        .detach();
    }

    fn tick_toasts(&mut self, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        // Exit animations always finish.
        for t in &mut self.toasts {
            if let Some(left) = &mut t.leaving {
                *left = left.saturating_sub(TOAST_TICK);
            }
        }
        let before = self.toasts.len();
        self.toasts.retain(|t| t.leaving.is_none_or(|left| !left.is_zero()));
        changed |= self.toasts.len() != before;
        // The countdown pauses while hovered, and while hidden behind the open popover.
        if !self.toast_hover && !self.window_open(cx) {
            for t in self.toasts.iter_mut().filter(|t| t.leaving.is_none()) {
                t.remaining = t.remaining.saturating_sub(TOAST_TICK);
                if t.remaining.is_zero() {
                    t.leaving = Some(ui::TOAST_EXIT);
                    changed = true;
                }
            }
        }
        if changed {
            cx.notify();
        }
        if self.toasts.is_empty() {
            self.close_toasts(cx);
            self.toast_ticking = false;
            return false;
        }
        true
    }

    pub fn note_focus_lost(&mut self, cx: &mut Context<Self>) {
        self.closed_at = Some(Instant::now());
        self.window = None;
        self.move_toasts(false, cx);
    }

    fn close_window(&mut self, cx: &mut Context<Self>) {
        if let Some(w) = self.window.take() {
            let _ = w.update(cx, |_, window, _| window.remove_window());
            self.move_toasts(false, cx);
        }
    }

    /// Toasts wait while the popover is open, which already shows the same runs:
    /// opening another surface then would take the focus away and close the popover.
    fn move_toasts(&mut self, popover_open: bool, cx: &mut Context<Self>) {
        if popover_open {
            self.close_toasts(cx);
        } else if !self.toasts.is_empty() {
            self.open_toasts(cx);
        }
    }

    fn toggle_window(&mut self, cx: &mut Context<Self>) {
        if self.window_open(cx) {
            self.close_window(cx);
            return;
        }
        if self.closed_at.is_some_and(|t| t.elapsed() < Duration::from_millis(400)) {
            return;
        }
        self.sample_sys();
        let _ = self.gh_req.send(false);

        self.move_toasts(true, cx);
        let model = cx.entity();
        let height = ui::desired_height(self);
        let options = popover_options(&self.cfg, height, cx);
        // Deferred: the first frame renders synchronously and reads this model, which is
        // still borrowed for the current update.
        //
        // `cx.open_window`, not Kit's `open_window`: Kit wraps the view in a Root whose
        // window border asks for a 20px client-side shadow inset. A layer surface has no
        // frame, and with that inset the compositor gets a smaller size than GPUI draws,
        // so the popover spills off the screen edge.
        cx.defer(move |cx| {
            let view_model = model.clone();
            match cx.open_window(options, |window, cx| cx.new(|cx| ui::Popover::new(view_model, window, cx))) {
                Ok(handle) => model.update(cx, |m, _| m.window = Some(handle.into())),
                Err(e) => eprintln!("could not open the popover: {e:#}"),
            }
        });
    }
}

/// Connector name of KDE's primary monitor, from `kscreen-doctor -j`.
fn kde_primary_output() -> Option<String> {
    let out = std::process::Command::new("kscreen-doctor").arg("-j").output().ok()?;
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    json.get("outputs")?
        .as_array()?
        .iter()
        .filter(|o| o.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false))
        .min_by_key(|o| o.get("priority").and_then(|v| v.as_u64()).unwrap_or(u64::MAX))
        .and_then(|o| o.get("name")?.as_str().map(String::from))
}

/// The monitor to open on. Without it the compositor picks one while GPUI renders
/// at another monitor's scale, and the popover comes out misplaced and clipped.
fn pick_display(cfg: &Config, cx: &App) -> Option<std::rc::Rc<dyn PlatformDisplay>> {
    let displays = cx.displays();
    let name = Some(cfg.output.clone()).filter(|s| !s.is_empty()).or_else(kde_primary_output);
    if let Some(name) = name {
        // GPUI's Wayland display UUID is a v5 UUID of the connector name.
        let want = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, name.as_bytes());
        if let Some(d) = displays.iter().find(|d| d.uuid().ok().is_some_and(|u| u.as_bytes() == want.as_bytes())) {
            return Some(d.clone());
        }
    }
    cx.primary_display().or_else(|| displays.first().cloned())
}

fn popover_options(cfg: &Config, height: f32, cx: &App) -> WindowOptions {
    corner_window(cfg, size(px(ui::WIDTH), px(height)), cfg.margin, cfg.margin, true, cx)
}

/// The toast stack sits in the popover's corner and never takes the keyboard.
fn toast_options(cfg: &Config, height: f32, cx: &App) -> WindowOptions {
    corner_window(cfg, size(px(ui::TOAST_WINDOW_W), px(height)), cfg.margin, cfg.margin, false, cx)
}

/// A window in the configured screen corner, `side` px from the side edge and
/// `vertical` px from the top or bottom edge. `interactive` windows take the keyboard.
fn corner_window(cfg: &Config, size: Size<Pixels>, side: f32, vertical: f32, interactive: bool, cx: &App) -> WindowOptions {
    let (side, vertical) = (px(side), px(vertical));
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();

    let kind = if wayland {
        let mut anchor = Anchor::empty();
        anchor |= if cfg.anchor.starts_with("top") { Anchor::TOP } else { Anchor::BOTTOM };
        anchor |= if cfg.anchor.ends_with("left") { Anchor::LEFT } else { Anchor::RIGHT };
        WindowKind::LayerShell(LayerShellOptions {
            namespace: if interactive { "runners-tray" } else { "runners-tray-toasts" }.into(),
            layer: Layer::Overlay,
            anchor,
            exclusive_zone: None,
            exclusive_edge: None,
            margin: Some((vertical, side, vertical, side)),
            keyboard_interactivity: if interactive {
                KeyboardInteractivity::OnDemand
            } else {
                KeyboardInteractivity::None
            },
        })
    } else {
        WindowKind::PopUp
    };

    let display = pick_display(cfg, cx);
    // X11 has no anchoring: place the window in the configured corner ourselves.
    let origin = display
        .as_ref()
        .map(|d| {
            let b = d.bounds();
            let x = if cfg.anchor.ends_with("left") {
                b.origin.x + side
            } else {
                b.origin.x + b.size.width - size.width - side
            };
            let y = if cfg.anchor.starts_with("top") {
                b.origin.y + vertical
            } else {
                b.origin.y + b.size.height - size.height - vertical - px(40.)
            };
            point(x, y)
        })
        .unwrap_or_default();

    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin, size })),
        titlebar: None,
        focus: interactive,
        show: true,
        kind,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some("runners-tray".into()),
        display_id: display.map(|d| d.id()),
        ..Default::default()
    }
}

/// Geist and Geist Mono ship inside the binary (SIL OFL, see assets/fonts/OFL.txt), so
/// the popover matches the prototype whether or not they are installed.
/// How often an on-demand pool checks GitHub's queue while the popover is closed.
const QUEUE_POLL: Duration = Duration::from_secs(10);

const FONTS: &[&[u8]] = &[
    include_bytes!("../assets/fonts/Geist-Regular.ttf"),
    include_bytes!("../assets/fonts/Geist-Medium.ttf"),
    include_bytes!("../assets/fonts/Geist-SemiBold.ttf"),
    include_bytes!("../assets/fonts/GeistMono-Regular.ttf"),
    include_bytes!("../assets/fonts/GeistMono-Medium.ttf"),
    include_bytes!("../assets/fonts/GeistMono-SemiBold.ttf"),
];

fn pick_font(cx: &App, wanted: &str, fallbacks: &[&str]) -> SharedString {
    let names = cx.text_system().all_font_names();
    std::iter::once(wanted)
        .chain(fallbacks.iter().copied())
        .find(|f| names.iter().any(|n| n == f))
        .unwrap_or(wanted)
        .to_string()
        .into()
}

fn main() {
    let cfg = Config::load();

    application().with_assets(Assets).run(move |cx| {
        gpui_kit::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);
        cx.set_quit_mode(QuitMode::Explicit);
        if let Err(e) = cx.text_system().add_fonts(FONTS.iter().map(|f| Cow::Borrowed(*f)).collect()) {
            eprintln!("could not load bundled fonts: {e:#}");
        }

        let font_ui = pick_font(cx, &cfg.font_ui, &["Inter", "Noto Sans", "DejaVu Sans"]);
        let font_mono = pick_font(
            cx,
            &cfg.font_mono,
            &["JetBrains Mono", "JetBrainsMono Nerd Font Mono", "Noto Sans Mono", "DejaVu Sans Mono"],
        );

        let (ev_tx, ev_rx) = async_channel::unbounded::<AppEvent>();
        let (tray_tx, tray_rx) = async_channel::unbounded::<TrayEvent>();
        let gh = Arc::new(Gh::new());

        let pool = {
            let ev_tx = ev_tx.clone();
            Arc::new(Pool::spawn(&cfg, gh.clone(), move || {
                let _ = ev_tx.try_send(AppEvent::Pool);
            }))
        };

        // GitHub polling thread: blocking HTTP stays off the UI thread. The UI asks for a
        // full poll while the popover is open. An on-demand pool also needs to know about
        // queued jobs while it is closed, so then the thread checks the queue on its own
        // every QUEUE_POLL (mostly `304 Not Modified`, which costs no rate limit).
        let (gh_req, gh_rx) = std::sync::mpsc::channel::<bool>();
        let notify = Arc::new(AtomicBool::new(cfg.notifications));
        {
            let mut poller = Poller::new(gh.clone(), cfg.org.clone(), cfg.name_prefix.clone(), &cfg.labels);
            let ev_tx = ev_tx.clone();
            let pool = pool.clone();
            let notify = notify.clone();
            let debug = std::env::var_os("RT_DEBUG").is_some();
            std::thread::Builder::new()
                .name("github".into())
                .spawn(move || loop {
                    let full = match gh_rx.recv_timeout(QUEUE_POLL) {
                        Ok(force) => Some(force),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => return,
                    };
                    let snap = pool.snapshot();
                    let watch_queue = snap.running && snap.on_demand;
                    // Runs only use the pool while it is enabled, so there is nothing to
                    // announce while it is stopped.
                    let watch_runs = snap.running && notify.load(Ordering::Relaxed);
                    let send_runs = |poller: &mut Poller| {
                        for ev in poller.take_events() {
                            if debug {
                                eprintln!("gh run event: {ev:?}");
                            }
                            if watch_runs {
                                let _ = ev_tx.send_blocking(AppEvent::Run(ev));
                            }
                        }
                    };
                    let started = Instant::now();
                    match full {
                        Some(mut force) => {
                            // Collapse requests that piled up during a slow poll.
                            while let Ok(f) = gh_rx.try_recv() {
                                force |= f;
                            }
                            poller.poll(force, |snap| {
                                if debug {
                                    eprintln!(
                                        "gh: {:?} running={} queued={} demand={} recent={} loaded={} err={:?}",
                                        started.elapsed(), snap.running.len(), snap.queued.len(), snap.demand,
                                        snap.recent.len(), snap.loaded, snap.error
                                    );
                                }
                                if watch_queue && snap.error.is_none() {
                                    pool.send(Cmd::Demand(snap.demand));
                                }
                                let _ = ev_tx.send_blocking(AppEvent::Gh(snap));
                            });
                            send_runs(&mut poller);
                        }
                        None if watch_queue || watch_runs => {
                            if let Some(snap) = poller.poll_active() {
                                if debug {
                                    eprintln!("gh queue: {:?} demand={}", started.elapsed(), snap.demand);
                                }
                                if watch_queue {
                                    pool.send(Cmd::Demand(snap.demand));
                                }
                                let _ = ev_tx.send_blocking(AppEvent::Gh(snap));
                            }
                            send_runs(&mut poller);
                        }
                        None => {}
                    }
                })
                .expect("spawn github thread");
        }

        let tray = RunnersTray {
            tx: tray_tx,
            mood: Mood::Stopped,
            running: false,
            summary: "Stopped".into(),
        }
        .spawn()
        .map_err(|e| eprintln!("tray unavailable: {e}"))
        .ok();

        if cfg.restore_on_launch && cfg.was_running {
            pool.send(Cmd::Start);
        }
        let poll_every = Duration::from_secs(cfg.poll_seconds.max(2));

        let model = cx.new(|_| Model {
            cfg,
            pool,
            pool_snap: PoolSnapshot::default(),
            gh: GhSnapshot::default(),
            sys: SysStats::default(),
            font_ui,
            font_mono,
            sampler: SysSampler::default(),
            gh_req,
            tray,
            window: None,
            closed_at: None,
            toasts: Vec::new(),
            toast_hover: false,
            toast_window: None,
            toast_ticking: false,
            next_toast: 0,
            notify: notify.clone(),
        });

        cx.spawn({
            let model = model.clone();
            async move |cx| {
                while let Ok(ev) = ev_rx.recv().await {
                    model.update(cx, |m, cx| m.on_event(ev, cx));
                }
            }
        })
        .detach();

        cx.spawn({
            let model = model.clone();
            async move |cx| {
                while let Ok(ev) = tray_rx.recv().await {
                    model.update(cx, |m, cx| m.on_tray(ev, cx));
                }
            }
        })
        .detach();

        // While the popover is open: clocks tick every second, CPU/RAM every 2s,
        // GitHub every `poll_seconds`. While closed this loop does nothing.
        cx.spawn({
            let model = model.clone();
            async move |cx| {
                let mut tick: u64 = 0;
                let mut last_poll = Instant::now();
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    tick += 1;
                    model.update(cx, |m, cx| {
                        if !m.window_open(cx) {
                            return;
                        }
                        if tick % 2 == 0 {
                            m.sample_sys();
                        }
                        if last_poll.elapsed() >= poll_every {
                            last_poll = Instant::now();
                            let _ = m.gh_req.send(false);
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();

        model.update(cx, |m, cx| {
            if demo::enabled() {
                m.pool_snap = demo::pool();
                m.gh = demo::gh();
                m.cfg.instances = m.pool_snap.target;
                if m.cfg.notifications {
                    for ev in demo::run_events() {
                        m.push_toast(ev, cx);
                    }
                    // RT_KEEP_OPEN: long enough to look at.
                    for t in m.toasts.iter_mut().filter(|_| std::env::var_os("RT_KEEP_OPEN").is_some()) {
                        t.remaining = Duration::from_secs(120);
                    }
                }
            } else {
                m.pool_snap = m.pool.snapshot();
            }
            m.update_tray();
            cx.notify();
        });
    });
}
