//! Machine context recorded with every run, so a noisy run shows as noisy.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::process::Command;

pub const RESOURCE_CHECK: &str = ".claude/skills/resource-check/check.sh";
pub const MIN_FREE_GB: u64 = 20;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Machine {
    pub at: String,
    pub host: String,
    pub kernel: String,
    pub cpu_model: String,
    pub cpus: usize,
    pub mem_total_gib: f64,
    pub mem_available_gib: f64,
    pub swap_used_gib: f64,
    pub load: [f64; 3],
    /// `<resource> <some|full>` -> avg10 and avg60, from /proc/pressure.
    pub psi: BTreeMap<String, [f64; 2]>,
    pub disk_free_gb: u64,
    pub running_containers: u64,
    pub verdict: String,
    pub verdict_reasons: String,
}

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn meminfo_kib(text: &str, key: &str) -> f64 {
    text.lines()
        .find(|l| l.starts_with(key))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.0)
}

pub fn disk_free_gb() -> u64 {
    let out = Command::new("df").args(["-BG", "--output=avail", "/"]).output();
    out.ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.lines().last().map(|l| l.trim().trim_end_matches('G').to_string()))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

/// Runs the workspace resource check: (verdict, reasons). UNKNOWN when the script is missing.
pub fn resource_check() -> (String, String) {
    let script = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(RESOURCE_CHECK);
    if !script.exists() {
        return ("UNKNOWN".into(), format!("{} not found", script.display()));
    }
    let out = match Command::new(&script).output() {
        Ok(o) => String::from_utf8_lossy(&o.stdout).to_string(),
        Err(e) => return ("UNKNOWN".into(), e.to_string()),
    };
    let verdict = out
        .lines()
        .find_map(|l| l.strip_prefix("VERDICT: "))
        .map(|v| v.split_whitespace().next().unwrap_or("UNKNOWN").to_string())
        .unwrap_or_else(|| "UNKNOWN".into());
    let reasons = out.lines().find_map(|l| l.trim().strip_prefix("reasons: ")).unwrap_or("");
    (verdict, plain_dashes(reasons))
}

const BUILD_RE: &[&str] = &["rustc", "rust-lld", "ld.lld", "lld", "cargo", "cc1", "cc1plus", "collect2", "clang", "cc", "ninja", "webpack", "tsc", "vite", "esbuild"];

/// Heavy build processes on the box that are not this bench's own (its process tree or the
/// containers of its compose project) and that use CPU: an idle esbuild service of a dev server
/// is no build.
fn foreign_builds(project: &str) -> u32 {
    let own_ids: Vec<String> = Command::new("docker")
        .args(["ps", "-aq", "--no-trunc", "--filter", &format!("label=com.docker.compose.project={project}")])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().map(str::to_string).collect())
        .unwrap_or_default();
    let me = std::process::id();
    let mut candidates = Vec::new();
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let comm = read(&format!("/proc/{pid}/comm"));
        let comm = comm.trim();
        let heavy = BUILD_RE.contains(&comm) || comm.starts_with("clang") || comm.contains("rustc") || comm.contains("cargo");
        if !heavy {
            continue;
        }
        let cg = read(&format!("/proc/{pid}/cgroup"));
        if own_ids.iter().any(|id| cg.contains(id.as_str())) || descends_from(pid, me) {
            continue;
        }
        candidates.push((pid, cpu_ticks(pid)));
    }
    if candidates.is_empty() {
        return 0;
    }
    std::thread::sleep(std::time::Duration::from_secs(2));
    // 2 s at 100 ticks/s: more than 20 ticks is over 10% of one core.
    candidates.iter().filter(|(pid, t0)| matches!((t0, cpu_ticks(*pid)), (Some(a), Some(b)) if b.saturating_sub(*a) > 20)).count() as u32
}

fn cpu_ticks(pid: u32) -> Option<u64> {
    let stat = read(&format!("/proc/{pid}/stat"));
    let after = stat.rsplit_once(')')?.1;
    let f: Vec<&str> = after.split_whitespace().collect();
    Some(f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?)
}

fn descends_from(mut pid: u32, ancestor: u32) -> bool {
    for _ in 0..64 {
        if pid == ancestor {
            return true;
        }
        let stat = read(&format!("/proc/{pid}/stat"));
        let Some(after) = stat.rsplit_once(')').map(|x| x.1) else { return false };
        match after.split_whitespace().nth(1).and_then(|p| p.parse::<u32>().ok()) {
            Some(pp) if pp > 1 => pid = pp,
            _ => return false,
        }
    }
    false
}

/// The verdict for a timed phase: the resource check, with this bench's own builds and
/// containers left out of its build count.
pub fn gate_verdict(project: &str) -> (String, String) {
    let (verdict, reasons) = resource_check();
    if verdict != "THROTTLE" && verdict != "WAIT" {
        return (verdict, reasons);
    }
    let mut kept: Vec<String> = Vec::new();
    for r in reasons.split(';').map(str::trim).filter(|r| !r.is_empty()) {
        if r.contains("heavy build proc") {
            let n = foreign_builds(project);
            if n > 0 {
                kept.push(format!("{n} heavy build proc(s) of others running"));
            }
        } else {
            kept.push(r.to_string());
        }
    }
    if kept.is_empty() {
        return ("GO".into(), "own build processes only".into());
    }
    let wait = kept.iter().any(|r| r.contains("stalling") || r.contains("> 2"));
    (if wait { "WAIT" } else { "THROTTLE" }.into(), kept.join("; "))
}

pub fn snapshot() -> Machine {
    let mem = read("/proc/meminfo");
    let gib = |k: f64| (k / 1048576.0 * 10.0).round() / 10.0;
    let loadavg = read("/proc/loadavg");
    let l: Vec<f64> = loadavg.split_whitespace().take(3).filter_map(|v| v.parse().ok()).collect();
    let mut psi = BTreeMap::new();
    for res in ["cpu", "io", "memory"] {
        for line in read(&format!("/proc/pressure/{res}")).lines() {
            let mut parts = line.split_whitespace();
            let kind = parts.next().unwrap_or("");
            let mut vals = [0.0, 0.0];
            for p in parts {
                if let Some(v) = p.strip_prefix("avg10=") {
                    vals[0] = v.parse().unwrap_or(0.0);
                }
                if let Some(v) = p.strip_prefix("avg60=") {
                    vals[1] = v.parse().unwrap_or(0.0);
                }
            }
            psi.insert(format!("{res} {kind}"), vals);
        }
    }
    let containers = Command::new("docker")
        .args(["ps", "-q"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().count() as u64)
        .unwrap_or(0);
    let (verdict, reasons) = resource_check();
    Machine {
        at: chrono::Local::now().to_rfc3339(),
        host: read("/proc/sys/kernel/hostname").trim().to_string(),
        kernel: read("/proc/sys/kernel/osrelease").trim().to_string(),
        cpu_model: read("/proc/cpuinfo").lines().find_map(|l| l.strip_prefix("model name").map(|r| r.trim_start_matches([' ', '\t', ':']).to_string())).unwrap_or_default(),
        cpus: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
        mem_total_gib: gib(meminfo_kib(&mem, "MemTotal:")),
        mem_available_gib: gib(meminfo_kib(&mem, "MemAvailable:")),
        swap_used_gib: gib(meminfo_kib(&mem, "SwapTotal:") - meminfo_kib(&mem, "SwapFree:")),
        load: [l.first().copied().unwrap_or(0.0), l.get(1).copied().unwrap_or(0.0), l.get(2).copied().unwrap_or(0.0)],
        psi,
        disk_free_gb: disk_free_gb(),
        running_containers: containers,
        verdict,
        verdict_reasons: reasons,
    }
}

/// Em and en dashes in tool output become a spaced hyphen.
pub fn plain_dashes(s: &str) -> String {
    s.replace(" \u{2014} ", " - ").replace(" \u{2013} ", " - ").replace(['\u{2014}', '\u{2013}'], " - ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn dashes_become_hyphens() {
        assert_eq!(super::plain_dashes("running \u{2014} serialize, 1\u{2013}2"), "running - serialize, 1 - 2");
    }
}
