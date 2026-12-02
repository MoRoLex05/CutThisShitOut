//! CPU time measurement.

use std::time::Duration;

/// CPU time (user + system) used so far by this whole process, all threads together.
pub fn process_cpu() -> Duration {
    // SAFETY: getrusage only writes into the struct we pass.
    let ru = unsafe {
        let mut ru: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut ru);
        ru
    };
    let tv = |t: libc::timeval| Duration::new(t.tv_sec as u64, t.tv_usec as u32 * 1000);
    tv(ru.ru_utime) + tv(ru.ru_stime)
}

/// Whole-machine counters from /proc/stat: (busy, total) in clock ticks, all CPUs.
/// Used only to describe the load conditions during a measurement.
pub fn machine_cpu() -> (u64, u64) {
    let s = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let v: Vec<u64> = s
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .skip(1)
        .filter_map(|x| x.parse().ok())
        .collect();
    let total: u64 = v.iter().take(8).sum();
    let idle = v.get(3).copied().unwrap_or(0) + v.get(4).copied().unwrap_or(0);
    (total - idle, total)
}

/// CPU time of another process (e.g. the compositor) from /proc/<pid>/stat.
pub fn other_process_cpu(pid: u32) -> Option<Duration> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Fields after the ")" that closes the command name; utime and stime are fields 14 and 15.
    let rest = &s[s.rfind(')')? + 2..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    let ticks: u64 = f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?;
    // SAFETY: sysconf has no side effects.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as u64;
    Some(Duration::from_secs_f64(ticks as f64 / hz as f64))
}

/// Summary line used by all modes: CPU % of one core and of the whole 4-thread machine.
pub fn cpu_line(cpu: Duration, wall: Duration) -> String {
    let pct = 100.0 * cpu.as_secs_f64() / wall.as_secs_f64();
    format!(
        "cpu {:.2} s in {:.2} s wall = {:.0} % of one core = {:.0} % of the machine (4 threads)",
        cpu.as_secs_f64(),
        wall.as_secs_f64(),
        pct,
        pct / 4.0
    )
}

pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let i = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[i]
}
