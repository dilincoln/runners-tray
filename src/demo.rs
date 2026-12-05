//! `RT_DEMO=1`: the prototype's sample data, to compare the popover against
//! `prototype.plm` without real runners or jobs. The pool and GitHub are not touched.

use crate::github::{Finished, GhSnapshot, Job, Outcome, RunEvent, RunNote};
use crate::pool::{PoolSnapshot, SlotState, SlotView};
use crate::sys::SysStats;
use crate::util::now;

pub fn enabled() -> bool {
    std::env::var_os("RT_DEMO").is_some()
}

pub fn sys() -> SysStats {
    SysStats { cpu_percent: 62.0, mem_used_gb: 9.1, mem_total_gb: 32.0 }
}

pub fn pool() -> PoolSnapshot {
    let t = now();
    let busy = |index| SlotView {
        index,
        state: SlotState::Busy { job: "test".into(), since: t },
        retiring: false,
    };
    PoolSnapshot {
        running: true,
        on_demand: false,
        target: 6,
        slots: vec![
            busy(1),
            busy(2),
            busy(3),
            busy(4),
            busy(5),
            SlotView { index: 6, state: SlotState::Starting, retiring: false },
        ],
        changed_at: t - (2 * 3600 + 14 * 60),
        jobs_today: 47,
        version: Some("2.321.0".into()),
        note: None,
        error: None,
    }
}

/// One toast of each kind, oldest first.
pub fn run_events() -> Vec<RunEvent> {
    let note = |repo: &str, workflow: &str, branch: &str| RunNote {
        repo: repo.into(),
        workflow: workflow.into(),
        branch: branch.into(),
        html_url: "https://github.com".into(),
    };
    vec![
        RunEvent::Finished(note("mtech", "CI", "feat/billing-export"), Outcome::Success, Some(362)),
        RunEvent::Finished(note("elo", "Rust", "fix/session-timeout"), Outcome::Failure, Some(147)),
        RunEvent::Started(note("elo", "CI", "main")),
    ]
}

pub fn gh() -> GhSnapshot {
    let t = now();
    let job = |repo: &str, workflow: &str, name: &str, branch: &str, runner: u32, ago: i64, step: &str, done, total| Job {
        repo: repo.into(),
        workflow: workflow.into(),
        name: name.into(),
        branch: branch.into(),
        runner: Some(format!("demo-{runner}")),
        since: t - ago,
        html_url: "https://github.com".into(),
        step: Some(step.into()),
        steps_done: done,
        steps_total: total,
    };
    let finished = |repo: &str, workflow: &str, name: &str, success, duration, ago| Finished {
        repo: repo.into(),
        workflow: workflow.into(),
        name: name.into(),
        success,
        cancelled: false,
        duration,
        completed_at: t - ago,
        html_url: "https://github.com".into(),
    };
    GhSnapshot {
        running: vec![
            job("mtech", "CI", "test (node 20)", "feat/billing-export", 1, 252, "Run tests", 5, 9),
            job("elo", "CI", "build", "main", 2, 107, "Install dependencies", 3, 7),
            job("mtech", "Preview", "deploy", "pr-482", 3, 38, "Checkout", 2, 6),
            job("mtech", "CI", "e2e (chromium)", "feat/billing-export", 4, 21, "Set up job", 1, 8),
            job("elo", "CI", "typecheck", "fix/session-timeout", 5, 9, "Set up job", 1, 10),
        ],
        queued: vec![Job {
            runner: None,
            steps_done: 0,
            steps_total: 0,
            step: None,
            ..job("elo", "CI", "lint", "fix/session-timeout", 0, 22, "", 0, 0)
        }],
        recent: vec![
            finished("mtech", "CI", "test", true, 362, 12 * 60),
            finished("elo", "CI", "e2e", false, 220, 38 * 60),
            finished("mtech", "Release", "publish", true, 135, 3600),
        ],
        today_passed: 44,
        today_failed: 3,
        demand: 1,
        error: None,
        loaded: true,
    }
}
