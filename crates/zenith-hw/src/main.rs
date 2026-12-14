// SPDX-License-Identifier: GPL-3.0-only
//! `zenith-hwd`: Real CachyOS-class Rust hardware optimization, driver auto-installer (`chwd`),
//! live `sched_ext` / `ananicy-cpp` controller, and x86-64-v3/v4 repository manager.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use zenith_core::exec::{CommandRunner, CommandSpec, DryRunRunner, StreamLine, SystemRunner};
use zenith_core::hardware::HardwareProfile;
use zenith_core::isolation::IsolationReport;
use zenith_core::pacman::{
    cachyos_repo_remove_commands, cachyos_repo_setup_commands, detect_cachyos_repo_tier,
    is_cachyos_repo_enabled, list_installed_kernels,
};
use zenith_core::sysctl::{
    PerformanceProfile, active_cpu_governor, active_scx_scheduler,
    generate_io_scheduler_udev_rules, generate_sysctl_config, generate_thp_tmpfiles,
    generate_zram_config, is_systemd_unit_active,
};

#[derive(Debug, Parser)]
#[command(
    name = "zenith-hwd",
    about = "ZenithOS Hardware Optimization, Driver Manager & Isolation Daemon"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Print detected hardware, active governor/scx/ananicy, CachyOS repo tier, and isolation audit.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Emit or apply hardware profile (balanced | gaming | performance | powersaver) live.
    Apply {
        #[arg(default_value = "balanced")]
        profile: String,
        /// Write configs, reload sysctl/udev/THP, tune CPU governor/EPP, and restart sched_ext live.
        #[arg(long)]
        write: bool,
    },
    /// Live `sched_ext` CPU scheduler switcher (`scx_lavd` | `scx_bpfland` | `scx_rusty` | `scx_flash` | `eevdf`).
    Scheduler {
        #[arg(default_value = "scx_lavd")]
        name: String,
        /// Optional scheduler mode (`auto` | `gaming` | `powersave`).
        #[arg(long, default_value = "auto")]
        mode: String,
        /// Apply live via systemd drop-in + restart `zenith-scx.service`.
        #[arg(long)]
        write: bool,
    },
    /// CachyOS `chwd`-style hardware GPU/Vulkan/microcode driver inspection & installation.
    Drivers {
        /// Actually install detected driver packages via pacman (otherwise prints plan).
        #[arg(long)]
        install: bool,
    },
    /// Enable, disable, or inspect `ananicy-cpp` desktop/gaming auto-nice daemon.
    Ananicy {
        #[arg(default_value = "status")]
        action: String,
    },
    /// Manage automatic CPU ISA (`x86-64-v3`/`v4`/`znver4`) CachyOS optimized Arch repositories.
    CachyosRepo {
        #[arg(default_value = "status")]
        action: String,
    },
    /// Run background hardware & sched_ext watchdog daemon (applies profile immediately on start).
    Daemon {
        #[arg(long, default_value = "balanced")]
        profile: String,
        #[arg(long, default_value_t = 30)]
        interval_secs: u64,
    },
    /// Pure-Rust live KDE Plasma 6 session initializer (replaces Bash zenith-live-init).
    LiveInit,
    /// Pure-Rust guarded uutils-coreutils & Rust userland manager (replaces Bash zenith-rust-userland-check).
    Userland {
        #[arg(default_value = "status")]
        action: String,
    },
    /// Pure-Rust smart terminal launcher (Ghostty with automatic KDE Konsole fallback).
    Terminal {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let hw = HardwareProfile::detect();
    let iso = IsolationReport::probe();

    match cli.command.unwrap_or(Commands::Status { json: false }) {
        Commands::Status { json } => {
            let gov = active_cpu_governor();
            let scx = active_scx_scheduler();
            let ananicy_active = is_systemd_unit_active("ananicy-cpp.service");
            let pacman_conf = fs::read_to_string("/etc/pacman.conf").unwrap_or_default();
            let cachy_enabled = is_cachyos_repo_enabled(&pacman_conf);
            let cachy_tier = detect_cachyos_repo_tier(&hw);
            let kernels = list_installed_kernels(Path::new("/var/lib/pacman/local"));

            if json {
                let payload = serde_json::json!({
                    "hardware": hw,
                    "isolation": iso,
                    "active_governor": gov,
                    "active_scx": scx,
                    "ananicy_active": ananicy_active,
                    "cachyos_repo_enabled": cachy_enabled,
                    "cachyos_repo_tier": cachy_tier.as_str(),
                    "installed_kernels": kernels,
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                print_human_status(&hw, &iso, &gov, &scx, ananicy_active, cachy_enabled);
            }
        }
        Commands::Apply { profile, write } => {
            let prof = PerformanceProfile::parse(&profile).with_context(|| {
                format!("unknown profile `{profile}` (use balanced|gaming|performance|powersaver)")
            })?;
            apply_profile(&hw, prof, write)?;
        }
        Commands::Scheduler { name, mode, write } => {
            apply_scheduler(&name, &mode, write)?;
        }
        Commands::Drivers { install } => {
            manage_drivers(&hw, install)?;
        }
        Commands::Ananicy { action } => {
            manage_ananicy(&action)?;
        }
        Commands::CachyosRepo { action } => {
            manage_cachyos_repo(&hw, &action)?;
        }
        Commands::Daemon {
            profile,
            interval_secs,
        } => {
            let prof = PerformanceProfile::parse(&profile).unwrap_or(PerformanceProfile::Balanced);
            eprintln!(
                "[zenith-hwd] starting live daemon (profile={}, recommended_scx={}, interval={}s)",
                prof.as_str(),
                hw.recommended_scx_scheduler(),
                interval_secs
            );
            if let Err(err) = apply_profile(&hw, prof, true) {
                eprintln!("[zenith-hwd] initial profile apply notice: {err}");
            }
            let mut last_on_ac: Option<bool> = None;
            loop {
                let report = IsolationReport::probe();
                if hw.has_battery {
                    let on_ac = is_ac_online();
                    if last_on_ac != Some(on_ac) {
                        let target = if on_ac {
                            prof
                        } else {
                            PerformanceProfile::PowerSaver
                        };
                        apply_cpu_tuning(target);
                        eprintln!(
                            "[zenith-hwd] power transition -> ac={} applied cpu governor={}",
                            on_ac,
                            target.cpu_governor()
                        );
                        last_on_ac = Some(on_ac);
                    }
                }
                eprintln!(
                    "[zenith-hwd] heartbeat: kernel={} gov={} scx={} isolation_score={}%",
                    report.kernel_release,
                    active_cpu_governor(),
                    active_scx_scheduler(),
                    report.score_percent
                );
                thread::sleep(Duration::from_secs(interval_secs.max(5)));
            }
        }
        Commands::LiveInit => {
            run_live_init(&hw)?;
        }
        Commands::Userland { action } => {
            manage_userland(&action)?;
        }
        Commands::Terminal { args } => {
            launch_smart_terminal(&args)?;
        }
    }
    Ok(())
}

fn print_human_status(
    hw: &HardwareProfile,
    iso: &IsolationReport,
    gov: &str,
    scx: &str,
    ananicy_active: bool,
    cachy_enabled: bool,
) {
    println!("=== ZenithOS Hardware & CachyOS-Class Tuning Profile ===");
    println!(
        "  CPU           : {} ({} threads, {:?})",
        hw.cpu_model, hw.cpu_cores, hw.cpu_vendor
    );
    println!(
        "  ISA / Repo    : {} -> {} ({})",
        hw.isa_level.as_str(),
        detect_cachyos_repo_tier(hw).as_str(),
        if cachy_enabled {
            "ENABLED"
        } else {
            "not enabled"
        }
    );
    println!(
        "  Microcode     : {}",
        hw.microcode_package().unwrap_or("none")
    );
    println!(
        "  GPUs          : {}",
        if hw.gpus.is_empty() {
            "none/virtual".to_string()
        } else {
            hw.gpus
                .iter()
                .map(|g| g.display_name())
                .collect::<Vec<_>>()
                .join(", ")
        }
    );
    println!(
        "  RAM / ZRAM    : {} MiB RAM -> {} MiB zram (zstd)",
        hw.total_ram_mib,
        hw.recommended_zram_mib()
    );
    println!("  CPU Governor  : {gov}");
    println!(
        "  Active SCX    : {scx} (recommended: {})",
        hw.recommended_scx_scheduler()
    );
    println!(
        "  Ananicy-CPP   : {}",
        if ananicy_active { "ACTIVE" } else { "inactive" }
    );
    println!(
        "  Chassis       : {}",
        if hw.has_battery {
            "Laptop / Battery"
        } else {
            "Desktop / Workstation"
        }
    );
    println!("  Block Devices : {}", hw.storage_devices.len());
    for d in &hw.storage_devices {
        println!(
            "    - {} ({:.1} GiB, {})",
            d.path,
            d.size_gib(),
            d.kind_label()
        );
    }

    println!("\n=== Hybrid Rust Kernel Isolation Audit ===");
    println!("  Kernel        : {}", iso.kernel_release);
    println!("  Isolation     : {}%", iso.score_percent);
    for layer in &iso.layers {
        let icon = if layer.active { "[OK]" } else { "[--]" };
        println!(
            "  {icon} {:<42} ({}) - {}",
            layer.name, layer.ring, layer.detail
        );
    }
}

fn apply_profile(hw: &HardwareProfile, profile: PerformanceProfile, write: bool) -> Result<()> {
    let sysctl = generate_sysctl_config(profile, hw);
    let zram = generate_zram_config(hw);
    let udev = generate_io_scheduler_udev_rules();
    let thp = generate_thp_tmpfiles();
    let (scx_bin, scx_args) = profile.scx_scheduler_cmd(hw);

    if !write {
        println!("[DRY-RUN] Profile `{}` plan:", profile.as_str());
        println!("  CPU Governor : {}", profile.cpu_governor());
        println!(
            "  CPU EPP      : {}",
            profile.energy_performance_preference()
        );
        println!("  sched_ext    : {} {}", scx_bin, scx_args.join(" "));
        println!("\n--- /etc/sysctl.d/99-zenith.conf ---\n{sysctl}");
        println!("--- /etc/tmpfiles.d/zenith-thp.conf ---\n{thp}");
        println!("--- /etc/systemd/zram-generator.conf ---\n{zram}");
        println!("--- /etc/udev/rules.d/60-zenith-ioschedulers.rules ---\n{udev}");
        return Ok(());
    }

    write_file_checked(&PathBuf::from("/etc/sysctl.d/99-zenith.conf"), &sysctl)?;
    write_file_checked(&PathBuf::from("/etc/tmpfiles.d/zenith-thp.conf"), thp)?;
    write_file_checked(&PathBuf::from("/etc/systemd/zram-generator.conf"), &zram)?;
    write_file_checked(
        &PathBuf::from("/etc/udev/rules.d/60-zenith-ioschedulers.rules"),
        udev,
    )?;

    // Reload live kernel tuning immediately
    let _ = Command::new("sysctl")
        .args(["-p", "/etc/sysctl.d/99-zenith.conf"])
        .status();
    let _ = fs::write(
        "/sys/kernel/mm/transparent_hugepage/defrag",
        "defer+madvise",
    );
    let _ = Command::new("udevadm")
        .args(["control", "--reload-rules"])
        .status();
    let _ = Command::new("udevadm")
        .args(["trigger", "--subsystem-match=block"])
        .status();

    apply_cpu_tuning(profile);

    // Update zenith-scx.service drop-in and restart live if sched_ext is supported
    let exec_line = if scx_args.is_empty() {
        format!("/usr/bin/{scx_bin}")
    } else {
        format!("/usr/bin/{scx_bin} {}", scx_args.join(" "))
    };
    if Path::new("/sys/kernel/sched_ext/state").exists()
        && Path::new(&format!("/usr/bin/{scx_bin}")).exists()
    {
        write_scx_dropin(&exec_line)?;
        let _ = Command::new("systemctl").args(["daemon-reload"]).status();
        let _ = Command::new("systemctl")
            .args(["enable", "--now", "zenith-scx.service"])
            .status();
        let _ = Command::new("systemctl")
            .args(["restart", "zenith-scx.service"])
            .status();
    }

    println!(
        "Applied ZenithOS `{}` profile live (governor={}, epp={}, scx={}).",
        profile.as_str(),
        profile.cpu_governor(),
        profile.energy_performance_preference(),
        exec_line
    );
    Ok(())
}

fn apply_scheduler(name: &str, mode: &str, write: bool) -> Result<()> {
    let normalized = name.trim().to_ascii_lowercase();
    if normalized == "eevdf" || normalized == "none" {
        if !write {
            println!(
                "[DRY-RUN] Would disable zenith-scx.service and use in-kernel EEVDF/BORE scheduler."
            );
            return Ok(());
        }
        let _ = Command::new("systemctl")
            .args(["disable", "--now", "zenith-scx.service"])
            .status();
        println!("Switched CPU scheduler live to in-kernel EEVDF/BORE.");
        return Ok(());
    }

    let args: Vec<&str> = match (
        normalized.as_str(),
        mode.trim().to_ascii_lowercase().as_str(),
    ) {
        ("scx_lavd", "gaming" | "performance") => vec!["--performance"],
        ("scx_lavd", "powersave") => vec!["--powersave"],
        ("scx_lavd", _) => vec![],
        ("scx_bpfland", "gaming" | "performance") => vec!["-s", "2000"],
        ("scx_bpfland", _) => vec![],
        ("scx_rusty", _) => vec![],
        ("scx_flash", _) => vec![],
        _ => bail!(
            "unsupported scheduler `{name}` (use scx_lavd|scx_bpfland|scx_rusty|scx_flash|eevdf)"
        ),
    };

    let exec_line = if args.is_empty() {
        format!("/usr/bin/{normalized}")
    } else {
        format!("/usr/bin/{normalized} {}", args.join(" "))
    };

    if !write {
        println!("[DRY-RUN] Would activate sched_ext: {exec_line}");
        return Ok(());
    }

    if !Path::new("/sys/kernel/sched_ext/state").exists() {
        bail!("kernel lacks CONFIG_SCHED_CLASS_EXT=y; cannot activate {normalized}");
    }
    if !Path::new(&format!("/usr/bin/{normalized}")).exists() {
        bail!("scheduler binary `/usr/bin/{normalized}` not installed (install `scx-scheds`)");
    }

    write_scx_dropin(&exec_line)?;
    let _ = Command::new("systemctl").args(["daemon-reload"]).status();
    let status = Command::new("systemctl")
        .args(["restart", "zenith-scx.service"])
        .status()
        .context("failed to restart zenith-scx.service")?;
    let _ = Command::new("systemctl")
        .args(["enable", "zenith-scx.service"])
        .status();
    if !status.success() {
        bail!("zenith-scx.service failed to start `{exec_line}`");
    }
    println!("Activated Rust sched_ext scheduler live: {exec_line}");
    Ok(())
}

fn write_scx_dropin(exec_start: &str) -> Result<()> {
    let dropin =
        format!("# Managed by zenith-hwd\n[Service]\nExecStart=\nExecStart={exec_start}\n");
    write_file_checked(
        &PathBuf::from("/etc/systemd/system/zenith-scx.service.d/override.conf"),
        &dropin,
    )
}

fn manage_drivers(hw: &HardwareProfile, install: bool) -> Result<()> {
    let mut pkgs: Vec<&str> = hw.gpu_packages();
    if let Some(ucode) = hw.microcode_package()
        && !pkgs.contains(&ucode)
    {
        pkgs.push(ucode);
    }
    if hw.has_nvidia() && !pkgs.contains(&"lib32-nvidia-utils") {
        pkgs.push("lib32-nvidia-utils");
    }

    let mut args = vec!["-S", "--needed", "--noconfirm"];
    args.extend(pkgs.iter().copied());
    let spec = CommandSpec::new("pacman", args);

    if !install {
        println!("=== ZenithOS Automatic Hardware Driver Plan (chwd-compatible) ===");
        println!("  Packages : {}", pkgs.join(" "));
        println!("  Command  : {}", spec.display_line());
        return Ok(());
    }

    let mut cb = |sl: StreamLine| {
        if sl.is_stderr {
            eprintln!("{}", sl.line);
        } else {
            println!("{}", sl.line);
        }
    };
    SystemRunner.run_streaming(&spec, &mut cb)?;
    if hw.has_nvidia() {
        let mk = CommandSpec::new("mkinitcpio", ["-P"]);
        SystemRunner.run_streaming(&mk, &mut cb)?;
    }
    if hw.is_hybrid_gpu() {
        let _ = Command::new("systemctl")
            .args(["enable", "--now", "switcheroo-control.service"])
            .status();
    }
    println!(
        "Hardware drivers installed cleanly ({} packages).",
        pkgs.len()
    );
    Ok(())
}

fn manage_ananicy(action: &str) -> Result<()> {
    match action.trim().to_ascii_lowercase().as_str() {
        "status" => {
            let active = is_systemd_unit_active("ananicy-cpp.service");
            println!(
                "ananicy-cpp.service: {}",
                if active { "ACTIVE" } else { "inactive" }
            );
        }
        "enable" | "on" | "start" => {
            let status = Command::new("systemctl")
                .args(["enable", "--now", "ananicy-cpp.service"])
                .status()
                .context("failed to invoke systemctl for ananicy-cpp")?;
            if !status.success() {
                bail!("failed to enable/start ananicy-cpp.service");
            }
            println!("Enabled and started ananicy-cpp.service live.");
        }
        "disable" | "off" | "stop" => {
            let status = Command::new("systemctl")
                .args(["disable", "--now", "ananicy-cpp.service"])
                .status()
                .context("failed to invoke systemctl for ananicy-cpp")?;
            if !status.success() {
                bail!("failed to disable/stop ananicy-cpp.service");
            }
            println!("Disabled and stopped ananicy-cpp.service live.");
        }
        other => bail!("unknown ananicy action `{other}` (use status|enable|disable)"),
    }
    Ok(())
}

fn manage_cachyos_repo(hw: &HardwareProfile, action: &str) -> Result<()> {
    let tier = detect_cachyos_repo_tier(hw);
    let pacman_conf = fs::read_to_string("/etc/pacman.conf").unwrap_or_default();
    let enabled = is_cachyos_repo_enabled(&pacman_conf);

    match action.trim().to_ascii_lowercase().as_str() {
        "status" => {
            println!(
                "CachyOS Optimized Repositories: {} (detected tier: {})",
                if enabled { "ENABLED" } else { "not enabled" },
                tier.as_str()
            );
        }
        "plan" => {
            println!("Detected tier: {}", tier.as_str());
            for cmd in cachyos_repo_setup_commands() {
                let _ = DryRunRunner::new().run(&cmd);
                println!("  {}", cmd.display_line());
            }
        }
        "enable" | "install" => {
            let mut cb = |sl: StreamLine| {
                if sl.is_stderr {
                    eprintln!("{}", sl.line);
                } else {
                    println!("{}", sl.line);
                }
            };
            for cmd in cachyos_repo_setup_commands() {
                SystemRunner.run_streaming(&cmd, &mut cb)?;
            }
            println!(
                "Enabled official CachyOS optimized repositories ({}) cleanly.",
                tier.as_str()
            );
        }
        "disable" | "remove" => {
            let mut cb = |sl: StreamLine| {
                if sl.is_stderr {
                    eprintln!("{}", sl.line);
                } else {
                    println!("{}", sl.line);
                }
            };
            for cmd in cachyos_repo_remove_commands() {
                SystemRunner.run_streaming(&cmd, &mut cb)?;
            }
            println!("Removed CachyOS optimized repositories cleanly.");
        }
        other => bail!("unknown cachyos-repo action `{other}` (use status|plan|enable|disable)"),
    }
    Ok(())
}

fn write_file_checked(path: &PathBuf, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content).with_context(|| format!("failed writing {}", path.display()))
}

fn apply_cpu_tuning(profile: PerformanceProfile) {
    let Ok(entries) = fs::read_dir("/sys/devices/system/cpu") else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("cpu") || !name[3..].chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let cpufreq = entry.path().join("cpufreq");
        let _ = fs::write(cpufreq.join("scaling_governor"), profile.cpu_governor());
        let _ = fs::write(
            cpufreq.join("energy_performance_preference"),
            profile.energy_performance_preference(),
        );
    }
}

fn is_ac_online() -> bool {
    let Ok(entries) = fs::read_dir("/sys/class/power_supply") else {
        return true;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_mains = fs::read_to_string(path.join("type"))
            .map(|s| s.trim().eq_ignore_ascii_case("Mains"))
            .unwrap_or(false);
        if is_mains {
            return fs::read_to_string(path.join("online"))
                .map(|s| s.trim() == "1")
                .unwrap_or(true);
        }
    }
    true
}

const UUTILS_SHIM_DIR: &str = "/usr/lib/zenith/uutils";
const SAFE_UUTILS_APPLETS: &[&str] = &[
    "cat",
    "cp",
    "cut",
    "date",
    "df",
    "dirname",
    "du",
    "echo",
    "env",
    "head",
    "ln",
    "ls",
    "mkdir",
    "mv",
    "nproc",
    "pwd",
    "readlink",
    "realpath",
    "rm",
    "rmdir",
    "seq",
    "sha256sum",
    "sleep",
    "sort",
    "stat",
    "tail",
    "tee",
    "touch",
    "tr",
    "uname",
    "uniq",
    "wc",
    "whoami",
];

fn find_in_path(bin: &str) -> Option<PathBuf> {
    let direct = Path::new("/usr/bin").join(bin);
    if direct.exists() {
        return Some(direct);
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn find_uutils_target(applet: &str) -> Option<PathBuf> {
    if let Some(prefixed) = find_in_path(&format!("uu-{applet}")) {
        return Some(prefixed);
    }
    find_in_path("uutils-coreutils").or_else(|| find_in_path("coreutils"))
}

fn manage_userland(action: &str) -> Result<()> {
    let norm = action.trim().trim_start_matches('-').to_ascii_lowercase();
    let shim_dir = Path::new(UUTILS_SHIM_DIR);
    match norm.as_str() {
        "status" => {
            println!("=== ZenithOS Pragmatic Rust Userland Audit (Rust zenith-hwd) ===");
            let bins = [
                "sudo-rs",
                "uutils-coreutils",
                "coreutils",
                "uu-ls",
                "paru",
                "zenith-ebpf-guard",
                "zenith-ublk",
                "scx-zenith",
                "eza",
                "bat",
                "rg",
                "fd",
                "zoxide",
                "starship",
                "btm",
                "ghostty",
            ];
            for bin in bins {
                if let Some(p) = find_in_path(bin) {
                    println!("  [OK] {bin:<18} -> {}", p.display());
                } else {
                    println!("  [--] {bin:<18} (not installed)");
                }
            }
            let count = count_symlinks(shim_dir);
            if count > 0 {
                println!(
                    "  [OK] Guarded uutils shim active at {} ({count} applets)",
                    shim_dir.display()
                );
            } else {
                println!("  [--] Guarded uutils shim not enabled");
            }
        }
        "enable" => {
            let count = enable_uutils_shims_in(shim_dir)?;
            println!(
                "Enabled {count} guarded Rust uutils-coreutils shims in {}.",
                shim_dir.display()
            );
        }
        "disable" => {
            if shim_dir.exists() {
                fs::remove_dir_all(shim_dir)?;
            }
            println!("Removed {}.", shim_dir.display());
        }
        other => bail!("unknown userland action `{other}` (use status|enable|disable)"),
    }
    Ok(())
}

fn count_symlinks(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_symlink()).unwrap_or(false))
        .count()
}

fn enable_uutils_shims_in(shim_dir: &Path) -> Result<usize> {
    fs::create_dir_all(shim_dir)?;
    let mut linked = 0usize;
    for applet in SAFE_UUTILS_APPLETS {
        if let Some(target) = find_uutils_target(applet) {
            let link_path = shim_dir.join(applet);
            let _ = fs::remove_file(&link_path);
            symlink(&target, &link_path).with_context(|| {
                format!(
                    "failed creating uutils symlink {} -> {}",
                    link_path.display(),
                    target.display()
                )
            })?;
            linked += 1;
        }
    }
    if linked == 0 {
        bail!("uutils-coreutils binary (`uu-*`, `uutils-coreutils`, or `coreutils`) not found");
    }
    Ok(linked)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&src_path)?;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&src_path)?;
            let _ = fs::remove_file(&dst_path);
            symlink(target, &dst_path)?;
        } else if meta.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else {
            fs::copy(&src_path, &dst_path)?;
            let _ = fs::set_permissions(&dst_path, meta.permissions());
        }
    }
    Ok(())
}

fn run_live_init(hw: &HardwareProfile) -> Result<()> {
    let live_user = "zenith";
    let live_home = PathBuf::from(format!("/home/{live_user}"));

    let user_exists = Command::new("id")
        .arg(live_user)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !user_exists {
        let status = Command::new("useradd")
            .args([
                "-m",
                "-G",
                "wheel,video,audio,storage,network",
                "-s",
                "/bin/bash",
                live_user,
            ])
            .status()
            .context("failed to run useradd for live user")?;
        if !status.success() {
            bail!("useradd failed creating live user `{live_user}`");
        }
    }

    // Set default live session password (`zenith`) via piped stdin
    if let Ok(mut child) = Command::new("chpasswd").stdin(Stdio::piped()).spawn() {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = writeln!(stdin, "{live_user}:zenith");
        }
        let _ = child.wait();
    }

    fs::create_dir_all(&live_home)?;
    let marker = live_home.join(".zenith-live-initialized");
    if !marker.exists() && Path::new("/etc/skel").is_dir() {
        copy_dir_recursive(Path::new("/etc/skel"), &live_home)?;
        fs::write(&marker, "initialized-by-rust-zenith-hwd\n")?;
    }

    let desktop_dir = live_home.join("Desktop");
    if let Ok(entries) = fs::read_dir(&desktop_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("desktop") {
                let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o755));
            }
        }
    }

    let _ = Command::new("chown")
        .args(["-R", &format!("{live_user}:{live_user}")])
        .arg(&live_home)
        .status();
    let _ = fs::set_permissions(&live_home, fs::Permissions::from_mode(0o750));

    if Path::new("/dev/ttyS0").exists() {
        let _ = fs::set_permissions("/dev/ttyS0", fs::Permissions::from_mode(0o666));
    }

    // Enable guarded Rust uutils-coreutils shims in /usr/lib/zenith/uutils (interactive shells only)
    if let Err(err) = enable_uutils_shims_in(Path::new(UUTILS_SHIM_DIR)) {
        eprintln!("[zenith-hwd live-init] uutils shim notice: {err}");
    }

    // Apply live hardware optimization profile directly in-process
    if let Err(err) = apply_profile(hw, PerformanceProfile::Balanced, true) {
        eprintln!("[zenith-hwd live-init] hardware profile notice: {err}");
    }

    let msg = "[ZENITH-LIVE-READY] KDE Plasma 6 Obsidian + Hybrid Rust Live Session Initialized (Rust zenith-hwd)";
    if let Ok(mut tty) = fs::OpenOptions::new().write(true).open("/dev/ttyS0") {
        let _ = writeln!(tty, "{msg}");
    }
    println!("{msg}");
    Ok(())
}

fn launch_smart_terminal(args: &[String]) -> Result<()> {
    if let Some(ghostty) = find_in_path("ghostty") {
        let started = Instant::now();
        if let Ok(status) = Command::new(&ghostty).args(args).status() {
            if status.success() || started.elapsed() >= Duration::from_secs(3) {
                std::process::exit(status.code().unwrap_or(0));
            }
            let _ = Command::new("logger")
                .args([
                    "-t",
                    "zenith-terminal",
                    &format!(
                        "Ghostty exited early (code={:?}); falling back to KDE Konsole.",
                        status.code()
                    ),
                ])
                .status();
        }
    }

    if let Some(konsole) = find_in_path("konsole") {
        let err = Command::new(konsole).args(args).exec();
        return Err(err).context("failed to exec konsole");
    }

    let err = Command::new("xterm").args(args).exec();
    Err(err).context("failed to exec fallback xterm")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_skel_directory_preserving_files_and_symlinks() {
        let base = std::env::temp_dir().join(format!("zenith-hwd-skel-{}", std::process::id()));
        let src = base.join("src");
        let dst = base.join("dst");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(src.join("Desktop")).unwrap();
        fs::write(src.join(".bashrc"), "export ZENITH=1\n").unwrap();
        fs::write(src.join("Desktop/app.desktop"), "[Desktop Entry]\n").unwrap();
        symlink(".bashrc", src.join("bashrc.link")).unwrap();

        copy_dir_recursive(&src, &dst).unwrap();
        assert_eq!(
            fs::read_to_string(dst.join(".bashrc")).unwrap(),
            "export ZENITH=1\n"
        );
        assert!(dst.join("Desktop/app.desktop").exists());
        assert!(
            fs::symlink_metadata(dst.join("bashrc.link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let _ = fs::remove_dir_all(&base);
    }
}
