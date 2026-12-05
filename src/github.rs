//! Minimal GitHub REST client plus the poller that builds the popover's job lists.
//!
//! Every GET goes through an ETag cache: GitHub answers unchanged resources with
//! `304 Not Modified`, which does not count against the rate limit, so polling every
//! few seconds while the popover is open stays cheap.

use crate::util::{now, parse_iso, utc_date, local_midnight};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

const API: &str = "https://api.github.com";

pub struct Gh {
    agent: ureq::Agent,
    token: Mutex<Option<String>>,
    etags: Mutex<HashMap<String, (String, Value)>>,
}

impl Gh {
    pub fn new() -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(20)))
            .user_agent("runners-tray")
            .build()
            .into();
        Self { agent, token: Mutex::new(None), etags: Mutex::new(HashMap::new()) }
    }

    fn token(&self) -> Result<String, String> {
        let mut slot = self.token.lock().unwrap();
        if let Some(t) = slot.as_ref() {
            return Ok(t.clone());
        }
        let token = ["GH_TOKEN", "GITHUB_TOKEN"]
            .iter()
            .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
            .or_else(|| {
                let out = std::process::Command::new("gh").args(["auth", "token"]).output().ok()?;
                let t = String::from_utf8(out.stdout).ok()?.trim().to_string();
                (out.status.success() && !t.is_empty()).then_some(t)
            })
            .ok_or_else(|| "No GitHub token: run `gh auth login` or set GH_TOKEN".to_string())?;
        *slot = Some(token.clone());
        Ok(token)
    }

    fn forget_token(&self) {
        *self.token.lock().unwrap() = None;
    }

    fn error_message(status: u16, body: &Value) -> String {
        let msg = body.get("message").and_then(Value::as_str).unwrap_or("request failed");
        match status {
            401 => "GitHub rejected the token — run `gh auth login`".into(),
            403 if msg.contains("admin") || msg.contains("runners") => {
                "Token needs admin:org — run `gh auth refresh -s admin:org`".into()
            }
            _ => format!("GitHub {status}: {msg}"),
        }
    }

    /// GET with ETag revalidation. `path` is relative to the API root.
    pub fn get(&self, path: &str) -> Result<Value, String> {
        let token = self.token()?;
        let url = format!("{API}{path}");
        let cached_etag = self.etags.lock().unwrap().get(path).map(|(e, _)| e.clone());

        let mut req = self
            .agent
            .get(&url)
            .header("Authorization", &format!("Bearer {token}"))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(etag) = &cached_etag {
            req = req.header("If-None-Match", etag);
        }
        let mut resp = req.call().map_err(|e| format!("network: {e}"))?;
        let status = resp.status().as_u16();

        if status == 304 {
            if let Some((_, v)) = self.etags.lock().unwrap().get(path) {
                return Ok(v.clone());
            }
        }
        let etag = resp.headers().get("etag").and_then(|v| v.to_str().ok()).map(String::from);
        let body: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
        if !(200..300).contains(&status) {
            if status == 401 {
                self.forget_token();
            }
            return Err(Self::error_message(status, &body));
        }
        if let Some(etag) = etag {
            self.etags.lock().unwrap().insert(path.to_string(), (etag, body.clone()));
        }
        Ok(body)
    }

    pub fn post(&self, path: &str) -> Result<Value, String> {
        let token = self.token()?;
        let mut resp = self
            .agent
            .post(&format!("{API}{path}"))
            .header("Authorization", &format!("Bearer {token}"))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send_empty()
            .map_err(|e| format!("network: {e}"))?;
        let status = resp.status().as_u16();
        let body: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
        if !(200..300).contains(&status) {
            return Err(Self::error_message(status, &body));
        }
        Ok(body)
    }

    /// Short-lived token (1h) that `config.sh` uses to register a runner in the org.
    pub fn registration_token(&self, org: &str) -> Result<String, String> {
        let v = self.post(&format!("/orgs/{org}/actions/runners/registration-token"))?;
        v.get("token")
            .and_then(Value::as_str)
            .map(String::from)
            .ok_or_else(|| "registration token missing from response".into())
    }

    /// Latest runner release for this machine: (version without `v`, tarball URL).
    pub fn latest_runner(&self) -> Result<(String, String), String> {
        let v = self.get("/repos/actions/runner/releases/latest")?;
        let tag = v.get("tag_name").and_then(Value::as_str).ok_or("release without tag")?;
        let version = tag.trim_start_matches('v').to_string();
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            "arm" => "arm",
            _ => "x64",
        };
        let name = format!("actions-runner-linux-{arch}-{version}.tar.gz");
        let url = v
            .get("assets")
            .and_then(Value::as_array)
            .and_then(|a| a.iter().find(|x| x.get("name").and_then(Value::as_str) == Some(&name)))
            .and_then(|x| x.get("browser_download_url"))
            .and_then(Value::as_str)
            .ok_or_else(|| format!("asset {name} not found in release {tag}"))?;
        Ok((version, url.to_string()))
    }

    pub fn download(&self, url: &str, dest: &Path) -> Result<(), String> {
        let resp = self.agent.get(url).call().map_err(|e| format!("download: {e}"))?;
        if resp.status().as_u16() != 200 {
            return Err(format!("download failed: HTTP {}", resp.status().as_u16()));
        }
        let mut file = std::fs::File::create(dest).map_err(|e| e.to_string())?;
        let mut reader = resp.into_body().into_reader();
        std::io::copy(&mut reader, &mut file).map_err(|e| format!("download: {e}"))?;
        file.flush().map_err(|e| e.to_string())
    }
}

// ---------------------------------------------------------------------------
// Snapshot the UI renders

#[derive(Debug, Clone)]
pub struct Job {
    pub repo: String,
    pub workflow: String,
    pub name: String,
    pub branch: String,
    pub runner: Option<String>,
    /// When it started running, or when it was queued.
    pub since: i64,
    pub html_url: String,
    pub step: Option<String>,
    pub steps_done: usize,
    pub steps_total: usize,
}

#[derive(Debug, Clone)]
pub struct Finished {
    pub repo: String,
    pub workflow: String,
    pub name: String,
    pub success: bool,
    pub cancelled: bool,
    pub duration: i64,
    pub completed_at: i64,
    pub html_url: String,
}

#[derive(Debug, Clone, Default)]
pub struct GhSnapshot {
    pub running: Vec<Job>,
    pub queued: Vec<Job>,
    pub recent: Vec<Finished>,
    pub today_passed: u32,
    pub today_failed: u32,
    /// Queued jobs whose labels this pool's runners all carry.
    pub demand: u32,
    pub error: Option<String>,
    pub loaded: bool,
}

/// A workflow run that uses self-hosted runners, as shown in a notification.
#[derive(Debug, Clone)]
pub struct RunNote {
    pub repo: String,
    pub workflow: String,
    pub branch: String,
    pub html_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outcome {
    Success,
    Failure,
    Cancelled,
}

#[derive(Debug, Clone)]
pub enum RunEvent {
    /// First seen queued or in progress.
    Started(RunNote),
    /// Completed, with how long it took in seconds.
    Finished(RunNote, Outcome, Option<i64>),
}

// ---------------------------------------------------------------------------
// Poller

pub struct Poller {
    gh: std::sync::Arc<Gh>,
    org: String,
    /// Runner names of this pool start with `<prefix>-`.
    prefix: String,
    /// Labels of this pool's runners, lowercase (GitHub compares them case-insensitively).
    labels: Vec<String>,
    repos: Vec<String>,
    repos_at: i64,
    /// Jobs of completed runs never change, so they are fetched once.
    done_runs: HashMap<u64, Vec<Value>>,
    recent_at: i64,
    last: GhSnapshot,
    /// Active runs that use self-hosted runners, by run id.
    tracked: HashMap<u64, RunNote>,
    /// When `tracked` was last brought up to date; `None` until the first poll.
    tracked_at: Option<i64>,
    events: Vec<RunEvent>,
}

/// After a gap this long without polling, the runs that disappeared meanwhile are old
/// news: the next poll takes a new baseline instead of announcing them.
const TRACK_GAP: i64 = 120;

const REPOS_EVERY: i64 = 600;
const RECENT_EVERY: i64 = 30;
const RECENT_SHOWN: usize = 3;
const RECENT_RUNS_SCANNED: usize = 12;

/// Runs `f` on every item concurrently (one short-lived thread each; the inputs here
/// are a handful of repos or runs) and keeps the input order.
fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = items.iter().map(|item| scope.spawn(|| f(item))).collect();
        handles.into_iter().map(|h| h.join().expect("github worker panicked")).collect()
    })
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn ts(v: &Value, k: &str) -> Option<i64> {
    v.get(k).and_then(Value::as_str).and_then(parse_iso)
}

impl Poller {
    pub fn new(gh: std::sync::Arc<Gh>, org: String, prefix: String, extra_labels: &[String]) -> Self {
        let labels = ["self-hosted", "linux", "x64"]
            .into_iter()
            .map(String::from)
            .chain(extra_labels.iter().map(|l| l.to_lowercase()))
            .collect();
        Self {
            gh,
            org,
            prefix: format!("{prefix}-"),
            labels,
            repos: Vec::new(),
            repos_at: 0,
            done_runs: HashMap::new(),
            recent_at: 0,
            last: GhSnapshot::default(),
            tracked: HashMap::new(),
            tracked_at: None,
            events: Vec::new(),
        }
    }

    /// Running and queued jobs only: what the on-demand pool needs while the popover is
    /// closed. Returns `None` when the poll failed.
    pub fn poll_active(&mut self) -> Option<GhSnapshot> {
        let t = now();
        let result = (|| {
            if self.repos.is_empty() || t - self.repos_at > REPOS_EVERY {
                self.refresh_repos()?;
                self.repos_at = t;
            }
            self.refresh_active()
        })();
        match result {
            Ok(()) => {
                self.last.error = None;
                Some(self.last.clone())
            }
            Err(e) => {
                self.last.error = Some(e);
                None
            }
        }
    }

    /// Polls GitHub, handing a snapshot to `emit` after the running/queued jobs and
    /// again after the slower recent-jobs pass.
    pub fn poll(&mut self, force: bool, mut emit: impl FnMut(GhSnapshot)) {
        let t = now();
        let active = (|| {
            if force || self.repos.is_empty() || t - self.repos_at > REPOS_EVERY {
                self.refresh_repos()?;
                self.repos_at = t;
            }
            self.refresh_active()
        })();
        if let Err(e) = active {
            self.last.error = Some(e);
            emit(self.last.clone());
            return;
        }
        self.last.error = None;
        let recent_due = force || t - self.recent_at > RECENT_EVERY;
        if recent_due && !self.last.loaded {
            emit(self.last.clone());
        }
        if recent_due {
            match self.refresh_recent() {
                Ok(()) => {
                    self.recent_at = t;
                    self.last.loaded = true;
                }
                Err(e) => self.last.error = Some(e),
            }
        }
        emit(self.last.clone());
    }

    fn refresh_repos(&mut self) -> Result<(), String> {
        let v = self.gh.get(&format!("/orgs/{}/repos?per_page=100&type=all", self.org))?;
        self.repos = v
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|r| !r.get("archived").and_then(Value::as_bool).unwrap_or(false))
                    .map(|r| s(r, "name"))
                    .collect()
            })
            .unwrap_or_default();
        Ok(())
    }

    fn runs(&self, repo: &str, query: &str) -> Result<Vec<Value>, String> {
        let v = self.gh.get(&format!("/repos/{}/{repo}/actions/runs?{query}", self.org))?;
        Ok(v.get("workflow_runs").and_then(Value::as_array).cloned().unwrap_or_default())
    }

    fn jobs(&self, repo: &str, run_id: u64) -> Result<Vec<Value>, String> {
        let v = self
            .gh
            .get(&format!("/repos/{}/{repo}/actions/runs/{run_id}/jobs?per_page=100", self.org))?;
        Ok(v.get("jobs").and_then(Value::as_array).cloned().unwrap_or_default())
    }

    fn ours(&self, job: &Value) -> bool {
        job.get("runner_name").and_then(Value::as_str).is_some_and(|n| n.starts_with(&self.prefix))
    }

    /// Run events found since the last call.
    pub fn take_events(&mut self) -> Vec<RunEvent> {
        std::mem::take(&mut self.events)
    }

    /// Compares the active self-hosted runs with the previous poll's: new ones started,
    /// missing ones finished (their conclusion needs one more request).
    fn track_runs(&mut self, present: HashMap<u64, RunNote>) {
        let t = now();
        let fresh = self.tracked_at.is_some_and(|at| t - at <= TRACK_GAP);
        self.tracked_at = Some(t);
        if !fresh {
            self.tracked = present;
            return;
        }

        for (id, note) in &present {
            if !self.tracked.contains_key(id) {
                self.events.push(RunEvent::Started(note.clone()));
            }
        }
        let gone: Vec<u64> = self.tracked.keys().filter(|id| !present.contains_key(id)).copied().collect();
        for id in gone {
            let note = &self.tracked[&id];
            let Ok(run) = self.gh.get(&format!("/repos/{}/{}/actions/runs/{id}", self.org, note.repo)) else {
                continue; // Try again next poll.
            };
            if s(&run, "status") != "completed" {
                continue; // Between states (e.g. waiting); keep watching it.
            }
            let outcome = match s(&run, "conclusion").as_str() {
                "success" => Outcome::Success,
                "cancelled" | "skipped" => Outcome::Cancelled,
                _ => Outcome::Failure,
            };
            let took = ts(&run, "run_started_at").zip(ts(&run, "updated_at")).map(|(a, b)| b - a);
            let note = self.tracked.remove(&id).expect("tracked run");
            self.events.push(RunEvent::Finished(note, outcome, took));
        }
        for (id, note) in present {
            self.tracked.entry(id).or_insert(note);
        }
    }

    /// A runner takes a job only if it carries every label the job asks for.
    fn can_take(&self, job: &Value) -> bool {
        job.get("labels").and_then(Value::as_array).is_some_and(|l| {
            !l.is_empty() && l.iter().filter_map(Value::as_str).all(|x| self.labels.contains(&x.to_lowercase()))
        })
    }

    fn refresh_active(&mut self) -> Result<(), String> {
        let mut running = Vec::new();
        let mut queued = Vec::new();
        let mut demand = 0;
        let mut present = HashMap::new();
        let mut seen = HashSet::new();

        let lists: Vec<(&String, &str)> = self
            .repos
            .iter()
            .flat_map(|r| ["in_progress", "queued"].map(|st| (r, st)))
            .collect();
        let mut active: Vec<(String, Value)> = Vec::new();
        for (i, result) in par_map(&lists, |(repo, st)| self.runs(repo, &format!("status={st}&per_page=30")))
            .into_iter()
            .enumerate()
        {
            let repo = lists[i].0;
            for run in result? {
                if run.get("id").and_then(Value::as_u64).is_some_and(|id| seen.insert(id)) {
                    active.push((repo.clone(), run));
                }
            }
        }

        let all_jobs = par_map(&active, |(repo, run)| {
            self.jobs(repo, run.get("id").and_then(Value::as_u64).unwrap_or_default())
        });
        for ((repo, run), jobs) in active.iter().zip(all_jobs) {
            let workflow = s(run, "name");
            let jobs = jobs?;
            let uses_pool = jobs.iter().any(|j| self.ours(j) || self.can_take(j));
            if let (true, Some(id)) = (uses_pool, run.get("id").and_then(Value::as_u64)) {
                present.insert(
                    id,
                    RunNote {
                        repo: repo.clone(),
                        workflow: workflow.clone(),
                        branch: s(run, "head_branch"),
                        html_url: s(run, "html_url"),
                    },
                );
            }
            for job in jobs {
                let st = s(&job, "status");
                let self_hosted = job
                    .get("labels")
                    .and_then(Value::as_array)
                    .is_some_and(|l| l.iter().any(|x| x.as_str() == Some("self-hosted")));
                if st == "in_progress" && self.ours(&job) {
                    running.push(self.to_job(repo, &workflow, &job));
                } else if (st == "queued" || st == "waiting") && self_hosted {
                    // "waiting" jobs wait for an environment approval, not for a runner.
                    if st == "queued" && self.can_take(&job) {
                        demand += 1;
                    }
                    queued.push(self.to_job(repo, &workflow, &job));
                }
            }
        }
        running.sort_by_key(|j| j.runner.clone());
        queued.sort_by_key(|j| j.since);
        self.last.running = running;
        self.last.queued = queued;
        self.last.demand = demand;
        self.track_runs(present);
        Ok(())
    }

    fn to_job(&self, repo: &str, workflow: &str, job: &Value) -> Job {
        let steps = job.get("steps").and_then(Value::as_array).cloned().unwrap_or_default();
        let steps_done = steps.iter().filter(|st| s(st, "status") == "completed").count();
        let step = steps.iter().find(|st| s(st, "status") == "in_progress").map(|st| s(st, "name"));
        let workflow = job
            .get("workflow_name")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| workflow.to_string());
        Job {
            repo: repo.to_string(),
            workflow,
            name: s(job, "name"),
            branch: s(job, "head_branch"),
            runner: job.get("runner_name").and_then(Value::as_str).map(String::from),
            since: ts(job, "started_at")
                .filter(|_| s(job, "status") == "in_progress")
                .or_else(|| ts(job, "created_at"))
                .unwrap_or_else(now),
            html_url: s(job, "html_url"),
            step,
            steps_done,
            steps_total: steps.len(),
        }
    }

    fn refresh_recent(&mut self) -> Result<(), String> {
        // Yesterday onwards, so the list is not empty right after midnight.
        let since = utc_date(now() - 86_400);
        let midnight = local_midnight(now());
        let query = format!("status=completed&per_page=100&created=%3E%3D{since}");
        let mut runs: Vec<(String, Value)> = Vec::new();
        for (repo, result) in self.repos.iter().zip(par_map(&self.repos, |repo| self.runs(repo, &query))) {
            runs.extend(result?.into_iter().map(|r| (repo.clone(), r)));
        }

        // Today's tally comes from the run list itself: fetching every run's jobs would
        // cost one request per run (dozens on a busy day).
        let today = runs.iter().filter(|(_, r)| ts(r, "updated_at").is_some_and(|t| t >= midnight));
        let (mut passed, mut failed) = (0, 0);
        for (_, r) in today {
            match s(r, "conclusion").as_str() {
                "success" => passed += 1,
                "failure" | "timed_out" | "startup_failure" => failed += 1,
                _ => {}
            }
        }
        self.last.today_passed = passed;
        self.last.today_failed = failed;

        // Jobs only for the newest runs, enough to fill the list.
        runs.sort_by_key(|(_, r)| std::cmp::Reverse(ts(r, "updated_at").unwrap_or(0)));
        runs.truncate(RECENT_RUNS_SCANNED);
        let id_of = |run: &Value| run.get("id").and_then(Value::as_u64).unwrap_or_default();
        let missing: Vec<&(String, Value)> =
            runs.iter().filter(|(_, run)| !self.done_runs.contains_key(&id_of(run))).collect();
        let fetched = par_map(&missing, |(repo, run)| self.jobs(repo, id_of(run)));
        for ((_, run), jobs) in missing.iter().zip(fetched) {
            self.done_runs.insert(id_of(run), jobs?);
        }

        let mut finished = Vec::new();
        let mut kept = HashSet::new();
        for (repo, run) in &runs {
            let run_id = id_of(run);
            kept.insert(run_id);
            let workflow = s(run, "name");
            for job in &self.done_runs[&run_id] {
                if !self.ours(job) {
                    continue;
                }
                let (Some(start), Some(end)) = (ts(job, "started_at"), ts(job, "completed_at")) else {
                    continue;
                };
                let conclusion = s(job, "conclusion");
                finished.push(Finished {
                    repo: repo.clone(),
                    workflow: job
                        .get("workflow_name")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .unwrap_or_else(|| workflow.clone()),
                    name: s(job, "name"),
                    success: conclusion == "success" || conclusion == "skipped",
                    cancelled: conclusion == "cancelled",
                    duration: end - start,
                    completed_at: end,
                    html_url: s(job, "html_url"),
                });
            }
        }
        self.done_runs.retain(|id, _| kept.contains(id));
        finished.sort_by_key(|f| std::cmp::Reverse(f.completed_at));
        finished.truncate(RECENT_SHOWN);
        self.last.recent = finished;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn poller() -> Poller {
        Poller::new(std::sync::Arc::new(Gh::new()), "org".into(), "host".into(), &[])
    }

    fn runs(ids: &[u64]) -> HashMap<u64, RunNote> {
        ids.iter()
            .map(|&id| {
                let note = RunNote {
                    repo: "elo".into(),
                    workflow: format!("run {id}"),
                    branch: "main".into(),
                    html_url: String::new(),
                };
                (id, note)
            })
            .collect()
    }

    fn started(p: &mut Poller) -> Vec<String> {
        let mut names: Vec<String> = p
            .take_events()
            .into_iter()
            .filter_map(|e| match e {
                RunEvent::Started(n) => Some(n.workflow),
                RunEvent::Finished(..) => None,
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn runs_already_active_at_launch_are_not_announced() {
        let mut p = poller();
        p.track_runs(runs(&[1, 2]));
        assert!(p.take_events().is_empty());
    }

    #[test]
    fn a_new_run_is_announced_once() {
        let mut p = poller();
        p.track_runs(runs(&[1]));
        p.track_runs(runs(&[1, 2]));
        assert_eq!(started(&mut p), vec!["run 2"]);
        p.track_runs(runs(&[1, 2]));
        assert!(p.take_events().is_empty());
    }

    #[test]
    fn after_a_polling_gap_the_baseline_is_taken_again() {
        let mut p = poller();
        p.track_runs(runs(&[1]));
        p.tracked_at = Some(now() - TRACK_GAP - 1);
        // Run 1 vanished during the gap: no lookup, no stale "finished" toast.
        p.track_runs(runs(&[3]));
        assert!(p.take_events().is_empty());
        assert_eq!(p.tracked.keys().copied().collect::<Vec<_>>(), vec![3]);
    }

    #[test]
    fn jobs_need_every_label_and_at_least_one() {
        let p = poller();
        let job = |labels: &[&str]| serde_json::json!({ "labels": labels });
        assert!(p.can_take(&job(&["self-hosted", "Linux"])));
        assert!(!p.can_take(&job(&["self-hosted", "Windows"])));
        assert!(!p.can_take(&job(&["ubuntu-latest"])));
        assert!(!p.can_take(&job(&[])));
    }
}
