// SPDX-License-Identifier: GPL-3.0-only
//! `zenith-control`: Real CachyOS-class Rust + Slint System Control Center.
//!
//! Runs natively as the desktop Wayland user and delegates privileged mutations
//! (`zenith-hwd apply --write`, live `sched_ext` switching, `ananicy-cpp`,
//! GPU driver installation, CachyOS v3/v4 repository onboarding) cleanly via `pkexec`.

use std::fs;
use std::path::Path;

use anyhow::Result;
use clap::Parser;
use zenith_core::exec::{CommandRunner, CommandSpec, StreamLine, SystemRunner};
use zenith_core::hardware::HardwareProfile;
use zenith_core::isolation::IsolationReport;
use zenith_core::pacman::{
    detect_cachyos_repo_tier, is_cachyos_repo_enabled, list_installed_kernels,
};
use zenith_core::sysctl::{
    PerformanceProfile, active_cpu_governor, active_scx_scheduler, generate_sysctl_config,
    is_systemd_unit_active,
};

#[cfg(feature = "gui")]
slint::include_modules!();

#[derive(Debug, Parser)]
#[command(
    name = "zenith-control",
    about = "ZenithOS Rust + Slint Control Center"
)]
struct Cli {
    /// Print live dashboard telemetry to stdout and exit without launching GUI.
    #[arg(long)]
    headless: bool,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let hw = HardwareProfile::detect();
    let iso = IsolationReport::probe();

    if cli.headless {
        let pacman_conf = fs::read_to_string("/etc/pacman.conf").unwrap_or_default();
        println!(
            "Kernel: {} | Isolation Score: {}% | Governor: {} | SCX: {}",
            iso.kernel_release,
            iso.score_percent,
            active_cpu_governor(),
            active_scx_scheduler()
        );
        println!(
            "CPU: {} ({}) | CachyOS Repo Tier: {} ({})",
            hw.cpu_model,
            hw.isa_level.as_str(),
            detect_cachyos_repo_tier(&hw).as_str(),
            if is_cachyos_repo_enabled(&pacman_conf) {
                "ON"
            } else {
                "OFF"
            }
        );
        for l in &iso.layers {
            println!(
                "  [{}] {} — {}",
                if l.active { "ACTIVE" } else { "OFF" },
                l.name,
                l.detail
            );
        }
        return Ok(());
    }

    #[cfg(feature = "gui")]
    {
        let ui = ControlWindow::new()?;
        let _ = slint::set_xdg_app_id("zenith-control");
        populate_ui(&ui, &hw, &iso, PerformanceProfile::Balanced);

        // Preview profile parameters when selecting a tile
        let ui_weak = ui.as_weak();
        let hw_clone = hw.clone();
        ui.on_select_profile(move |name| {
            if let Some(ui) = ui_weak.upgrade() {
                let prof = PerformanceProfile::parse(&name).unwrap_or(PerformanceProfile::Balanced);
                let (scx, args) = prof.scx_scheduler_cmd(&hw_clone);
                let sysctl = generate_sysctl_config(prof, &hw_clone);
                let preview = format!(
                    "Selected profile: {}\nCPU Governor: {}\nCPU EPP: {}\nsched_ext: {} {}\n\n{sysctl}",
                    prof.as_str(),
                    prof.cpu_governor(),
                    prof.energy_performance_preference(),
                    scx,
                    args.join(" ")
                );
                ui.set_profile_preview(preview.into());
                ui.set_action_status(
                    format!(
                        "Previewing `{}` — click 'Apply Profile Live' to activate.",
                        prof.as_str()
                    )
                    .into(),
                );
            }
        });

        // Apply selected performance profile live via pkexec zenith-hwd
        let ui_weak = ui.as_weak();
        ui.on_apply_selected_profile(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let prof = ui.get_selected_profile().to_string();
            let spec = CommandSpec::elevated("/usr/bin/zenith-hwd", ["apply", &prof, "--write"]);
            spawn_live_action(&ui, &format!("Applying `{prof}` profile live..."), spec);
        });

        // Switch sched_ext CPU scheduler live
        let ui_weak = ui.as_weak();
        ui.on_switch_scheduler(move |sched| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let sched_str = sched.to_string();
            let spec =
                CommandSpec::elevated("/usr/bin/zenith-hwd", ["scheduler", &sched_str, "--write"]);
            spawn_live_action(
                &ui,
                &format!("Switching scheduler to `{sched_str}`..."),
                spec,
            );
        });

        // Toggle ananicy-cpp live
        let ui_weak = ui.as_weak();
        ui.on_toggle_ananicy(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let action = if ui.get_ananicy_active() {
                "disable"
            } else {
                "enable"
            };
            let spec = CommandSpec::elevated("/usr/bin/zenith-hwd", ["ananicy", action]);
            spawn_live_action(&ui, &format!("Running ananicy-cpp {action}..."), spec);
        });

        // Enable/disable CachyOS v3/v4 optimized repositories live
        let ui_weak = ui.as_weak();
        ui.on_toggle_cachy_repo(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let action = if ui.get_cachy_repo_enabled() {
                "disable"
            } else {
                "enable"
            };
            let spec = CommandSpec::elevated("/usr/bin/zenith-hwd", ["cachyos-repo", action]);
            spawn_live_action(
                &ui,
                &format!("Configuring CachyOS optimized repositories ({action})..."),
                spec,
            );
        });

        // Auto-install GPU & microcode drivers live (chwd-style)
        let ui_weak = ui.as_weak();
        ui.on_install_gpu_drivers(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let spec = CommandSpec::elevated("/usr/bin/zenith-hwd", ["drivers", "--install"]);
            spawn_live_action(&ui, "Installing detected GPU & microcode drivers...", spec);
        });

        // Live attach Aya eBPF LSM hooks via Polkit
        let ui_weak = ui.as_weak();
        ui.on_attach_ebpf_lsm(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let spec = CommandSpec::elevated(
                "/usr/bin/zenith-ebpf-guard",
                ["attach", "--dry-run", "false"],
            );
            spawn_live_action(&ui, "Attaching pure-Rust Aya eBPF LSM hooks...", spec);
        });

        // Live enable guarded Rust uutils-coreutils shims via Polkit
        let ui_weak = ui.as_weak();
        ui.on_enable_rust_userland(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let spec = CommandSpec::elevated("/usr/bin/zenith-hwd", ["userland", "enable"]);
            spawn_live_action(&ui, "Enabling guarded Rust uutils-coreutils shims...", spec);
        });

        // Refresh live hardware & isolation telemetry
        let ui_weak = ui.as_weak();
        ui.on_refresh_telemetry(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let fresh_hw = HardwareProfile::detect();
                let fresh_iso = IsolationReport::probe();
                let prof = PerformanceProfile::parse(&ui.get_selected_profile())
                    .unwrap_or(PerformanceProfile::Balanced);
                populate_ui(&ui, &fresh_hw, &fresh_iso, prof);
                ui.set_action_status(
                    "Refreshed live kernel, scheduler & hardware telemetry.".into(),
                );
            }
        });

        ui.run()?;
        Ok(())
    }

    #[cfg(not(feature = "gui"))]
    {
        eprintln!("Built without `gui` feature. Pass `--headless`.");
        Ok(())
    }
}

#[cfg(feature = "gui")]
fn spawn_live_action(ui: &ControlWindow, banner: &str, spec: CommandSpec) {
    if ui.get_is_busy() {
        return;
    }
    ui.set_is_busy(true);
    ui.set_action_status(banner.into());
    ui.set_profile_preview(format!("$ {}\n", spec.display_line()).into());

    let worker_ui = ui.as_weak();
    std::thread::spawn(move || {
        let mut log = format!("$ {}\n", spec.display_line());
        let mut on_line = |sl: StreamLine| {
            log.push_str(&sl.line);
            log.push('\n');
            let handle = worker_ui.clone();
            let snap = log.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = handle.upgrade() {
                    ui.set_profile_preview(snap.into());
                }
            });
        };

        let res = SystemRunner.run_streaming(&spec, &mut on_line);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = worker_ui.upgrade() {
                ui.set_is_busy(false);
                let fresh_hw = HardwareProfile::detect();
                let fresh_iso = IsolationReport::probe();
                let prof = PerformanceProfile::parse(&ui.get_selected_profile())
                    .unwrap_or(PerformanceProfile::Balanced);
                populate_live_badges(&ui, &fresh_hw, &fresh_iso);
                let _ = prof;
                match res {
                    Ok(_) => ui.set_action_status("Completed live action cleanly.".into()),
                    Err(err) => ui.set_action_status(format!("Action failed: {err}").into()),
                }
            }
        });
    });
}

#[cfg(feature = "gui")]
fn populate_live_badges(ui: &ControlWindow, hw: &HardwareProfile, iso: &IsolationReport) {
    ui.set_kernel_label(iso.kernel_release.clone().into());
    ui.set_isolation_score(i32::from(iso.score_percent));
    ui.set_active_gov_label(active_cpu_governor().into());
    ui.set_active_scx_label(active_scx_scheduler().into());
    ui.set_ananicy_active(is_systemd_unit_active("ananicy-cpp.service"));

    let pacman_conf = fs::read_to_string("/etc/pacman.conf").unwrap_or_default();
    ui.set_cachy_repo_enabled(is_cachyos_repo_enabled(&pacman_conf));
    ui.set_cachy_repo_tier(detect_cachyos_repo_tier(hw).as_str().into());

    let kernels = list_installed_kernels(Path::new("/var/lib/pacman/local"));
    let ktext = if kernels.is_empty() {
        iso.kernel_release.clone()
    } else {
        kernels
            .iter()
            .map(|k| format!("{} ({})", k.name, k.version))
            .collect::<Vec<_>>()
            .join(", ")
    };
    ui.set_installed_kernels_text(ktext.into());

    let layer_items: Vec<IsolationLayerItem> = iso
        .layers
        .iter()
        .map(|l| IsolationLayerItem {
            name: l.name.clone().into(),
            ring: l.ring.clone().into(),
            active: l.active,
            weight: i32::from(l.weight),
            detail: l.detail.clone().into(),
            hint: l.recommendation.clone().unwrap_or_default().into(),
        })
        .collect();
    ui.set_isolation_layers(slint::ModelRc::new(slint::VecModel::from(layer_items)));
}

#[cfg(feature = "gui")]
fn populate_ui(
    ui: &ControlWindow,
    hw: &HardwareProfile,
    iso: &IsolationReport,
    prof: PerformanceProfile,
) {
    populate_live_badges(ui, hw, iso);

    let gpus = if hw.gpus.is_empty() {
        "Generic / Virtual Display".to_string()
    } else {
        hw.gpus
            .iter()
            .map(|g| g.display_name())
            .collect::<Vec<_>>()
            .join(" + ")
    };
    ui.set_cpu_detail(
        format!(
            "{} ({} threads, {})",
            hw.cpu_model,
            hw.cpu_cores,
            hw.isa_level.as_str()
        )
        .into(),
    );
    ui.set_gpu_detail(gpus.into());
    ui.set_ram_detail(
        format!(
            "{} MiB RAM  •  {} MiB zram (zstd)",
            hw.total_ram_mib,
            hw.recommended_zram_mib()
        )
        .into(),
    );
    ui.set_scx_recommended(hw.recommended_scx_scheduler().into());

    let (scx, args) = prof.scx_scheduler_cmd(hw);
    let sysctl = generate_sysctl_config(prof, hw);
    let preview = format!(
        "CPU Governor: {}\nCPU EPP: {}\nsched_ext: {} {}\n\n{sysctl}",
        prof.cpu_governor(),
        prof.energy_performance_preference(),
        scx,
        args.join(" ")
    );
    ui.set_profile_preview(preview.into());
}
