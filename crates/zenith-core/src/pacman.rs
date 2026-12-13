//! Pure-Rust Arch Linux ALPM local database parser and update summary helpers.
//!
//! Reads `/var/lib/pacman/local/*/desc` directly without requiring C `libalpm.so`
//! at compile time, ensuring portable compilation and unit testing across Linux hosts.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Result;
use crate::exec::CommandSpec;
use crate::hardware::{CpuVendor, HardwareProfile, IsaLevel};

/// Official CachyOS GPG signing key fingerprint.
pub const CACHYOS_GPG_KEY: &str = "F3B607488DB35A47";

/// CPU microarchitecture tier for official CachyOS optimized Arch repositories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CachyRepoTier {
    X86_64,
    V3,
    V4,
    Znver4,
}

impl CachyRepoTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::X86_64 => "cachyos (x86-64)",
            Self::V3 => "cachyos-v3 (x86-64-v3 AVX2)",
            Self::V4 => "cachyos-v4 (x86-64-v4 AVX-512)",
            Self::Znver4 => "cachyos-znver4 (AMD Zen 4/5)",
        }
    }
}

/// Selects the optimal CachyOS optimized package repository tier for the detected CPU.
pub fn detect_cachyos_repo_tier(hw: &HardwareProfile) -> CachyRepoTier {
    let model = hw.cpu_model.to_ascii_lowercase();
    let is_zen4_or_5 = hw.cpu_vendor == CpuVendor::Amd
        && hw.isa_level == IsaLevel::X86_64V4
        && (model.contains("ryzen") || model.contains("epyc") || model.contains("threadripper"));
    if is_zen4_or_5 {
        CachyRepoTier::Znver4
    } else if hw.isa_level == IsaLevel::X86_64V4 {
        CachyRepoTier::V4
    } else if hw.isa_level == IsaLevel::X86_64V3 {
        CachyRepoTier::V3
    } else {
        CachyRepoTier::X86_64
    }
}

/// Checks whether CachyOS repositories are active in `/etc/pacman.conf` content.
pub fn is_cachyos_repo_enabled(pacman_conf: &str) -> bool {
    pacman_conf.lines().any(|raw| {
        let line = raw.trim();
        !line.starts_with('#')
            && (line == "[cachyos]"
                || line == "[cachyos-v3]"
                || line == "[cachyos-v4]"
                || line == "[cachyos-znver4]")
    })
}

/// Builds the official CachyOS repository installation command sequence (GPG + mirrorlist + ISA tier).
pub fn cachyos_repo_setup_commands() -> Vec<CommandSpec> {
    vec![CommandSpec::new(
        "bash",
        [
            "-euo",
            "pipefail",
            "-c",
            "TMPD=$(mktemp -d /tmp/zenith-cachyos-repo.XXXXXX) && \
             trap 'rm -rf \"$TMPD\"' EXIT && \
             curl -fsSL https://mirror.cachyos.org/cachyos-repo.tar.xz -o \"$TMPD/cachyos-repo.tar.xz\" && \
             tar -xJf \"$TMPD/cachyos-repo.tar.xz\" -C \"$TMPD\" && \
             cd \"$TMPD/cachyos-repo\" && \
             bash ./cachyos-repo.sh --install",
        ],
    )]
}

/// Builds the official CachyOS repository removal command sequence.
pub fn cachyos_repo_remove_commands() -> Vec<CommandSpec> {
    vec![CommandSpec::new(
        "bash",
        [
            "-euo",
            "pipefail",
            "-c",
            "TMPD=$(mktemp -d /tmp/zenith-cachyos-repo.XXXXXX) && \
             trap 'rm -rf \"$TMPD\"' EXIT && \
             curl -fsSL https://mirror.cachyos.org/cachyos-repo.tar.xz -o \"$TMPD/cachyos-repo.tar.xz\" && \
             tar -xJf \"$TMPD/cachyos-repo.tar.xz\" -C \"$TMPD\" && \
             cd \"$TMPD/cachyos-repo\" && \
             bash ./cachyos-repo.sh --remove",
        ],
    )]
}

/// Lists installed Arch Linux kernel packages (`linux`, `linux-zenith`, `linux-cachyos*`, `linux-lts`, etc.).
pub fn list_installed_kernels(local_db_dir: &Path) -> Vec<InstalledPackage> {
    read_local_alpm_db(local_db_dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| {
            (p.name == "linux" || p.name.starts_with("linux-"))
                && !p.name.ends_with("-headers")
                && !p.name.ends_with("-docs")
                && !p.name.starts_with("linux-firmware")
                && p.name != "linux-api-headers"
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledPackage {
    pub name: String,
    pub version: String,
    pub description: String,
    pub installed_size: u64,
    pub explicit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageUpdate {
    pub name: String,
    pub old_version: String,
    pub new_version: String,
    pub is_kernel: bool,
}

/// Scans `/var/lib/pacman/local` (or custom root) and returns installed packages sorted by name.
pub fn read_local_alpm_db(local_db_dir: &Path) -> Result<Vec<InstalledPackage>> {
    if !local_db_dir.exists() {
        return Ok(Vec::new());
    }
    let mut pkgs = Vec::new();
    for entry in fs::read_dir(local_db_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let desc_path = entry.path().join("desc");
        if let Ok(content) = fs::read_to_string(desc_path)
            && let Some(pkg) = parse_alpm_desc(&content)
        {
            pkgs.push(pkg);
        }
    }
    pkgs.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(pkgs)
}

/// Parses an Arch Linux ALPM `desc` file.
pub fn parse_alpm_desc(content: &str) -> Option<InstalledPackage> {
    let mut name = String::new();
    let mut version = String::new();
    let mut description = String::new();
    let mut installed_size = 0u64;
    let mut reason_dep = false;

    let mut current_section = "";
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            current_section = "";
            continue;
        }
        if line.starts_with('%') && line.ends_with('%') {
            current_section = line;
            continue;
        }
        match current_section {
            "%NAME%" => name = line.to_string(),
            "%VERSION%" => version = line.to_string(),
            "%DESC%" => description = line.to_string(),
            "%SIZE%" => installed_size = line.parse::<u64>().unwrap_or(0),
            "%REASON%" => reason_dep = line == "1",
            _ => {}
        }
    }

    if name.is_empty() {
        return None;
    }

    Some(InstalledPackage {
        name,
        version,
        description,
        installed_size,
        explicit: !reason_dep,
    })
}

/// Parses output from `checkupdates` or `pacman -Qu` (`pkg old_ver -> new_ver`).
pub fn parse_checkupdates_output(output: &str) -> Vec<PackageUpdate> {
    let mut updates = Vec::new();
    for line in output.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 4 && parts[2] == "->" {
            let name = parts[0].to_string();
            let is_kernel = name == "linux"
                || name.starts_with("linux-")
                || name == "systemd"
                || name == "btrfs-progs"
                || name == "limine";
            updates.push(PackageUpdate {
                name,
                old_version: parts[1].to_string(),
                new_version: parts[3].to_string(),
                is_kernel,
            });
        }
    }
    updates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_alpm_desc_and_checkupdates() {
        let desc = "\
%NAME%
linux-zenith

%VERSION%
6.12.10-1

%DESC%
ZenithOS Hybrid Rust Linux Kernel

%SIZE%
142500000
";
        let pkg = parse_alpm_desc(desc).unwrap();
        assert_eq!(pkg.name, "linux-zenith");
        assert_eq!(pkg.version, "6.12.10-1");
        assert!(pkg.explicit);
        assert_eq!(pkg.installed_size, 142_500_000);

        let updates = parse_checkupdates_output(
            "linux-zenith 6.12.10-1 -> 6.12.11-1\nplasma-desktop 6.2.4-1 -> 6.2.5-1\n",
        );
        assert_eq!(updates.len(), 2);
        assert!(updates[0].is_kernel);
        assert!(!updates[1].is_kernel);
    }

    #[test]
    fn detects_cachyos_repo_tiers_and_pacman_conf_state() {
        let hw_zen4 = HardwareProfile {
            cpu_model: "AMD Ryzen 9 7950X 16-Core Processor".into(),
            cpu_vendor: CpuVendor::Amd,
            cpu_cores: 32,
            isa_level: IsaLevel::X86_64V4,
            gpus: vec![],
            total_ram_mib: 32768,
            has_battery: false,
            storage_devices: vec![],
        };
        assert_eq!(detect_cachyos_repo_tier(&hw_zen4), CachyRepoTier::Znver4);

        let hw_v3 = HardwareProfile {
            cpu_model: "Intel Core i7-13700K".into(),
            cpu_vendor: CpuVendor::Intel,
            cpu_cores: 24,
            isa_level: IsaLevel::X86_64V3,
            gpus: vec![],
            total_ram_mib: 32768,
            has_battery: false,
            storage_devices: vec![],
        };
        assert_eq!(detect_cachyos_repo_tier(&hw_v3), CachyRepoTier::V3);

        assert!(is_cachyos_repo_enabled(
            "[cachyos-v3]\nInclude = /etc/pacman.d/cachyos-v3-mirrorlist\n"
        ));
        assert!(!is_cachyos_repo_enabled("# [cachyos-v3]\n[core]\n"));
        assert_eq!(cachyos_repo_setup_commands().len(), 1);
    }
}
