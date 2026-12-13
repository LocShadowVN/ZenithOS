//! Hardware-aware kernel sysctl, zram, THP, I/O scheduler, and CPU/sched_ext profile generator.

use std::fs;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::hardware::HardwareProfile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PerformanceProfile {
    Balanced,
    Gaming,
    Performance,
    PowerSaver,
}

impl PerformanceProfile {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Gaming => "gaming",
            Self::Performance => "performance",
            Self::PowerSaver => "powersaver",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "balanced" => Some(Self::Balanced),
            "gaming" => Some(Self::Gaming),
            "performance" | "perf" => Some(Self::Performance),
            "powersaver" | "power-saver" | "battery" => Some(Self::PowerSaver),
            _ => None,
        }
    }

    pub fn cpu_governor(&self) -> &'static str {
        match self {
            Self::Performance | Self::Gaming => "performance",
            Self::Balanced | Self::PowerSaver => "powersave",
        }
    }

    pub fn energy_performance_preference(&self) -> &'static str {
        match self {
            Self::Performance => "performance",
            Self::Gaming => "balance_performance",
            Self::Balanced => "balance_power",
            Self::PowerSaver => "power",
        }
    }

    /// Maps each profile to an appropriate Rust `sched_ext` userspace scheduler & flags.
    pub fn scx_scheduler_cmd(&self, hw: &HardwareProfile) -> (&'static str, Vec<&'static str>) {
        match self {
            Self::Gaming => ("scx_lavd", vec!["--performance"]),
            Self::Performance => {
                if hw.cpu_cores >= 16 {
                    ("scx_rusty", vec![])
                } else {
                    ("scx_bpfland", vec!["-s", "2000"])
                }
            }
            Self::Balanced => (hw.recommended_scx_scheduler(), vec![]),
            Self::PowerSaver => ("scx_lavd", vec!["--powersave"]),
        }
    }
}

/// Generates `/etc/sysctl.d/99-zenith.conf` tuned with CachyOS-class desktop/gaming & hardening defaults.
pub fn generate_sysctl_config(profile: PerformanceProfile, hw: &HardwareProfile) -> String {
    let swappiness = match profile {
        PerformanceProfile::Gaming | PerformanceProfile::Performance => 100,
        PerformanceProfile::Balanced => 100,
        PerformanceProfile::PowerSaver => 130,
    };
    let (dirty_ratio, dirty_bg_ratio) = if hw.total_ram_mib >= 16384 {
        (10, 3)
    } else {
        (8, 3)
    };
    let nmi_watchdog = 0;

    format!(
        "# ZenithOS CachyOS-Class Hardware & Hardening sysctl profile ({})\n\
vm.swappiness = {swappiness}\n\
vm.vfs_cache_pressure = 50\n\
vm.dirty_ratio = {dirty_ratio}\n\
vm.dirty_background_ratio = {dirty_bg_ratio}\n\
vm.max_map_count = 2147483642\n\
vm.page-cluster = 0\n\
kernel.nmi_watchdog = {nmi_watchdog}\n\
kernel.split_lock_mitigate = 0\n\
kernel.unprivileged_userns_clone = 1\n\
kernel.unprivileged_bpf_disabled = 1\n\
kernel.kptr_restrict = 2\n\
kernel.dmesg_restrict = 1\n\
kernel.sysrq = 1\n\
net.core.default_qdisc = fq\n\
net.core.netdev_max_backlog = 4096\n\
net.ipv4.tcp_congestion_control = bbr\n\
net.ipv4.tcp_fastopen = 3\n\
fs.file-max = 2097152\n",
        profile.as_str()
    )
}

/// Generates `/etc/tmpfiles.d/zenith-thp.conf` enabling low-latency Transparent HugePages defrag.
pub fn generate_thp_tmpfiles() -> &'static str {
    "# ZenithOS CachyOS-class Transparent HugePages defrag policy\n\
w! /sys/kernel/mm/transparent_hugepage/defrag - - - - defer+madvise\n"
}

/// Reads the live CPU frequency governor from sysfs (or returns `"unknown"`).
pub fn active_cpu_governor() -> String {
    fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

/// Reads the live active `sched_ext` scheduler ops name from sysfs, or `"EEVDF (in-kernel)"`.
pub fn active_scx_scheduler() -> String {
    let state = fs::read_to_string("/sys/kernel/sched_ext/state")
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if state == "enabled"
        && let Ok(ops) = fs::read_to_string("/sys/kernel/sched_ext/root/ops")
    {
        let trimmed = ops.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "EEVDF (in-kernel)".to_string()
}

/// Checks whether a systemd service unit is currently active (`systemctl is-active`).
pub fn is_systemd_unit_active(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", unit])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Generates `/etc/systemd/zram-generator.conf` using zstd compression sized to detected RAM.
pub fn generate_zram_config(hw: &HardwareProfile) -> String {
    let size_mib = hw.recommended_zram_mib();
    format!(
        "# ZenithOS zram configuration (detected RAM: {} MiB)\n\
[zram0]\n\
zram-size = {size_mib}\n\
compression-algorithm = zstd\n\
swap-priority = 100\n\
fs-type = swap\n",
        hw.total_ram_mib
    )
}

/// Generates `/etc/udev/rules.d/60-zenith-ioschedulers.rules` optimizing NVMe, SATA SSD, and HDD queues.
pub fn generate_io_scheduler_udev_rules() -> &'static str {
    "# ZenithOS automatic I/O scheduler selection\n\
ACTION==\"add|change\", KERNEL==\"nvme[0-9]n[0-9]\", ATTR{queue/scheduler}=\"none\"\n\
ACTION==\"add|change\", KERNEL==\"sd[a-z]|vd[a-z]\", ATTR{queue/rotational}==\"0\", ATTR{queue/scheduler}=\"mq-deadline\"\n\
ACTION==\"add|change\", KERNEL==\"sd[a-z]\", ATTR{queue/rotational}==\"1\", ATTR{queue/scheduler}=\"bfq\"\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::{CpuVendor, IsaLevel};

    #[test]
    fn generates_tuned_sysctl_and_zram() {
        let hw = HardwareProfile {
            cpu_model: "Test".into(),
            cpu_vendor: CpuVendor::Amd,
            cpu_cores: 8,
            isa_level: IsaLevel::X86_64V3,
            gpus: vec![],
            total_ram_mib: 16384,
            has_battery: true,
            storage_devices: vec![],
        };
        let sysctl = generate_sysctl_config(PerformanceProfile::Gaming, &hw);
        assert!(sysctl.contains("vm.max_map_count = 2147483642"));
        assert!(sysctl.contains("tcp_congestion_control = bbr"));
        let zram = generate_zram_config(&hw);
        assert!(zram.contains("zram-size = 8192"));
        assert!(zram.contains("compression-algorithm = zstd"));
        assert_eq!(
            PerformanceProfile::Gaming.scx_scheduler_cmd(&hw).0,
            "scx_lavd"
        );
    }
}
