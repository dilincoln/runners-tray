//! The runner pool: one supervisor thread owns every runner process.
//!
//! Layout under `~/.local/share/runners-tray`:
//! - `pkg/<version>/`                the extracted actions/runner release, downloaded once
//! - `instances/runner-N/`           a hardlinked copy of the package, registered as `<prefix>-N`
//! - `instances/runner-N/.tray.pid`  process group of the instance's `run.sh`
//! - `logs/runner-N.log`             the instance's console output
//!
//! With `on_demand` (the default), a running pool is a standby pool: instances start
//! only while GitHub has queued jobs they can take (the app feeds the queue size in
//! with `Cmd::Demand`), and an instance idle for `idle_minutes` stops again. Every
//! instance stays registered, so GitHub keeps queued jobs waiting for it meanwhile.
//!
//! Runners do not depend on the tray app staying alive: their output goes straight to
//! the log file, which the supervisor tails. When the app restarts (or crashes), it
//! adopts the instances that are still running instead of killing them, so restarting
//! the tray never cancels a CI job. State comes from the runner's own console lines
//! ("Listening for Jobs", "Running job: …", "Job … completed with result: …"), so
//! tracking it costs no API calls.

use crate::config::{cargo_home, data_dir, logs_dir, Config, MAX_INSTANCES};
use crate::github::Gh;
use crate::util::{local_midnight, now};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq)]
pub enum SlotState {
    Offline,
    /// Downloading the runner or registering the instance with GitHub.
    Preparing,
    Starting,
    Idle,
    Busy { job: String, since: i64 },
    Stopping,
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct SlotView {
    pub index: u32,
    pub state: SlotState,
    /// Above the instance count: stops as soon as its current job finishes.
    pub retiring: bool,
}

#[derive(Debug, Clone, Default)]
pub struct PoolSnapshot {
    pub running: bool,
    /// Instances start only when jobs are queued, and stop when idle.
    pub on_demand: bool,
    pub target: u32,
    pub slots: Vec<SlotView>,
    /// When the pool was last started or stopped.
    pub changed_at: i64,
    pub jobs_today: u32,
    pub version: Option<String>,
    pub note: Option<String>,
    pub error: Option<String>,
}

impl PoolSnapshot {
    pub fn count(&self, f: impl Fn(&SlotState) -> bool) -> usize {
        self.slots.iter().filter(|s| f(&s.state)).count()
    }
    pub fn busy(&self) -> usize {
        self.count(|s| matches!(s, SlotState::Busy { .. }))
    }
    pub fn starting(&self) -> usize {
        self.count(|s| matches!(s, SlotState::Starting | SlotState::Preparing))
    }
    pub fn idle(&self) -> usize {
        self.count(|s| matches!(s, SlotState::Idle))
    }
    /// Enabled, but no instance is up because nothing is queued.
    pub fn standby(&self) -> bool {
        self.running && self.on_demand && self.slots.iter().all(|s| matches!(s.state, SlotState::Offline | SlotState::Failed(_)))
    }
}

pub enum Cmd {
    Start,
    Stop,
    SetInstances(u32),
    /// Queued jobs on GitHub that this pool can take.
    Demand(u32),
    /// Stop every instance and reply once they are gone (or after a timeout).
    Shutdown(Sender<()>),
}

enum Msg {
    Cmd(Cmd),
    Prepared(u32, Result<(), String>),
    Note(Option<String>),
}

pub struct Pool {
    tx: Sender<Msg>,
    snap: Arc<Mutex<PoolSnapshot>>,
}

impl Pool {
    pub fn spawn(cfg: &Config, gh: Arc<Gh>, notify: impl Fn() + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let snap = Arc::new(Mutex::new(PoolSnapshot::default()));
        let mut sup = Supervisor {
            org: cfg.org.clone(),
            prefix: cfg.name_prefix.clone(),
            labels: cfg.labels.clone(),
            gh,
            tx: tx.clone(),
            slots: (1..=MAX_INSTANCES).map(Slot::new).collect(),
            running: false,
            on_demand: cfg.on_demand,
            idle_timeout: Duration::from_secs(u64::from(cfg.idle_minutes.max(1)) * 60),
            demand: 0,
            target: cfg.instances(),
            changed_at: now(),
            jobs_today: 0,
            day: local_midnight(now()),
            note: None,
            error: None,
            snap: snap.clone(),
            notify: Box::new(notify),
            shutdown: None,
        };
        std::thread::Builder::new()
            .name("pool".into())
            .spawn(move || sup.run(rx))
            .expect("spawn pool thread");
        Self { tx, snap }
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(Msg::Cmd(cmd));
    }

    pub fn snapshot(&self) -> PoolSnapshot {
        self.snap.lock().unwrap().clone()
    }

    /// Blocks until every runner process has exited (at most ~20s).
    pub fn shutdown(&self) {
        let (tx, rx) = mpsc::channel();
        self.send(Cmd::Shutdown(tx));
        let _ = rx.recv_timeout(Duration::from_secs(25));
    }
}

/// Follows a log file from a byte offset, yielding complete lines.
struct LogTail {
    path: PathBuf,
    pos: u64,
    partial: String,
}

impl LogTail {
    fn read_lines(&mut self) -> Vec<String> {
        let Ok(mut file) = std::fs::File::open(&self.path) else { return Vec::new() };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len < self.pos {
            // Truncated by a new session of the same instance.
            self.pos = 0;
            self.partial.clear();
        }
        if len == self.pos || file.seek(SeekFrom::Start(self.pos)).is_err() {
            return Vec::new();
        }
        let mut buf = Vec::new();
        if file.read_to_end(&mut buf).is_err() {
            return Vec::new();
        }
        self.pos += buf.len() as u64;
        self.partial.push_str(&String::from_utf8_lossy(&buf));
        let mut lines: Vec<String> = self.partial.split('\n').map(String::from).collect();
        self.partial = lines.pop().unwrap_or_default();
        lines
    }
}

struct Proc {
    /// Process group of `run.sh`; equal to its pid.
    pgid: i32,
    /// Present when this app spawned it; adopted instances have no handle.
    child: Option<Child>,
    stop_sent: Option<Instant>,
    log: LogTail,
}

impl Proc {
    /// `Some(code)` once `run.sh` has exited (`None` code: killed by a signal).
    fn exited(&mut self) -> Option<Option<i32>> {
        match &mut self.child {
            Some(child) => child.try_wait().ok().flatten().map(|s| s.code()),
            None => (!pid_alive(self.pgid)).then_some(None),
        }
    }

    fn signal(&self, sig: i32) {
        // SAFETY: kill(2) on the process group created for this instance.
        unsafe {
            libc::kill(-self.pgid, sig);
        }
    }
}

struct Slot {
    index: u32,
    state: SlotState,
    proc: Option<Proc>,
    retiring: bool,
    restart_at: Option<Instant>,
    failures: u32,
    /// Since when the instance has been listening without a job.
    idle_since: Option<Instant>,
    /// GitHub deleted the registration; register again once the process exits.
    reregister: bool,
}

impl Slot {
    fn new(index: u32) -> Self {
        Self {
            index,
            state: SlotState::Offline,
            proc: None,
            retiring: false,
            restart_at: None,
            failures: 0,
            idle_since: None,
            reregister: false,
        }
    }
    fn name(&self) -> String {
        format!("runner-{}", self.index)
    }
    fn dir(&self) -> PathBuf {
        instance_dir(self.index)
    }
    fn log_path(&self) -> PathBuf {
        logs_dir().join(format!("{}.log", self.name()))
    }
    fn configured(&self) -> bool {
        self.dir().join(".runner").exists()
    }
}

fn instance_dir(index: u32) -> PathBuf {
    data_dir().join("instances").join(format!("runner-{index}"))
}

struct Supervisor {
    org: String,
    prefix: String,
    labels: Vec<String>,
    gh: Arc<Gh>,
    tx: Sender<Msg>,
    slots: Vec<Slot>,
    running: bool,
    on_demand: bool,
    idle_timeout: Duration,
    demand: u32,
    target: u32,
    changed_at: i64,
    jobs_today: u32,
    day: i64,
    note: Option<String>,
    error: Option<String>,
    snap: Arc<Mutex<PoolSnapshot>>,
    notify: Box<dyn Fn() + Send>,
    shutdown: Option<(Sender<()>, Instant)>,
}

const STOP_GRACE: Duration = Duration::from_secs(15);
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(20);
const TICK: Duration = Duration::from_millis(500);

impl Supervisor {
    fn run(&mut self, rx: mpsc::Receiver<Msg>) {
        self.adopt();
        self.publish();
        let mut next_tick = Instant::now() + TICK;
        loop {
            let wait = next_tick.saturating_duration_since(Instant::now());
            match rx.recv_timeout(wait) {
                Ok(msg) => self.handle(msg),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if Instant::now() >= next_tick {
                self.tick();
                next_tick = Instant::now() + TICK;
            }
        }
    }

    /// Takes over instances a previous run of the app left running, and stops any
    /// other runner process found in the instance directories (duplicates that would
    /// fight over the same GitHub session).
    fn adopt(&mut self) {
        let mut kept = Vec::new();
        for slot in &mut self.slots {
            let dir = slot.dir();
            let pid_file = dir.join(".tray.pid");
            let Some(pgid) = std::fs::read_to_string(&pid_file).ok().and_then(|s| s.trim().parse::<i32>().ok())
            else {
                continue;
            };
            if !(pid_alive(pgid) && process_cwd_in(pgid, &dir)) {
                let _ = std::fs::remove_file(&pid_file);
                continue;
            }
            let started = std::fs::metadata(&pid_file)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64);
            kept.push(pgid);
            slot.proc = Some(Proc {
                pgid,
                child: None,
                stop_sent: None,
                log: LogTail { path: slot.log_path(), pos: 0, partial: String::new() },
            });
            slot.state = SlotState::Starting;
            self.running = true;
            if let Some(t) = started {
                self.changed_at = self.changed_at.min(t);
            }
        }

        for pgid in stray_runner_groups(&kept) {
            // SAFETY: kill(2) on a process group whose members run from our instance
            // directories but that no slot owns.
            unsafe {
                libc::kill(-pgid, libc::SIGTERM);
            }
        }

        // Replay the adopted instances' logs to recover their current state.
        for i in 0..self.slots.len() {
            self.read_log(i, true);
        }
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Cmd(Cmd::Start) => {
                if !self.running {
                    self.changed_at = now();
                }
                self.running = true;
                self.error = None;
                for slot in &mut self.slots {
                    slot.failures = 0;
                    if matches!(slot.state, SlotState::Failed(_)) && slot.proc.is_none() {
                        slot.state = SlotState::Offline;
                    }
                }
                self.reconcile();
            }
            Msg::Cmd(Cmd::Stop) => {
                self.running = false;
                self.changed_at = now();
                self.reconcile();
            }
            Msg::Cmd(Cmd::SetInstances(n)) => {
                self.target = n.clamp(1, MAX_INSTANCES);
                self.reconcile();
            }
            Msg::Cmd(Cmd::Demand(n)) => {
                let changed = n != self.demand;
                self.demand = n;
                if !self.reconcile() && !changed {
                    return;
                }
            }
            Msg::Cmd(Cmd::Shutdown(reply)) => {
                self.running = false;
                self.reconcile();
                self.shutdown = Some((reply, Instant::now()));
            }
            Msg::Prepared(idx, result) => {
                self.note = None;
                let slot = &mut self.slots[idx as usize - 1];
                match result {
                    Ok(()) => {
                        slot.state = SlotState::Offline;
                        self.reconcile();
                    }
                    Err(e) => {
                        slot.state = SlotState::Failed(e.clone());
                        self.error = Some(e);
                    }
                }
            }
            Msg::Note(note) => self.note = note,
        }
        self.publish();
    }

    /// Which slots should have a process right now.
    fn plan(&self) -> Vec<bool> {
        let n = self.slots.len();
        let target = (self.target as usize).min(n);
        let mut want = vec![false; n];
        if !self.running {
            return want;
        }
        if !self.on_demand {
            want[..target].fill(true);
            return want;
        }

        let busy = self.slots.iter().filter(|s| matches!(s.state, SlotState::Busy { .. })).count();
        let needed = (busy + self.demand as usize).min(target);
        let mut kept = 0;
        // Keep what is up: an instance that just started may be about to take a job
        // that GitHub still reports as queued.
        for (i, s) in self.slots.iter().enumerate().take(target) {
            if s.proc.is_some() && s.state != SlotState::Stopping {
                want[i] = true;
                kept += 1;
            }
        }
        // Bring more up, lowest numbers first.
        for (i, s) in self.slots.iter().enumerate().take(target) {
            if kept >= needed {
                break;
            }
            if !want[i] && s.restart_at.is_none() && !matches!(s.state, SlotState::Failed(_)) {
                want[i] = true;
                kept += 1;
            }
        }
        // Let the surplus go once it has idled long enough, highest numbers first.
        for i in (0..target).rev() {
            if kept <= needed {
                break;
            }
            let s = &self.slots[i];
            if want[i] && s.state == SlotState::Idle && s.idle_since.is_some_and(|t| t.elapsed() >= self.idle_timeout) {
                want[i] = false;
                kept -= 1;
            }
        }
        want
    }

    /// Brings processes in line with the plan. Returns whether anything was done.
    fn reconcile(&mut self) -> bool {
        let want = self.plan();
        let mut acted = false;
        for (i, &wanted) in want.iter().enumerate() {
            let slot = &mut self.slots[i];
            match (wanted, slot.proc.is_some()) {
                (true, false) => {
                    if matches!(slot.state, SlotState::Preparing | SlotState::Failed(_)) {
                        continue;
                    }
                    slot.retiring = false;
                    acted = true;
                    if slot.configured() {
                        self.start(i);
                    } else {
                        self.prepare(i);
                    }
                }
                (true, true) => slot.retiring = false,
                (false, true) => {
                    // Shrinking the pool waits for the job; stopping the pool does not.
                    let busy = matches!(slot.state, SlotState::Busy { .. });
                    if self.running && busy {
                        acted |= !slot.retiring;
                        slot.retiring = true;
                    } else if slot.state != SlotState::Stopping {
                        acted = true;
                        stop(slot);
                    }
                }
                (false, false) => {
                    if matches!(slot.state, SlotState::Failed(_)) && !self.running {
                        slot.state = SlotState::Offline;
                        acted = true;
                    }
                    if !self.running {
                        slot.restart_at = None;
                    }
                    // Register standby instances ahead of time, so the first queued
                    // job does not also wait for config.sh.
                    let standby = self.running && self.on_demand && (i as u32) < self.target;
                    if standby && slot.state == SlotState::Offline && !slot.configured() {
                        acted = true;
                        self.prepare(i);
                    }
                }
            }
        }
        acted
    }

    fn prepare(&mut self, i: usize) {
        let slot = &mut self.slots[i];
        slot.state = SlotState::Preparing;
        let (idx, dir, name) = (slot.index, slot.dir(), format!("{}-{}", self.prefix, slot.index));
        let (gh, org, labels, tx) = (self.gh.clone(), self.org.clone(), self.labels.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let result = prepare_instance(&gh, &org, &name, &labels, &dir, &tx);
            let _ = tx.send(Msg::Prepared(idx, result));
        });
    }

    fn start(&mut self, i: usize) {
        let slot = &mut self.slots[i];
        let dir = slot.dir();
        let log_path = slot.log_path();
        let _ = std::fs::create_dir_all(logs_dir());
        let (out, err) = match std::fs::File::create(&log_path).and_then(|f| Ok((f.try_clone()?, f))) {
            Ok(files) => files,
            Err(e) => {
                slot.state = SlotState::Failed(format!("log file: {e}"));
                return;
            }
        };

        let mut cmd = Command::new(dir.join("run.sh"));
        cmd.current_dir(&dir)
            // `cargo` stays rustup's proxy on PATH; only the registry and git cache move.
            // An instance's `.env` still wins, as the runner applies it to every job.
            .env("CARGO_HOME", cargo_home(&slot.name()))
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            // Own process group: a stop signal reaches run.sh, Runner.Listener and the
            // job's Runner.Worker together, and the runner is not tied to this app.
            .process_group(0);
        // SAFETY: only async-signal-safe libc calls between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                // A parent started in the background by a shell may have SIGINT ignored,
                // and ignored signals survive exec: the runner would then ignore Stop.
                for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT, libc::SIGPIPE] {
                    libc::signal(sig, libc::SIG_DFL);
                }
                let mut all: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut all);
                libc::sigprocmask(libc::SIG_SETMASK, &all, std::ptr::null_mut());
                Ok(())
            });
        }

        match cmd.spawn() {
            Ok(child) => {
                let pgid = child.id() as i32;
                let _ = std::fs::write(dir.join(".tray.pid"), pgid.to_string());
                slot.proc = Some(Proc {
                    pgid,
                    child: Some(child),
                    stop_sent: None,
                    log: LogTail { path: log_path, pos: 0, partial: String::new() },
                });
                slot.state = SlotState::Starting;
                slot.restart_at = None;
                slot.idle_since = None;
            }
            Err(e) => slot.state = SlotState::Failed(format!("spawn run.sh: {e}")),
        }
    }

    /// Applies new console lines of slot `i`. `replay` is the catch-up read of an
    /// adopted instance: it restores state without counting old jobs as new.
    fn read_log(&mut self, i: usize, replay: bool) -> bool {
        let Some(p) = self.slots[i].proc.as_mut() else { return false };
        let lines = p.log.read_lines();
        let changed = !lines.is_empty();
        for line in lines {
            self.on_line(i, &line, replay);
        }
        changed
    }

    fn on_line(&mut self, i: usize, line: &str, replay: bool) {
        let slot = &mut self.slots[i];
        // Strip the "2026-12-04 18:51:10Z: " prefix the runner prints.
        let text = line.split_once("Z: ").map(|(_, t)| t).unwrap_or(line).trim();

        if text.contains("Listening for Jobs") {
            if slot.state != SlotState::Stopping {
                slot.state = SlotState::Idle;
                slot.idle_since = Some(Instant::now());
            }
            slot.failures = 0;
        } else if text.contains("registration has been deleted") {
            // GitHub removes runners that have not connected for a while (14 days),
            // which an on-demand instance can easily reach.
            slot.reregister = true;
        } else if let Some(job) = text.strip_prefix("Running job: ") {
            if slot.state != SlotState::Stopping {
                slot.state = SlotState::Busy { job: job.to_string(), since: now() };
                slot.idle_since = None;
            }
        } else if text.starts_with("Job ") && text.contains(" completed with result: ") {
            if slot.state != SlotState::Stopping {
                slot.state = SlotState::Idle;
                slot.idle_since = Some(Instant::now());
            }
            if !replay {
                let today = local_midnight(now());
                if today != self.day {
                    self.day = today;
                    self.jobs_today = 0;
                }
                self.jobs_today += 1;
            }
            if slot.retiring {
                slot.retiring = false;
                stop(slot);
            }
        }
    }

    fn tick(&mut self) {
        let mut changed = false;
        for i in 0..self.slots.len() {
            changed |= self.read_log(i, false);
        }
        let want = self.plan();
        for (i, &wanted) in want.iter().enumerate() {
            let slot = &mut self.slots[i];

            if let Some(p) = slot.proc.as_mut() {
                if let Some(code) = p.exited() {
                    let requested = p.stop_sent.is_some();
                    slot.proc = None;
                    let _ = std::fs::remove_file(slot.dir().join(".tray.pid"));
                    changed = true;
                    if slot.reregister {
                        slot.reregister = false;
                        slot.state = SlotState::Offline;
                        let dir = slot.dir();
                        for file in [".runner", ".credentials", ".credentials_rsaparams"] {
                            let _ = std::fs::remove_file(dir.join(file));
                        }
                    } else if requested || !wanted {
                        slot.state = SlotState::Offline;
                    } else {
                        // Crashed or lost its registration: retry with backoff.
                        slot.failures += 1;
                        let code = code.map_or("signal".into(), |c| c.to_string());
                        slot.state = SlotState::Failed(format!("exited ({code}), see log"));
                        let wait = 5u64 << slot.failures.min(5);
                        slot.restart_at = Some(Instant::now() + Duration::from_secs(wait));
                    }
                } else if p.stop_sent.is_some_and(|sent| sent.elapsed() > STOP_GRACE) {
                    p.signal(libc::SIGKILL);
                }
            }

            if let Some(at) = slot.restart_at {
                if !self.running {
                    slot.restart_at = None;
                } else if Instant::now() >= at && slot.proc.is_none() {
                    slot.restart_at = None;
                    slot.state = SlotState::Offline;
                    changed = true;
                }
            }
        }
        // Idle instances expire with time alone, so on-demand pools reconcile every tick.
        if self.reconcile() || changed {
            self.publish();
        }

        if let Some((_, since)) = &self.shutdown {
            let all_gone = self.slots.iter().all(|s| s.proc.is_none());
            if all_gone || since.elapsed() > SHUTDOWN_LIMIT {
                for slot in &self.slots {
                    if let Some(p) = &slot.proc {
                        p.signal(libc::SIGKILL);
                    }
                }
                if let Some((reply, _)) = self.shutdown.take() {
                    let _ = reply.send(());
                }
            }
        }
    }

    fn publish(&self) {
        let highest_alive = self
            .slots
            .iter()
            .filter(|s| s.proc.is_some() || s.state == SlotState::Preparing)
            .map(|s| s.index)
            .max()
            .unwrap_or(0);
        let shown = self.target.max(highest_alive);
        let snapshot = PoolSnapshot {
            running: self.running,
            on_demand: self.on_demand,
            target: self.target,
            slots: self
                .slots
                .iter()
                .take(shown as usize)
                .map(|s| SlotView { index: s.index, state: s.state.clone(), retiring: s.retiring })
                .collect(),
            changed_at: self.changed_at,
            jobs_today: self.jobs_today,
            version: installed_version(),
            note: self.note.clone(),
            error: self.error.clone(),
        };
        *self.snap.lock().unwrap() = snapshot;
        (self.notify)();
    }
}

fn stop(slot: &mut Slot) {
    if let Some(p) = slot.proc.as_mut() {
        if p.stop_sent.is_none() {
            // The runner treats SIGINT like Ctrl-C: it closes its session and exits.
            p.signal(libc::SIGINT);
            p.stop_sent = Some(Instant::now());
        }
        slot.state = SlotState::Stopping;
    }
    slot.retiring = false;
}

/// Alive and not a zombie.
fn pid_alive(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| s.rsplit_once(") ").map(|(_, rest)| !rest.starts_with('Z')))
        .unwrap_or(false)
}

fn process_cwd_in(pid: i32, dir: &Path) -> bool {
    let canon = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    std::fs::read_link(format!("/proc/{pid}/cwd")).is_ok_and(|cwd| cwd.starts_with(&canon))
}

/// Process groups with a member running from an instance directory, minus `keep`.
fn stray_runner_groups(keep: &[i32]) -> Vec<i32> {
    let root = data_dir().join("instances");
    let root = std::fs::canonicalize(&root).unwrap_or(root);
    let mut groups = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else { return groups };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
        let in_instances = std::fs::read_link(format!("/proc/{pid}/cwd")).is_ok_and(|c| c.starts_with(&root))
            || std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|e| e.starts_with(&root));
        if !in_instances {
            continue;
        }
        // SAFETY: getpgid(2) only reads the process table.
        let pgid = unsafe { libc::getpgid(pid) };
        if pgid > 0 && !keep.contains(&pgid) && !groups.contains(&pgid) {
            groups.push(pgid);
        }
    }
    groups
}

// ---------------------------------------------------------------------------
// Package and instance setup (runs on short-lived worker threads)

static PKG_LOCK: Mutex<()> = Mutex::new(());
static REG_TOKEN: Mutex<Option<(String, Instant)>> = Mutex::new(None);

fn pkg_root() -> PathBuf {
    data_dir().join("pkg")
}

/// Version of the newest downloaded package, if any.
pub fn installed_version() -> Option<String> {
    let mut versions: Vec<String> = std::fs::read_dir(pkg_root())
        .ok()?
        .flatten()
        .filter(|e| e.path().join("config.sh").exists())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    versions.sort_by_key(|v| v.split('.').map(|p| p.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>());
    versions.pop()
}

fn ensure_package(gh: &Gh, tx: &Sender<Msg>) -> Result<PathBuf, String> {
    let _guard = PKG_LOCK.lock().unwrap();
    if let Some(v) = installed_version() {
        return Ok(pkg_root().join(v));
    }
    let (version, url) = gh.latest_runner()?;
    let _ = tx.send(Msg::Note(Some(format!("Downloading runner {version}…"))));
    let root = pkg_root();
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let tarball = root.join(format!("runner-{version}.tar.gz"));
    let staging = root.join(format!(".staging-{version}"));
    gh.download(&url, &tarball)?;
    std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    let _ = tx.send(Msg::Note(Some(format!("Extracting runner {version}…"))));
    let status = Command::new("tar")
        .arg("xzf")
        .arg(&tarball)
        .arg("-C")
        .arg(&staging)
        .status()
        .map_err(|e| format!("tar: {e}"))?;
    let _ = std::fs::remove_file(&tarball);
    if !status.success() {
        return Err("could not extract the runner package".into());
    }
    let dest = root.join(&version);
    std::fs::rename(&staging, &dest).map_err(|e| e.to_string())?;
    let _ = tx.send(Msg::Note(None));
    Ok(dest)
}

fn registration_token(gh: &Gh, org: &str) -> Result<String, String> {
    let mut slot = REG_TOKEN.lock().unwrap();
    if let Some((token, at)) = slot.as_ref() {
        if at.elapsed() < Duration::from_secs(45 * 60) {
            return Ok(token.clone());
        }
    }
    let token = gh.registration_token(org)?;
    *slot = Some((token.clone(), Instant::now()));
    Ok(token)
}

fn prepare_instance(
    gh: &Gh,
    org: &str,
    name: &str,
    labels: &[String],
    dir: &Path,
    tx: &Sender<Msg>,
) -> Result<(), String> {
    let pkg = ensure_package(gh, tx)?;
    if !dir.join("config.sh").exists() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        // Hardlinks: every instance shares the package's bytes on disk. The runner's
        // self-update replaces files by renaming, which never writes through a link.
        let status = Command::new("cp")
            .arg("-al")
            .arg(pkg.join("."))
            .arg(dir)
            .status()
            .map_err(|e| format!("cp: {e}"))?;
        if !status.success() {
            return Err("could not create the instance directory".into());
        }
    }
    let _ = tx.send(Msg::Note(Some(format!("Registering {name}…"))));
    let token = registration_token(gh, org)?;
    let mut cmd = Command::new(dir.join("config.sh"));
    cmd.current_dir(dir).args([
        "--unattended",
        "--url",
        &format!("https://github.com/{org}"),
        "--token",
        &token,
        "--name",
        name,
        "--work",
        "_work",
        "--replace",
    ]);
    if !labels.is_empty() {
        cmd.args(["--labels", &labels.join(",")]);
    }
    let out = cmd.stdin(Stdio::null()).output().map_err(|e| format!("config.sh: {e}"))?;
    let _ = std::fs::create_dir_all(logs_dir());
    let _ = std::fs::write(
        logs_dir().join(format!("{}-config.log", dir.file_name().unwrap_or_default().to_string_lossy())),
        [out.stdout.as_slice(), out.stderr.as_slice()].concat(),
    );
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("see config log");
        return Err(format!("config.sh failed: {}", last.trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sup(target: u32, demand: u32, on_demand: bool) -> Supervisor {
        let (tx, _rx) = mpsc::channel();
        Supervisor {
            org: "org".into(),
            prefix: "host".into(),
            labels: Vec::new(),
            gh: Arc::new(Gh::new()),
            tx,
            slots: (1..=MAX_INSTANCES).map(Slot::new).collect(),
            running: true,
            on_demand,
            idle_timeout: Duration::from_secs(300),
            demand,
            target,
            changed_at: 0,
            jobs_today: 0,
            day: 0,
            note: None,
            error: None,
            snap: Arc::new(Mutex::new(PoolSnapshot::default())),
            notify: Box::new(|| {}),
            shutdown: None,
        }
    }

    /// Gives slot `i` (0-based) a fake live process in `state`.
    fn live(s: &mut Supervisor, i: usize, state: SlotState) {
        let slot = &mut s.slots[i];
        slot.proc = Some(Proc {
            pgid: 0,
            child: None,
            stop_sent: None,
            log: LogTail { path: PathBuf::new(), pos: 0, partial: String::new() },
        });
        if state == SlotState::Idle {
            slot.idle_since = Some(Instant::now());
        }
        slot.state = state;
    }

    fn wanted(s: &Supervisor) -> Vec<usize> {
        s.plan().iter().enumerate().filter(|(_, w)| **w).map(|(i, _)| i).collect()
    }

    fn busy() -> SlotState {
        SlotState::Busy { job: "job".into(), since: 0 }
    }

    #[test]
    fn standby_without_queued_jobs() {
        assert_eq!(wanted(&sup(4, 0, true)), Vec::<usize>::new());
    }

    #[test]
    fn starts_one_instance_per_queued_job_up_to_the_limit() {
        assert_eq!(wanted(&sup(4, 2, true)), vec![0, 1]);
        assert_eq!(wanted(&sup(3, 10, true)), vec![0, 1, 2]);
    }

    #[test]
    fn busy_instances_count_towards_the_need() {
        let mut s = sup(4, 1, true);
        live(&mut s, 2, busy());
        assert_eq!(wanted(&s), vec![0, 2]);
    }

    #[test]
    fn idle_instances_stay_until_the_timeout() {
        let mut s = sup(4, 0, true);
        live(&mut s, 0, SlotState::Idle);
        live(&mut s, 1, busy());
        assert_eq!(wanted(&s), vec![0, 1]);

        s.slots[0].idle_since = Some(Instant::now() - Duration::from_secs(301));
        assert_eq!(wanted(&s), vec![1]);
    }

    #[test]
    fn expired_idle_instance_stays_while_a_job_needs_it() {
        let mut s = sup(4, 1, true);
        live(&mut s, 0, SlotState::Idle);
        s.slots[0].idle_since = Some(Instant::now() - Duration::from_secs(301));
        assert_eq!(wanted(&s), vec![0]);
    }

    #[test]
    fn failed_slots_are_skipped() {
        let mut s = sup(4, 1, true);
        s.slots[0].state = SlotState::Failed("boom".into());
        assert_eq!(wanted(&s), vec![1]);
    }

    #[test]
    fn always_on_keeps_every_instance() {
        assert_eq!(wanted(&sup(3, 0, false)), vec![0, 1, 2]);
    }

    #[test]
    fn stopped_pool_wants_nothing() {
        let mut s = sup(3, 5, true);
        s.running = false;
        live(&mut s, 0, busy());
        assert_eq!(wanted(&s), Vec::<usize>::new());
    }
}
