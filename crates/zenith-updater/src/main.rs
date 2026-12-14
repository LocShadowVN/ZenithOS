// SPDX-License-Identifier: GPL-3.0-only
mod engine;

use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use clap::{Parser, Subcommand};
use engine::{
    UpdaterConfig, UpdaterProgress, check_pending_updates, count_installed_packages,
    execute_rollback_streaming, run_transactional_upgrade_streaming,
};
use zenith_core::btrfs::{self, SnapshotKind};
use zenith_core::exec::{
    CommandRunner, CommandSpec, DryRunRunner, StreamLine, SystemRunner, is_effective_root,
};
use zenith_core::pacman::PackageUpdate;

#[cfg(feature = "gui")]
slint::include_modules!();

#[derive(Debug, Parser)]
#[command(
    name = "zenith-updater",
    about = "ZenithOS Transactional Btrfs Updater"
)]
struct Cli {
    /// Launch the Slint GUI window.
    #[arg(long)]
    gui: bool,

    /// Safe dry-run mode (no filesystem mutations).
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    dry_run: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Show ALPM package count & available Btrfs snapshots.
    Status,
    /// Check for pending Arch updates.
    Check,
    /// Run a transactional Btrfs snapshot + upgrade with automatic failure recovery.
    Upgrade {
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        aur: bool,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        auto_rollback: bool,
    },
    /// Create a manual read-only Btrfs snapshot.
    Snapshot {
        #[arg(default_value = "manual")]
        label: String,
    },
    /// Rollback root subvolume `@` to a chosen snapshot ID.
    Rollback {
        snapshot_id: String,
        #[arg(long, default_value = "/mnt/btrfs-top")]
        btrfs_top: String,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    if cli.gui {
        #[cfg(feature = "gui")]
        {
            return run_gui(cli.dry_run);
        }
        #[cfg(not(feature = "gui"))]
        {
            anyhow::bail!("Built without `gui` feature.");
        }
    }

    let cfg = UpdaterConfig::default();
    match cli.command.unwrap_or(Commands::Status) {
        Commands::Status => {
            let pkg_count = count_installed_packages(Path::new("/var/lib/pacman/local"));
            let snaps = btrfs::list_snapshots(&cfg.snapshots_dir).unwrap_or_default();
            println!("ZenithOS Updater Status");
            println!("  ALPM local packages : {pkg_count}");
            println!("  Btrfs snapshots     : {}", snaps.len());
            for s in snaps.iter().take(10) {
                println!("    - {} (kind: {:?})", s.id, s.kind);
            }
        }
        Commands::Check => {
            let runner = SystemRunner;
            let updates = check_pending_updates(&runner);
            if updates.is_empty() {
                println!(
                    "No pending Arch updates detected (or `checkupdates` not installed on host)."
                );
            } else {
                println!("Pending updates ({}):", updates.len());
                for u in updates {
                    let tag = if u.is_kernel { " [CORE/KERNEL]" } else { "" };
                    println!("  {} {} -> {}{tag}", u.name, u.old_version, u.new_version);
                }
            }
        }
        Commands::Upgrade { aur, auto_rollback } => {
            let mut cfg = cfg;
            cfg.include_aur = aur;
            cfg.auto_rollback_on_failure = auto_rollback;
            let mut on_progress = |ev: UpdaterProgress| {
                if ev.is_stderr {
                    eprintln!("{:5.1}% [{}] {}", ev.percent, ev.stage, ev.line);
                } else {
                    println!("{:5.1}% [{}] {}", ev.percent, ev.stage, ev.line);
                }
            };
            let report = if cli.dry_run {
                let runner = DryRunRunner::new();
                run_transactional_upgrade_streaming(&runner, &cfg, true, &mut on_progress)?
            } else {
                let runner = SystemRunner;
                run_transactional_upgrade_streaming(&runner, &cfg, false, &mut on_progress)?
            };
            if report.auto_rolled_back {
                println!(
                    "System automatically rolled back to snapshot `{}`.",
                    report.pre_snapshot.id
                );
            }
        }
        Commands::Snapshot { label } => {
            let snap = if cli.dry_run {
                let runner = DryRunRunner::new();
                btrfs::create_snapshot(
                    &runner,
                    &cfg.root_subvol,
                    &cfg.snapshots_dir,
                    SnapshotKind::Manual,
                    &label,
                    true,
                )?
            } else {
                let runner = SystemRunner;
                btrfs::create_snapshot(
                    &runner,
                    &cfg.root_subvol,
                    &cfg.snapshots_dir,
                    SnapshotKind::Manual,
                    &label,
                    true,
                )?
            };
            println!("Snapshot created: {} -> {}", snap.id, snap.path.display());
        }
        Commands::Rollback {
            snapshot_id,
            btrfs_top,
        } => {
            let mut on_progress = |ev: UpdaterProgress| {
                println!("{:5.1}% {}", ev.percent, ev.line);
            };
            let log = if cli.dry_run {
                let runner = DryRunRunner::new();
                execute_rollback_streaming(
                    &runner,
                    &btrfs_top,
                    &snapshot_id,
                    "rollback",
                    &mut on_progress,
                )?
            } else {
                let runner = SystemRunner;
                execute_rollback_streaming(
                    &runner,
                    &btrfs_top,
                    &snapshot_id,
                    "rollback",
                    &mut on_progress,
                )?
            };
            println!(
                "Rollback finished ({}, {} operations).",
                if cli.dry_run { "DRY-RUN" } else { "LIVE" },
                log.len()
            );
        }
    }

    Ok(())
}

#[cfg(feature = "gui")]
fn stage_index_from_percent(pct: f32) -> i32 {
    if pct >= 95.0 {
        5
    } else if pct >= 82.0 {
        3
    } else if pct >= 58.0 {
        2
    } else if pct >= 28.0 {
        1
    } else {
        0
    }
}

#[cfg(feature = "gui")]
fn rebuild_updates_model(ui: &UpdaterWindow, updates: &[PackageUpdate], filter: &str) {
    let kernel_count = updates.iter().filter(|u| u.is_kernel).count() as i32;
    ui.set_total_updates_count(updates.len() as i32);
    ui.set_kernel_updates_count(kernel_count);

    let items: Vec<UpdateItem> = updates
        .iter()
        .filter(|u| match filter {
            "Kernel" => u.is_kernel,
            "Apps" => !u.is_kernel,
            _ => true,
        })
        .map(|u| UpdateItem {
            name: u.name.clone().into(),
            old_version: u.old_version.clone().into(),
            new_version: u.new_version.clone().into(),
            category: if u.is_kernel {
                "KERNEL / CORE".into()
            } else {
                "APPLICATION".into()
            },
            is_kernel: u.is_kernel,
        })
        .collect();
    ui.set_visible_updates(slint::ModelRc::new(slint::VecModel::from(items)));
}

#[cfg(feature = "gui")]
fn run_gui(dry_run: bool) -> Result<()> {
    let ui = UpdaterWindow::new()?;
    let _ = slint::set_xdg_app_id("zenith-updater");
    let cfg = UpdaterConfig::default();

    let pkg_count = count_installed_packages(Path::new("/var/lib/pacman/local"));
    ui.set_pkg_count(format!("{pkg_count} Arch packages").into());
    ui.set_dry_run_mode(dry_run);
    refresh_snapshots(&ui, &cfg);

    let cached_updates: Arc<Mutex<Vec<PackageUpdate>>> = Arc::new(Mutex::new(Vec::new()));

    // Filter displayed updates by category
    {
        let ui_weak = ui.as_weak();
        let cache = cached_updates.clone();
        ui.on_filter_updates(move |filter| {
            if let Some(ui) = ui_weak.upgrade()
                && let Ok(guard) = cache.lock()
            {
                rebuild_updates_model(&ui, &guard, &filter);
            }
        });
    }

    // Background update check
    let ui_weak = ui.as_weak();
    let cache_check = cached_updates.clone();
    ui.on_check_updates(move || {
        let Some(ui) = ui_weak.upgrade() else {
            return;
        };
        if ui.get_is_busy() {
            return;
        }
        ui.set_is_busy(true);
        ui.set_active_stage("Checking Repositories".into());
        ui.set_progress_percent(25.0);
        ui.set_status_banner("Querying Arch & CachyOS repositories...".into());

        let worker_ui = ui.as_weak();
        let cache_store = cache_check.clone();
        std::thread::spawn(move || {
            let updates = check_pending_updates(&SystemRunner);
            if let Ok(mut guard) = cache_store.lock() {
                *guard = updates.clone();
            }
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = worker_ui.upgrade() {
                    ui.set_is_busy(false);
                    ui.set_progress_percent(100.0);
                    ui.set_active_stage("Idle".into());
                    let filter = ui.get_update_filter().to_string();
                    rebuild_updates_model(&ui, &updates, &filter);
                    if updates.is_empty() {
                        ui.set_updates_empty_hint(
                            "System is up to date (0 pending updates found).".into(),
                        );
                        ui.set_status_banner("Update check completed: 0 pending updates.".into());
                    } else {
                        ui.set_status_banner(
                            format!("{} updates ready for transactional upgrade.", updates.len())
                                .into(),
                        );
                    }
                }
            });
        });
    });

    // Background manual snapshot with custom label
    let ui_weak = ui.as_weak();
    let cfg_snap = cfg.clone();
    ui.on_create_manual_snapshot(move |label_raw| {
        let Some(ui) = ui_weak.upgrade() else {
            return;
        };
        if ui.get_is_busy() {
            return;
        }
        let clean_label: String = label_raw
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        let label = if clean_label.is_empty() {
            "manual".to_string()
        } else {
            clean_label
        };
        let dry = ui.get_dry_run_mode();
        ui.set_is_busy(true);
        ui.set_active_stage("Creating Snapshot".into());
        ui.set_progress_percent(40.0);

        let worker_ui = ui.as_weak();
        let cfg_clone = cfg_snap.clone();
        std::thread::spawn(move || {
            let res: Result<String> = if dry {
                btrfs::create_snapshot(
                    &DryRunRunner::new(),
                    &cfg_clone.root_subvol,
                    &cfg_clone.snapshots_dir,
                    SnapshotKind::Manual,
                    &label,
                    true,
                )
                .map(|s| s.id)
                .map_err(Into::into)
            } else if is_effective_root() {
                btrfs::create_snapshot(
                    &SystemRunner,
                    &cfg_clone.root_subvol,
                    &cfg_clone.snapshots_dir,
                    SnapshotKind::Manual,
                    &label,
                    true,
                )
                .map(|s| s.id)
                .map_err(Into::into)
            } else {
                let spec = CommandSpec::elevated(
                    "/usr/bin/zenith-updater",
                    ["--dry-run", "false", "snapshot", &label],
                );
                SystemRunner
                    .run(&spec)
                    .map(|o| o.stdout.trim().to_string())
                    .map_err(Into::into)
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = worker_ui.upgrade() {
                    ui.set_is_busy(false);
                    ui.set_progress_percent(100.0);
                    ui.set_active_stage("Idle".into());
                    match res {
                        Ok(id) => {
                            ui.set_status_banner(format!("Created recovery point: {id}").into());
                            ui.set_tx_log(
                                format!("Created manual snapshot: {id} (dry-run={dry})").into(),
                            );
                            refresh_snapshots(&ui, &cfg_clone);
                        }
                        Err(e) => {
                            ui.set_status_banner(format!("Snapshot failed: {e}").into());
                            ui.set_tx_log(format!("Snapshot failed: {e}").into());
                        }
                    }
                }
            });
        });
    });

    // Background streaming transactional upgrade with auto-rollback
    let ui_weak = ui.as_weak();
    let cfg_upg = cfg.clone();
    ui.on_run_transactional_upgrade(move || {
        let Some(ui) = ui_weak.upgrade() else {
            return;
        };
        if ui.get_is_busy() {
            return;
        }
        let mut run_cfg = cfg_upg.clone();
        run_cfg.include_aur = ui.get_include_aur();
        run_cfg.auto_rollback_on_failure = ui.get_auto_rollback();
        let dry = ui.get_dry_run_mode();

        ui.set_is_busy(true);
        ui.set_progress_percent(2.0);
        ui.set_active_stage("Starting Transaction".into());
        ui.set_tx_log(String::new().into());

        let worker_ui = ui.as_weak();
        std::thread::spawn(move || {
            let mut log_buf = String::new();
            let mut on_progress = |ev: UpdaterProgress| {
                if !log_buf.is_empty() {
                    log_buf.push('\n');
                }
                log_buf.push_str(&ev.line);
                let ui_step = worker_ui.clone();
                let pct = ev.percent;
                let stage = ev.stage;
                let snap = log_buf.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_step.upgrade() {
                        ui.set_progress_percent(pct);
                        ui.set_pipeline_stage_index(stage_index_from_percent(pct));
                        ui.set_active_stage(stage.into());
                        ui.set_tx_log(snap.into());
                    }
                });
            };

            let res: Result<String> = if dry {
                run_transactional_upgrade_streaming(
                    &DryRunRunner::new(),
                    &run_cfg,
                    true,
                    &mut on_progress,
                )
                .map(|r| {
                    if r.auto_rolled_back {
                        format!(
                            "Upgrade failed and auto-rolled back to {}",
                            r.pre_snapshot.id
                        )
                    } else {
                        format!(
                            "Transactional upgrade finished (pre: {})",
                            r.pre_snapshot.id
                        )
                    }
                })
                .map_err(Into::into)
            } else if is_effective_root() {
                run_transactional_upgrade_streaming(
                    &SystemRunner,
                    &run_cfg,
                    false,
                    &mut on_progress,
                )
                .map(|r| {
                    if r.auto_rolled_back {
                        format!(
                            "Upgrade failed and auto-rolled back to {}",
                            r.pre_snapshot.id
                        )
                    } else {
                        format!(
                            "Transactional upgrade finished (pre: {})",
                            r.pre_snapshot.id
                        )
                    }
                })
                .map_err(Into::into)
            } else {
                let aur_arg = if run_cfg.include_aur { "true" } else { "false" };
                let rb_arg = if run_cfg.auto_rollback_on_failure {
                    "true"
                } else {
                    "false"
                };
                let spec = CommandSpec::elevated(
                    "/usr/bin/zenith-updater",
                    [
                        "--dry-run",
                        "false",
                        "upgrade",
                        "--aur",
                        aur_arg,
                        "--auto-rollback",
                        rb_arg,
                    ],
                );
                let mut stream_cb = |sl: StreamLine| {
                    on_progress(UpdaterProgress {
                        stage: "Live Transactional Upgrade".into(),
                        percent: 55.0,
                        line: sl.line,
                        is_stderr: sl.is_stderr,
                    });
                };
                SystemRunner
                    .run_streaming(&spec, &mut stream_cb)
                    .map(|_| "Live transactional Btrfs upgrade completed cleanly.".to_string())
                    .map_err(Into::into)
            };

            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = worker_ui.upgrade() {
                    ui.set_is_busy(false);
                    match res {
                        Ok(summary) => {
                            ui.set_progress_percent(100.0);
                            ui.set_pipeline_stage_index(5);
                            ui.set_active_stage("Complete".into());
                            ui.set_status_banner(summary.into());
                            refresh_snapshots(&ui, &run_cfg);
                        }
                        Err(e) => {
                            ui.set_active_stage("Failed".into());
                            ui.set_status_banner(format!("Upgrade failed: {e}").into());
                        }
                    }
                }
            });
        });
    });

    // Background 1-click snapshot rollback from card
    let ui_weak = ui.as_weak();
    let cfg_rb = cfg.clone();
    ui.on_rollback_snapshot(move |target_raw| {
        let Some(ui) = ui_weak.upgrade() else {
            return;
        };
        if ui.get_is_busy() {
            return;
        }
        let target = target_raw.to_string();
        if target.trim().is_empty() {
            ui.set_status_banner("Select a snapshot before triggering rollback.".into());
            return;
        }
        let dry = ui.get_dry_run_mode();
        let top = cfg_rb.btrfs_top_mount.clone();
        ui.set_is_busy(true);
        ui.set_progress_percent(15.0);
        ui.set_active_stage("Btrfs Rollback".into());
        ui.set_tx_log(String::new().into());

        let worker_ui = ui.as_weak();
        std::thread::spawn(move || {
            let mut log_buf = String::new();
            let mut on_progress = |ev: UpdaterProgress| {
                if !log_buf.is_empty() {
                    log_buf.push('\n');
                }
                log_buf.push_str(&ev.line);
                let ui_step = worker_ui.clone();
                let pct = ev.percent;
                let snap = log_buf.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_step.upgrade() {
                        ui.set_progress_percent(pct);
                        ui.set_tx_log(snap.into());
                    }
                });
            };
            let res: Result<usize> = if dry {
                execute_rollback_streaming(
                    &DryRunRunner::new(),
                    &top,
                    &target,
                    "gui-rollback",
                    &mut on_progress,
                )
                .map(|steps| steps.len())
                .map_err(Into::into)
            } else if is_effective_root() {
                execute_rollback_streaming(
                    &SystemRunner,
                    &top,
                    &target,
                    "gui-rollback",
                    &mut on_progress,
                )
                .map(|steps| steps.len())
                .map_err(Into::into)
            } else {
                let spec = CommandSpec::elevated(
                    "/usr/bin/zenith-updater",
                    [
                        "--dry-run",
                        "false",
                        "rollback",
                        &target,
                        "--btrfs-top",
                        &top,
                    ],
                );
                let mut stream_cb = |sl: StreamLine| {
                    on_progress(UpdaterProgress {
                        stage: "Btrfs Rollback".into(),
                        percent: 60.0,
                        line: sl.line,
                        is_stderr: sl.is_stderr,
                    });
                };
                SystemRunner
                    .run_streaming(&spec, &mut stream_cb)
                    .map(|_| 1)
                    .map_err(Into::into)
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = worker_ui.upgrade() {
                    ui.set_is_busy(false);
                    ui.set_progress_percent(100.0);
                    match res {
                        Ok(ops) => {
                            ui.set_active_stage("Rollback Complete".into());
                            ui.set_status_banner(
                                format!(
                                    "Rollback to `{target}` finished ({ops} ops, dry-run={dry})."
                                )
                                .into(),
                            );
                        }
                        Err(e) => {
                            ui.set_active_stage("Rollback Failed".into());
                            ui.set_status_banner(format!("Rollback failed: {e}").into());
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
fn refresh_snapshots(ui: &UpdaterWindow, cfg: &UpdaterConfig) {
    let snaps = btrfs::list_snapshots(&cfg.snapshots_dir).unwrap_or_default();
    let items: Vec<SnapshotItem> = snaps
        .iter()
        .map(|s| SnapshotItem {
            id: s.id.clone().into(),
            kind: match s.kind {
                SnapshotKind::PreUpgrade => "PRE-UPGRADE".into(),
                SnapshotKind::PostUpgrade => "POST-UPGRADE".into(),
                SnapshotKind::Manual => "MANUAL".into(),
                SnapshotKind::PreRollback => "PRE-ROLLBACK".into(),
            },
            detail: format!(
                "Read-only Btrfs snapshot at {} • Limine bootable",
                s.path.display()
            )
            .into(),
        })
        .collect();
    ui.set_snapshots(slint::ModelRc::new(slint::VecModel::from(items)));
}
