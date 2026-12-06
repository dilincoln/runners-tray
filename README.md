# runners-tray

**A Linux tray app that runs a pool of GitHub Actions self-hosted runners for a whole
organization.**

Register runners once at the org level and every repository in the org shares the pool,
so you don't keep one runner per repo. From the tray you start and stop the pool, choose
how many jobs run in parallel, and see which jobs are running right now.

<p align="center">
  <img src="docs/screenshot.png" width="400" alt="The runners-tray popover: pool status, instance grid, running jobs, queue and recent results">
</p>

## Features

- **One pool for the whole org.** Instances register as `<hostname>-N` in your
  organization, and any workflow with `runs-on: self-hosted` can use them.
- **On demand by default.** The pool waits in standby with no runner process alive and
  starts instances only when GitHub has a job queued for them. Instances stop again after
  5 idle minutes. An idle runner takes about 115 MB of RAM, so 8 of them waiting around
  cost close to 1 GB.
- **Start / stop** the pool from the popover or the tray menu.
- **Parallel instances (1–8)**, the most that can run at once, set with a stepper. Shrinking the pool waits
  for a busy instance's job to finish before stopping it.
- **What's running:** for each job, the repo, workflow, branch, current step, progress and
  elapsed time. You also get queued jobs that are waiting for a runner, and recent results
  with today's pass/fail count.
- **Toasts** in the screen corner when a workflow run that uses the pool starts, passes
  or fails. Click one to open the run on GitHub. The bell in the header mutes them.
- **Runners outlive the app.** If the app crashes or restarts, it adopts the runners that
  are still running instead of starting duplicates, so a restart never cancels a job.
- **Lightweight.**
  - Idle, it uses about 28 MB and close to 0% CPU.
  - Instance state comes from the runners' own logs, which costs no API calls.
  - GitHub is polled only while the popover is open, using ETags so that unchanged
    answers don't count against the rate limit.
  - Instances are hardlinked copies of one runner package, so N instances take almost no
    extra disk.

Built in Rust with [GPUI Kit](https://gpui-kit.com/). The UI follows the Plume prototype
in [`prototype.plm`](prototype.plm).

## Requirements

- Linux with a StatusNotifierItem tray (KDE Plasma works out of the box). On Wayland the
  popover is a layer-shell surface anchored to a screen corner; X11 falls back to a
  regular popup.
- [`gh`](https://cli.github.com/) logged in with the `admin:org` scope, which is needed to
  register runners in the org:

  ```sh
  gh auth refresh -h github.com -s admin:org
  ```

  A `GH_TOKEN` or `GITHUB_TOKEN` environment variable takes precedence over `gh`.
- Rust 1.100 or newer to build. `rust-toolchain.toml` pins the version, so `rustup` picks
  it up automatically.

## Install

```sh
git clone https://github.com/dilincoln/runners-tray
cd runners-tray
./install.sh
```

`install.sh` does three things:

- builds the release binary;
- copies it to `~/.local/bin`;
- registers it to start with your desktop session.

Then point a workflow at the pool:

```yaml
jobs:
  test:
    runs-on: self-hosted
```

## How it works

| | |
| --- | --- |
| **Package** | The first start downloads the latest [`actions/runner`](https://github.com/actions/runner) release to `~/.local/share/runners-tray/pkg/<version>/`. |
| **Instances** | Each instance is a hardlinked copy in `instances/runner-N/`. It is registered once with `config.sh`, then started with `run.sh` in its own process group. |
| **Cargo** | Each instance's jobs get their own `CARGO_HOME`, `~/.cache/runners-tray/cargo/runner-N/`. With one shared `~/.cargo`, a job's `rust-cache` save prunes crate sources that another instance, or your own build, is compiling from. |
| **On demand** | Instances stay registered while stopped, so GitHub keeps a queued job waiting for them. An enabled pool checks the queue every 10s, even with the popover closed. A job counts only if its status is `queued` and our runners carry every label it asks for. The pool then starts one instance per queued job, up to the limit, and stops instances that have been idle for `idle_minutes`. A job waits roughly 10–30s for its runner to start. |
| **Re-registration** | GitHub deletes runners that have not connected for 14 days, which can happen to standby instances. When a runner reports this, the app registers it again. |
| **Toasts** | A run counts when one of its jobs runs on, or can run on, this pool. While the pool is enabled, the app checks GitHub every 10s for runs that appear or disappear. A run that disappears costs one request to read its conclusion. Runs already active when the app starts, or that happen during a gap in polling, are not announced. Toasts stay 5s, then slide out to the right. They pause on hover and wait while the popover is open. |
| **State** | Starting, idle and busy are read from each runner's log in `~/.local/share/runners-tray/logs/`. |
| **Stop / Quit** | Every instance gets SIGINT, so jobs end as cancelled instead of hanging. Anything still alive after 15s gets SIGKILL. |
| **Crashes** | A runner that exits unexpectedly is restarted with exponential backoff. |
| **Restarts** | Running instances are tracked in `instances/runner-N/.tray.pid` and adopted by the next launch. Unknown runner processes in those directories are stopped. |

## Configuration

The config lives in `~/.config/runners-tray/config.toml`, and the gear button opens it.
The app reads it at startup, so restart the app after editing it.

| Key | Default | Description |
| --- | --- | --- |
| `org` | `Mutual-Tecnologia` | Organization the runners register to |
| `instances` | `4` | Most instances running at once |
| `name_prefix` | hostname | Runners are named `<prefix>-N` |
| `labels` | `[]` | Extra labels, besides `self-hosted,linux,x64` |
| `on_demand` | `true` | Start instances only for queued jobs; `false` keeps every instance online |
| `idle_minutes` | `5` | How long an on-demand instance waits for another job before stopping |
| `notifications` | `true` | Toasts for runs that start and finish; the bell toggles it |
| `restore_on_launch` | `true` | Start the pool on launch if it was running at exit |
| `anchor` | `bottom-right` | Popover corner: `{top,bottom}-{left,right}` |
| `output` | `""` | Monitor connector (e.g. `DP-3`); empty means KDE's primary monitor |
| `margin` | `8` | Distance to the screen edges, in pixels |
| `poll_seconds` | `5` | GitHub polling interval while the popover is open |
| `font_ui` / `font_mono` | `Geist` / `Geist Mono` | Both are bundled in the binary |

## Development

```sh
cargo run                    # debug build
RT_DEMO=1 cargo run          # the prototype's sample data; the pool and GitHub are not touched
```

| Variable | Effect |
| --- | --- |
| `RT_DEMO=1` | Shows sample data and sample toasts, for UI work and screenshots |
| `RT_DEBUG=1` | Logs every GitHub poll (duration, counts, errors) |
| `RT_KEEP_OPEN=1` | Keeps the popover open when it loses focus |

## Credits

- [Geist](https://github.com/vercel/geist-font) fonts by Vercel, under the SIL Open Font
  License ([`assets/fonts/OFL.txt`](assets/fonts/OFL.txt)).
- [Lucide](https://lucide.dev/) icons, under the ISC license.
