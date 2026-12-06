use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub struct Metrics {
    pub ide_pss: u64,
    pub ide_rss: u64,
    pub external_pss: u64,
    pub external_rss: u64,
    pub processes: usize,
    pub agents: Vec<(String, u32, u64, u64)>,
    pub cpu_seconds: f64,
}

#[cfg(target_os = "linux")]
pub fn sample(agents: Vec<(String, u32)>) -> Metrics {
    let pid = std::process::id();
    let mut sys = scan_proc();
    let Some((_, ticks)) = sys.get(&pid) else {
        return Metrics::default();
    };
    // Linux USER_HZ is reported by sysconf, which may differ across architectures.
    let clock_hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    let mut result = Metrics {
        cpu_seconds: *ticks as f64 / clock_hz,
        ..Default::default()
    };
    let (pss, rss) = memory(pid);
    result.ide_pss = pss;
    result.ide_rss = rss;
    let mut seen = HashSet::from([pid]);
    sys.remove(&pid);
    for (label, root) in agents {
        let (mut pss, mut rss) = memory(root);
        for child in descendants(&sys, root) {
            let (child_pss, child_rss) = memory(child);
            pss += child_pss;
            rss += child_rss;
        }
        result.agents.push((label, root, pss, rss));
    }
    for child in descendants(&sys, pid) {
        if seen.insert(child) {
            let (pss, rss) = memory(child);
            result.external_pss += pss;
            result.external_rss += rss;
            result.processes += 1;
        }
    }
    result
}

#[cfg(not(target_os = "linux"))]
pub fn sample(_: Vec<(String, u32)>) -> Metrics {
    Metrics::default()
}

#[cfg(target_os = "linux")]
fn scan_proc() -> HashMap<u32, (u32, u64)> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return HashMap::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            let (_, after_name) = stat.rsplit_once(')')?;
            let fields: Vec<_> = after_name.split_whitespace().take(13).collect();
            let parent = fields.get(1)?.parse().ok()?;
            let user: u64 = fields.get(11)?.parse().ok()?;
            let system: u64 = fields.get(12)?.parse().ok()?;
            Some((pid, (parent, user + system)))
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn descendants(procs: &HashMap<u32, (u32, u64)>, parent: u32) -> HashSet<u32> {
    let mut out = HashSet::new();
    let mut todo = vec![parent];
    while let Some(parent) = todo.pop() {
        for (&pid, &(owner, _)) in procs {
            if owner == parent && out.insert(pid) {
                todo.push(pid);
            }
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn memory(pid: u32) -> (u64, u64) {
    let text = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).unwrap_or_default();
    let value = |key| {
        text.lines()
            .find_map(|line| {
                line.strip_prefix(key)
                    .and_then(|value| value.split_whitespace().next()?.parse::<u64>().ok())
            })
            .unwrap_or(0)
    };
    (value("Pss:"), value("Rss:"))
}
