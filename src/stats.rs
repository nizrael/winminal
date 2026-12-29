//! Load of the server: processor, memory, graphics card, disks.
use crate::ssh::{Connection, Result};
use russh::ChannelMsg;
use std::time::Duration;

/// Stays on the server and answers each line with one report, so that nothing
/// runs there while nobody is looking. Only reads; ends with the connection.
const SCRIPT: &str = r#"exec sh -c 'LC_ALL=C; export LC_ALL; T=; command -v timeout >/dev/null && T="timeout 3"
while read -r q; do
echo @cpu; grep ^cpu /proc/stat
echo @mem; cat /proc/meminfo
echo @load; cat /proc/loadavg /proc/uptime
echo @intel; for d in /sys/class/drm/card[0-9]*; do [ -r $d/power/rc6_residency_ms ] && cat $d/power/rc6_residency_ms; done
if [ "$q" = all ]; then
echo @disk; $T df -Pkl || $T df -Pk
echo @nvidia; command -v nvidia-smi >/dev/null && $T nvidia-smi --query-gpu=utilization.gpu,memory.used,memory.total,temperature.gpu,name --format=csv,noheader,nounits
echo @amd; for d in /sys/class/drm/card[0-9]*/device; do [ -r $d/gpu_busy_percent ] && echo $(cat $d/gpu_busy_percent $d/mem_info_vram_used $d/mem_info_vram_total $d/hwmon/hwmon*/temp1_input); done
fi
echo @end
done' 2>/dev/null"#;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Disk {
    pub mount: String,
    /// In KB, like all sizes here.
    pub total: u64,
    pub used: u64,
    pub free: u64,
}

impl Disk {
    /// The same share as in `df`: space reserved for root counts as used.
    pub fn share(&self) -> f32 {
        share(self.used, self.used.saturating_add(self.free))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Gpu {
    pub name: String,
    pub load: f32,
    pub memory: Option<(u64, u64)>,
    pub celsius: Option<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    /// All cores together, then each one. Empty until there are two reports.
    pub cpu: Vec<f32>,
    pub load: String,
    pub uptime: f64,
    pub total: u64,
    pub available: u64,
    pub cached: u64,
    pub swap: (u64, u64),
    pub disks: Vec<Disk>,
    pub gpus: Vec<Gpu>,
    /// Counters of the last report: (busy, all) of each core, sleep of Intel cards.
    ticks: Vec<(u64, u64)>,
    asleep: Vec<f64>,
}

pub fn share(part: u64, all: u64) -> f32 {
    if all == 0 { 0.0 } else { (part as f32 / all as f32).clamp(0.0, 1.0) }
}

impl Stats {
    /// Takes in one report. What it doesn't mention stays as it was.
    fn update(&mut self, report: &str) {
        let before = self.uptime;
        let parts = report.split("@").filter_map(|p| p.split_once('\n'));
        let part = |name: &str| parts.clone().find(|p| p.0 == name).map(|p| p.1);
        let number = |s: Option<&str>| s.and_then(|s| s.trim().parse::<f64>().ok()).filter(|n| n.is_finite());

        if let Some(p) = part("cpu") {
            let ticks: Vec<(u64, u64)> = p.lines().take(1025).map(|l| {
                // user nice system idle iowait irq softirq steal
                let n: Vec<u64> = l.split_whitespace().skip(1).take(8).map(|n| n.parse().unwrap_or(0)).collect();
                let all = n.iter().fold(0u64, |a, b| a.saturating_add(*b));
                let idle = n.iter().skip(3).take(2).fold(0u64, |a, b| a.saturating_add(*b));
                (all - idle, all)
            }).collect();
            if ticks.len() == self.ticks.len() {
                self.cpu = ticks.iter().zip(&self.ticks).map(|(a, b)| share(a.0.saturating_sub(b.0), a.1.saturating_sub(b.1))).collect();
            }
            self.ticks = ticks;
        }
        if let Some(p) = part("mem") {
            let get = |name: &str| p.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':')?.split_whitespace().next()?.parse::<u64>().ok());
            let or = |name| get(name).unwrap_or(0);
            self.total = or("MemTotal");
            self.cached = or("Cached").saturating_add(or("Buffers"));
            // Old kernels don't report MemAvailable.
            self.available = get("MemAvailable").unwrap_or(or("MemFree").saturating_add(self.cached)).min(self.total);
            self.swap = (or("SwapTotal").saturating_sub(or("SwapFree")), or("SwapTotal"));
        }
        if let Some(p) = part("load") {
            let mut lines = p.lines();
            self.load = lines.next().unwrap_or("").split_whitespace().take(3).collect::<Vec<_>>().join("  ");
            self.uptime = number(lines.next().and_then(|l| l.split_whitespace().next())).unwrap_or(0.0);
        }
        if let Some(p) = part("disk") {
            self.disks = disks(p);
        }
        if let (Some(nvidia), Some(amd)) = (part("nvidia"), part("amd")) {
            self.gpus.clear();
            for l in nvidia.lines().take(16) {
                let f: Vec<&str> = l.splitn(5, ',').map(str::trim).collect();
                let [load, used, total, temp, name] = f[..] else { continue };
                let mb = |s| number(Some(s)).map(|n| (n * 1024.0) as u64);
                self.gpus.push(Gpu {
                    name: name.into(),
                    load: (number(Some(load)).unwrap_or(0.0) / 100.0).clamp(0.0, 1.0) as f32,
                    memory: mb(used).zip(mb(total)),
                    celsius: number(Some(temp)).map(|t| t as f32),
                });
            }
            for l in amd.lines().filter(|l| !l.trim().is_empty()).take(16) {
                let f: Vec<f64> = l.split_whitespace().map_while(|s| number(Some(s))).collect();
                self.gpus.push(Gpu {
                    name: "AMD graphics".into(),
                    load: (f.first().unwrap_or(&0.0) / 100.0).clamp(0.0, 1.0) as f32,
                    memory: f.get(1).zip(f.get(2)).map(|(a, b)| ((a / 1024.0) as u64, (b / 1024.0) as u64)),
                    celsius: f.get(3).map(|t| (t / 1000.0) as f32),
                });
            }
        }
        if let Some(p) = part("intel") {
            // Intel only tells how long the card has slept; the rest is work.
            const INTEL: &str = "Intel graphics";
            let asleep: Vec<f64> = p.lines().take(16).filter_map(|l| number(Some(l))).collect();
            let passed = (self.uptime - before) * 1000.0;
            self.gpus.retain(|g| g.name != INTEL);
            if asleep.len() == self.asleep.len() && passed > 0.0 {
                self.gpus.extend(asleep.iter().zip(&self.asleep).map(|(now, then)| Gpu {
                    name: INTEL.into(),
                    load: (1.0 - (now - then) / passed).clamp(0.0, 1.0) as f32,
                    ..Default::default()
                }));
            }
            self.asleep = asleep;
        }
    }
}

/// Real disks from the output of `df -Pk`, the system one first, then by size.
fn disks(df: &str) -> Vec<Disk> {
    let mut list: Vec<(&str, Disk)> = vec![];
    for l in df.lines().take(1000) {
        // source blocks used available capacity% mount; the ends may have spaces.
        let words: Vec<&str> = l.split_whitespace().collect();
        let Some(i) = words.iter().position(|w| w.strip_suffix('%').is_some_and(|n| n.parse::<u32>().is_ok())) else { continue };
        if i < 4 || i + 1 >= words.len() {
            continue;
        }
        let n = |k: usize| words[k].parse::<u64>().unwrap_or(0);
        let (source, mount) = (words[0], words[i + 1..].join(" "));
        let made_up = ["tmpfs", "devtmpfs", "udev", "none", "shm", "overlay", "efivarfs", "rootfs", "dev", "run"].contains(&source) || source.starts_with("/dev/loop");
        if n(i - 3) == 0 || made_up && mount != "/" {
            continue;
        }
        let disk = Disk { mount, total: n(i - 3), used: n(i - 2), free: n(i - 1) };
        // One disk mounted in several places is shown once.
        match list.iter_mut().find(|d| d.0 == source) {
            Some(d) if d.1.mount.len() > disk.mount.len() => d.1 = disk,
            Some(_) => {}
            None => list.push((source, disk)),
        }
    }
    list.sort_by_key(|(_, d)| (d.mount != "/", std::cmp::Reverse(d.total)));
    list.into_iter().map(|d| d.1).take(50).collect()
}

/// Sends reports to `show` while `watched` is true. Returns when the server
/// can't tell (it is not Linux, or forbids commands).
pub async fn monitor(c: &Connection, mut watched: tokio::sync::watch::Receiver<bool>, show: impl Fn(Stats)) -> Result<()> {
    watched.wait_for(|w| *w).await?;
    let channel = c.handle.channel_open_session().await?;
    channel.exec(true, SCRIPT).await?;
    let (mut out, input) = channel.split();
    let mut stats = Stats::default();
    for turn in 0u32.. {
        watched.wait_for(|w| *w).await?;
        // Disks change slowly, and asking a graphics card is not free.
        let all = turn.is_multiple_of(3);
        input.data_bytes(if all { &b"all\n"[..] } else { &b"fast\n"[..] }).await?;
        let mut report = Vec::new();
        let read = async {
            while !report.ends_with(b"@end\n") {
                match out.wait().await {
                    Some(ChannelMsg::Data { data }) if report.len() + data.len() < 1 << 20 => report.extend_from_slice(&data),
                    Some(ChannelMsg::Data { .. }) | None => return Err("bad report"),
                    _ => {}
                }
            }
            Ok(())
        };
        tokio::time::timeout(Duration::from_secs(20), read).await??;
        stats.update(&String::from_utf8_lossy(&report));
        if stats.total == 0 {
            return Err("not Linux".into());
        }
        show(stats.clone());
        // The load is a difference of two reports, so the second one comes soon.
        tokio::time::sleep(Duration::from_secs(if turn == 0 { 1 } else { 3 })).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "@cpu\ncpu  100 0 100 800 0 0 0 0 0 0\ncpu0 100 0 100 800 0 0 0 0 0 0\n@mem\nMemTotal:       16000 kB\nMemFree: 1000 kB\nMemAvailable:   12000 kB\nBuffers: 10 kB\nCached:          500 kB\nSwapCached: 7 kB\nSwapTotal: 400 kB\nSwapFree: 100 kB\n@load\n0.24 0.11 0.04 1/1196 175619\n1000.00 1829555.83\n@intel\n5000\n@disk\nFilesystem 1024-blocks Used Available Capacity Mounted on\ntmpfs 3146592 3152 3143440 1% /run\n/dev/sdb1 900 90 810 10% /mnt/my disk\n/dev/sda2 500 300 100 75% /var/lib/docker\n/dev/sda2 500 300 100 75% /\n/dev/loop3 64 64 0 100% /snap/core\n@nvidia\n35, 2048, 8192, 61, NVIDIA GeForce RTX 3060, x\n@amd\n7 1048576 2097152 45000\n@end\n";

    #[test]
    fn reads_reports() {
        let mut s = Stats::default();
        s.update(FIRST);
        assert!(s.cpu.is_empty());
        assert_eq!((s.total, s.available, s.cached, s.swap), (16000, 12000, 510, (300, 400)));
        assert_eq!(s.disks.iter().map(|d| (d.mount.as_str(), d.share())).collect::<Vec<_>>(), [("/", 0.75), ("/mnt/my disk", 0.1)]);
        assert_eq!(s.gpus.len(), 2);
        assert_eq!((s.gpus[0].load, s.gpus[0].memory, s.gpus[0].celsius), (0.35, Some((2097152, 8388608)), Some(61.0)));
        assert_eq!((s.gpus[1].memory, s.gpus[1].celsius), (Some((1024, 2048)), Some(45.0)));

        s.update("@cpu\ncpu  150 0 100 850 0 0 0 0 0 0\ncpu0 150 0 100 850 0 0 0 0 0 0\n@load\n1 2 3 4 5\n1002.00 1\n@intel\n6500\n@end\n");
        assert_eq!(s.cpu, [0.5, 0.5]);
        // Slept for 1.5 of 2 seconds; the other cards and disks are still there.
        assert_eq!((s.gpus.len(), s.gpus[2].load, s.disks.len()), (3, 0.25, 2));
    }

    #[test]
    fn survives_nonsense() {
        let mut s = Stats::default();
        for r in ["", "@", "@cpu\ncpu\ncpu x -1 99999999999999999999\n@mem\nMemTotal: x\n@load\n\n@disk\n% % %\na b c d 5%\n@nvidia\n,,,,\nNaN, inf, [N/A], x, y\n@amd\n?\n@intel\nNaN\n@end\n",
            "@cpu\ncpu 18446744073709551615 18446744073709551615 1 18446744073709551615 9\n@load\n1\ninf\n"] {
            s.update(r);
            s.update(r);
        }
        assert!(s.disks.is_empty());
    }
}
