//! CPU and memory usage straight from /proc: no sysinfo crate, no extra thread.

#[derive(Debug, Clone, Copy, Default)]
pub struct SysStats {
    pub cpu_percent: f32,
    pub mem_used_gb: f32,
    pub mem_total_gb: f32,
}

#[derive(Default)]
pub struct SysSampler {
    last: Option<(u64, u64)>, // (busy, total) jiffies
}

impl SysSampler {
    /// CPU usage is measured between two calls, so the first sample reads 0%.
    pub fn sample(&mut self) -> SysStats {
        let mut stats = SysStats::default();

        if let Some((busy, total)) = read_cpu() {
            if let Some((b0, t0)) = self.last {
                let dt = total.saturating_sub(t0);
                if dt > 0 {
                    stats.cpu_percent = busy.saturating_sub(b0) as f32 * 100.0 / dt as f32;
                }
            }
            self.last = Some((busy, total));
        }

        if let Some((total_kb, avail_kb)) = read_mem() {
            const KB_PER_GB: f32 = 1024.0 * 1024.0;
            stats.mem_total_gb = total_kb as f32 / KB_PER_GB;
            stats.mem_used_gb = total_kb.saturating_sub(avail_kb) as f32 / KB_PER_GB;
        }
        stats
    }
}

fn read_cpu() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    let line = text.lines().next()?;
    let v: Vec<u64> = line.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    if v.len() < 5 {
        return None;
    }
    let total: u64 = v.iter().take(8).sum();
    let idle = v[3] + v[4]; // idle + iowait
    Some((total - idle, total))
}

fn read_mem() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let field = |name: &str| {
        text.lines()
            .find(|l| l.starts_with(name))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<u64>().ok())
    };
    Some((field("MemTotal:")?, field("MemAvailable:")?))
}
