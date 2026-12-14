// SPDX-License-Identifier: GPL-3.0-only
mod plan;

use std::io::Read;

use anyhow::Result;
use clap::Parser;
use plan::{InstallConfig, InstallPlan};
use zenith_core::exec::{
    CommandRunner, CommandSpec, DryRunRunner, StreamLine, SystemRunner, is_effective_root,
};
use zenith_core::hardware::HardwareProfile;

#[cfg(feature = "gui")]
slint::include_modules!();

#[derive(Debug, Parser)]
#[command(
    name = "zenith-installer",
    about = "ZenithOS Rust + Slint OS Installer"
)]
struct Cli {
    /// Run in headless CLI mode without opening a GUI window.
    #[arg(long)]
    headless: bool,

    /// Execute an `InstallConfig` JSON payload read securely from stdin (used by Polkit GUI backend).
    #[arg(long)]
    exec_json_stdin: bool,

    /// Safe dry-run mode (never modifies disks).
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    dry_run: bool,

    /// Target block device (e.g. /dev/nvme0n1 or /dev/vda).
    #[arg(long, default_value = "/dev/vda")]
    disk: String,

    /// Preserve existing EFI/Windows partitions instead of wiping the whole disk.
    #[arg(long, default_value_t = false)]
    dual_boot: bool,

    /// Existing EFI partition path when `--dual-boot` is set.
    #[arg(long, default_value = "/dev/vda1")]
    efi_part: String,

    /// Target root partition path when `--dual-boot` is set.
    #[arg(long, default_value = "/dev/vda2")]
    root_part: String,

    /// Enable UEFI Secure Boot key generation & signing via `sbctl`.
    #[arg(long, default_value_t = false)]
    secure_boot: bool,

    #[arg(long, default_value = "zenith")]
    hostname: String,

    #[arg(long, default_value = "user")]
    username: String,

    /// User password (required only when `--dry-run false`).
    #[arg(long, default_value = "")]
    password: String,

    #[arg(long, default_value = "Asia/Ho_Chi_Minh")]
    timezone: String,

    #[arg(long, default_value = "en_US.UTF-8")]
    locale: String,

    #[arg(long, default_value = "us")]
    keymap: String,

    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    luks: bool,

    /// LUKS2 passphrase (required only when `--dry-run false --luks true`).
    #[arg(long, default_value = "")]
    luks_passphrase: String,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let hw = HardwareProfile::detect();

    if cli.exec_json_stdin {
        let mut raw = String::new();
        std::io::stdin().read_to_string(&mut raw)?;
        let cfg: InstallConfig = serde_json::from_str(&raw)?;
        cfg.validate()?;
        let plan = InstallPlan::build(&cfg, &hw);
        let runner = SystemRunner;
        let count = plan.execute_streaming(&runner, cfg.dry_run, &mut |ev| {
            println!(
                "ZENITH_PROGRESS|{:.1}|{}|{}",
                ev.percent, ev.phase, ev.log_line
            );
        })?;
        println!("ZENITH_PROGRESS|100.0|Done|Installation completed cleanly ({count} steps).");
        return Ok(());
    }

    if cli.headless {
        let cfg = InstallConfig {
            disk: cli.disk,
            manual_dual_boot: cli.dual_boot,
            efi_partition: cli.efi_part,
            root_partition: cli.root_part,
            hostname: cli.hostname,
            username: cli.username,
            password: cli.password,
            timezone: cli.timezone,
            locale: cli.locale,
            keyboard_layout: cli.keymap,
            enable_luks: cli.luks,
            luks_passphrase: cli.luks_passphrase,
            enable_secure_boot: cli.secure_boot,
            enable_rust_kernel: true,
            enable_scx: true,
            enable_guarded_uutils: true,
            dry_run: cli.dry_run,
        };
        cfg.validate()?;
        let plan = InstallPlan::build(&cfg, &hw);
        println!("{}", plan.format_summary());
        if cfg.dry_run {
            let runner = DryRunRunner::new();
            let count = plan.execute_streaming(&runner, true, &mut |ev| {
                println!("{:5.1}% {}", ev.percent, ev.log_line);
            })?;
            println!(
                "\n[DRY-RUN COMPLETE] Verified {count} installation steps without modifying disks."
            );
        } else {
            let runner = SystemRunner;
            let count = plan.execute_streaming(&runner, false, &mut |ev| {
                if ev.is_stderr {
                    eprintln!("{:5.1}% {}", ev.percent, ev.log_line);
                } else {
                    println!("{:5.1}% {}", ev.percent, ev.log_line);
                }
            })?;
            println!("\n[INSTALL COMPLETE] ZenithOS installed cleanly ({count} steps).");
        }
        return Ok(());
    }

    #[cfg(feature = "gui")]
    {
        run_gui(hw, cli)?;
        Ok(())
    }

    #[cfg(not(feature = "gui"))]
    {
        eprintln!("Built without `gui` feature. Pass `--headless` to run CLI mode.");
        Ok(())
    }
}

#[cfg(feature = "gui")]
fn run_gui(hw: HardwareProfile, cli: Cli) -> Result<()> {
    let ui = InstallerWindow::new()?;
    let _ = slint::set_xdg_app_id("zenith-installer");

    let gpu_names: Vec<&str> = if hw.gpus.is_empty() {
        vec!["Generic / Virtual Display"]
    } else {
        hw.gpus.iter().map(|g| g.display_name()).collect()
    };

    let disk_models: Vec<DiskOption> = if hw.storage_devices.is_empty() {
        vec![DiskOption {
            path: cli.disk.clone().into(),
            label: "Primary Block Device".into(),
            kind: "Storage".into(),
            size_text: "Auto".into(),
        }]
    } else {
        hw.storage_devices
            .iter()
            .map(|d| DiskOption {
                path: d.path.clone().into(),
                label: format!("Drive {}", d.name).into(),
                kind: d.kind_label().into(),
                size_text: format!("{:.1} GiB", d.size_gib()).into(),
            })
            .collect()
    };
    let initial_disk = hw
        .storage_devices
        .first()
        .map(|d| d.path.clone())
        .unwrap_or_else(|| cli.disk.clone());
    let initial_disk_size = hw
        .storage_devices
        .first()
        .map(|d| format!("{:.1} GiB", d.size_gib()))
        .unwrap_or_else(|| "Auto".into());

    ui.set_uefi_ready(std::path::Path::new("/sys/firmware/efi").exists());
    ui.set_ram_ready(hw.total_ram_mib >= 2048);
    ui.set_disk_ready(!hw.storage_devices.is_empty());
    ui.set_power_summary(
        if hw.has_battery {
            "Battery / Laptop"
        } else {
            "AC Power Ready"
        }
        .into(),
    );
    ui.set_repo_summary(
        if std::path::Path::new("/opt/zenith-repo").exists() {
            "Local Offline Repo Ready"
        } else {
            "Online Mirror Ready"
        }
        .into(),
    );
    ui.set_disk_options(slint::ModelRc::new(slint::VecModel::from(disk_models)));
    ui.set_cpu_summary(format!("{} ({} threads)", hw.cpu_model, hw.cpu_cores).into());
    ui.set_isa_summary(hw.isa_level.as_str().into());
    ui.set_gpu_summary(gpu_names.join(" + ").into());
    ui.set_ram_summary(
        format!(
            "{} MiB RAM ({} MiB zram)",
            hw.total_ram_mib,
            hw.recommended_zram_mib()
        )
        .into(),
    );
    ui.set_scx_summary(hw.recommended_scx_scheduler().into());
    ui.set_disk_path(initial_disk.into());
    ui.set_selected_disk_size(initial_disk_size.into());
    ui.set_manual_dual_boot(cli.dual_boot);
    ui.set_efi_partition(cli.efi_part.into());
    ui.set_root_partition(cli.root_part.into());
    ui.set_hostname(cli.hostname.into());
    ui.set_username(cli.username.into());
    ui.set_password(cli.password.clone().into());
    ui.set_password_confirm(cli.password.into());
    ui.set_timezone(cli.timezone.into());
    ui.set_locale(cli.locale.into());
    ui.set_keyboard_layout(cli.keymap.into());
    ui.set_enable_luks(cli.luks);
    ui.set_luks_passphrase(cli.luks_passphrase.clone().into());
    ui.set_luks_passphrase_confirm(cli.luks_passphrase.into());
    ui.set_enable_secure_boot(cli.secure_boot);
    ui.set_dry_run_mode(cli.dry_run);
    // Keep BORE + Rust kernel enabled whenever linux-zenith, bundled cachyos-bore, or [cachyos] repo is available.
    let local_repo = std::path::Path::new("/opt/zenith-repo");
    if local_repo.exists()
        && !plan::local_repo_has_package(local_repo, "linux-zenith-")
        && !plan::local_repo_has_package(local_repo, "linux-cachyos-bore-")
        && !plan::cachyos_repo_configured(std::path::Path::new("/etc/pacman.conf"))
    {
        ui.set_enable_rust_kernel(false);
    }

    let ui_weak = ui.as_weak();
    let hw_for_plan = hw.clone();
    ui.on_generate_plan(move || {
        if let Some(ui) = ui_weak.upgrade() {
            let cfg = read_config(&ui);
            let plan = InstallPlan::build(&cfg, &hw_for_plan);
            ui.set_plan_preview(plan.format_summary().into());
            ui.set_package_count_label(
                format!("{} Arch & Plasma 6 packages", plan.packages.len()).into(),
            );
            ui.set_step_count_label(
                format!("{} auditable execution steps", plan.steps.len()).into(),
            );
            ui.set_validation_error(String::new().into());
            ui.set_current_phase("Plan Ready".into());
            ui.set_install_progress(0.0);
            ui.set_install_status(
                format!(
                    "{} packages, {} execution steps ready",
                    plan.packages.len(),
                    plan.steps.len()
                )
                .into(),
            );
        }
    });

    let ui_weak = ui.as_weak();
    ui.on_start_install(move || {
        let Some(ui) = ui_weak.upgrade() else {
            return;
        };
        if ui.get_is_installing() {
            return;
        }
        let cfg = read_config(&ui);
        if !cfg.password.is_empty() && cfg.password != ui.get_password_confirm().as_str() {
            ui.set_validation_error("Account passwords do not match (Step 5: Account).".into());
            return;
        }
        if cfg.enable_luks
            && !cfg.luks_passphrase.is_empty()
            && cfg.luks_passphrase != ui.get_luks_passphrase_confirm().as_str()
        {
            ui.set_validation_error(
                "LUKS2 encryption passphrases do not match (Step 3: Storage).".into(),
            );
            return;
        }
        if let Err(err) = cfg.validate() {
            ui.set_validation_error(format!("{err}").into());
            ui.set_current_phase("Validation Error".into());
            ui.set_install_status(format!("{err}").into());
            return;
        }

        let plan = InstallPlan::build(&cfg, &hw);
        ui.set_validation_error(String::new().into());
        ui.set_active_step(6);
        ui.set_is_installing(true);
        ui.set_install_finished(false);
        ui.set_install_stage_index(0);
        ui.set_install_progress(2.0);
        ui.set_current_phase("Starting".into());
        ui.set_install_status(
            if cfg.dry_run {
                "Running safe dry-run verification..."
            } else {
                "Executing live disk installation..."
            }
            .into(),
        );
        ui.set_plan_preview(String::new().into());

        let worker_ui = ui.as_weak();
        let dry_run = cfg.dry_run;
        std::thread::spawn(move || {
            let mut log_buffer = String::new();
            let mut on_event = |ev: plan::InstallProgress| {
                if !log_buffer.is_empty() {
                    log_buffer.push('\n');
                }
                log_buffer.push_str(&ev.log_line);
                // Cap displayed log buffer at ~32 KiB for snappy Slint layout performance
                if log_buffer.len() > 32_768 {
                    let cut = log_buffer.len() - 28_000;
                    if let Some(nl) = log_buffer[cut..].find('\n') {
                        log_buffer.drain(..cut + nl + 1);
                    }
                }
                let ui_handle = worker_ui.clone();
                let phase = ev.phase;
                let pct = ev.percent;
                let snapshot_log = log_buffer.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_handle.upgrade() {
                        let stage = if pct >= 98.0 {
                            4
                        } else if pct >= 72.0 {
                            3
                        } else if pct >= 48.0 {
                            2
                        } else if pct >= 22.0 {
                            1
                        } else {
                            0
                        };
                        ui.set_install_stage_index(stage);
                        ui.set_current_phase(phase.into());
                        ui.set_install_progress(pct);
                        ui.set_plan_preview(snapshot_log.into());
                    }
                });
            };

            let result = if dry_run {
                let runner = DryRunRunner::new();
                plan.execute_streaming(&runner, true, &mut on_event)
            } else if is_effective_root() {
                let runner = SystemRunner;
                plan.execute_streaming(&runner, false, &mut on_event)
            } else {
                // Delegate privileged install cleanly via Polkit (`pkexec`) while GUI stays native on Wayland.
                match serde_json::to_string(&cfg) {
                    Ok(payload) => {
                        let exe = std::env::current_exe()
                            .ok()
                            .and_then(|p| p.to_str().map(String::from))
                            .unwrap_or_else(|| "/usr/bin/zenith-installer".to_string());
                        let spec =
                            CommandSpec::elevated(exe, ["--exec-json-stdin"]).with_stdin(payload);
                        let mut step_counter = 0usize;
                        let mut stream_cb = |sl: StreamLine| {
                            if let Some(rest) = sl.line.strip_prefix("ZENITH_PROGRESS|") {
                                let mut parts = rest.splitn(3, '|');
                                let pct = parts
                                    .next()
                                    .and_then(|s| s.parse::<f32>().ok())
                                    .unwrap_or(50.0);
                                let phase = parts.next().unwrap_or("Installing").to_string();
                                let msg = parts.next().unwrap_or("").to_string();
                                step_counter += 1;
                                on_event(plan::InstallProgress {
                                    step_index: step_counter,
                                    total_steps: plan.steps.len(),
                                    percent: pct,
                                    phase,
                                    log_line: msg,
                                    is_stderr: sl.is_stderr,
                                });
                            } else {
                                on_event(plan::InstallProgress {
                                    step_index: step_counter,
                                    total_steps: plan.steps.len(),
                                    percent: 50.0,
                                    phase: "Installing".into(),
                                    log_line: sl.line,
                                    is_stderr: sl.is_stderr,
                                });
                            }
                        };
                        SystemRunner
                            .run_streaming(&spec, &mut stream_cb)
                            .map(|_| plan.steps.len())
                    }
                    Err(e) => Err(zenith_core::ZenithError::InvalidConfig(e.to_string())),
                }
            };

            let ui_done = worker_ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui_done.upgrade() {
                    ui.set_is_installing(false);
                    match result {
                        Ok(count) => {
                            ui.set_install_finished(true);
                            ui.set_install_stage_index(5);
                            ui.set_install_progress(100.0);
                            ui.set_current_phase("Done".into());
                            ui.set_install_status(
                                format!(
                                    "{} completed cleanly ({count} steps).",
                                    if dry_run { "Dry-run" } else { "Installation" }
                                )
                                .into(),
                            );
                        }
                        Err(e) => {
                            ui.set_current_phase("Failed".into());
                            ui.set_install_status(format!("Failed: {e}").into());
                        }
                    }
                }
            });
        });
    });

    ui.run()?;
    Ok(())
}

#[cfg(feature = "gui")]
fn read_config(ui: &InstallerWindow) -> InstallConfig {
    InstallConfig {
        disk: ui.get_disk_path().to_string(),
        manual_dual_boot: ui.get_manual_dual_boot(),
        efi_partition: ui.get_efi_partition().to_string(),
        root_partition: ui.get_root_partition().to_string(),
        hostname: ui.get_hostname().to_string(),
        username: ui.get_username().to_string(),
        password: ui.get_password().to_string(),
        timezone: ui.get_timezone().to_string(),
        locale: ui.get_locale().to_string(),
        keyboard_layout: ui.get_keyboard_layout().to_string(),
        enable_luks: ui.get_enable_luks(),
        luks_passphrase: ui.get_luks_passphrase().to_string(),
        enable_secure_boot: ui.get_enable_secure_boot(),
        enable_rust_kernel: ui.get_enable_rust_kernel(),
        enable_scx: ui.get_enable_scx(),
        enable_guarded_uutils: ui.get_enable_guarded_uutils(),
        dry_run: ui.get_dry_run_mode(),
    }
}
