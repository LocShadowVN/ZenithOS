// SPDX-License-Identifier: GPL-3.0-only
mod bundles;

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use bundles::{
    APP_CATALOG, BundleId, build_custom_setup_commands, build_setup_commands,
    execute_setup_streaming, is_package_installed,
};
use clap::{Parser, Subcommand};
use zenith_core::exec::{DryRunRunner, SystemRunner};
use zenith_core::hardware::HardwareProfile;
use zenith_core::isolation::IsolationReport;

#[cfg(feature = "gui")]
slint::include_modules!();

#[derive(Debug, Parser)]
#[command(
    name = "zenith-welcome",
    about = "ZenithOS Hub, Categorized App Center & 1-Click Stack Setup"
)]
struct Cli {
    /// Respect `~/.config/zenith/welcome-dismissed` and exit quietly if dismissed.
    #[arg(long)]
    autostart: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Print available software stacks tailored to detected hardware.
    List,
    /// Install one or more bundles (`gaming`, `daily`, `dev`, `creator`).
    Install {
        bundles: Vec<String>,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        flathub: bool,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        scx: bool,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        dry_run: bool,
    },
}

fn dismissed_flag_path() -> PathBuf {
    let base = env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let home = env::var("HOME").unwrap_or_else(|_| "/tmp".into());
            PathBuf::from(home).join(".config")
        });
    base.join("zenith").join("welcome-dismissed")
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let hw = HardwareProfile::detect();

    if cli.autostart && dismissed_flag_path().exists() {
        return Ok(());
    }

    if let Some(cmd) = cli.command {
        match cmd {
            Commands::List => {
                println!("=== ZenithOS 1-Click Software Bundles ===");
                for b in [
                    BundleId::Daily,
                    BundleId::Gaming,
                    BundleId::Developer,
                    BundleId::Creator,
                ] {
                    println!("  {}: {}", b.title(), b.packages(&hw).join(", "));
                }
            }
            Commands::Install {
                bundles,
                flathub,
                scx,
                dry_run,
            } => {
                let parsed: Vec<BundleId> =
                    bundles.iter().filter_map(|s| BundleId::parse(s)).collect();
                let cmds = build_setup_commands(&parsed, flathub, scx, &hw);
                let mut log = |pct: f32, line: String| {
                    println!("{pct:5.1}% {line}");
                };
                if dry_run {
                    execute_setup_streaming(&DryRunRunner::new(), &cmds, &mut log)?;
                } else {
                    execute_setup_streaming(&SystemRunner, &cmds, &mut log)?;
                }
            }
        }
        return Ok(());
    }

    #[cfg(feature = "gui")]
    {
        run_gui(hw)?;
        Ok(())
    }

    #[cfg(not(feature = "gui"))]
    {
        eprintln!("Built without `gui` feature. Run `zenith-welcome list`.");
        Ok(())
    }
}

#[cfg(feature = "gui")]
fn rebuild_catalog_model(
    ui: &WelcomeWindow,
    selected_pkgs: &HashSet<String>,
    category: &str,
    query: &str,
) {
    let alpm_dir = Path::new("/var/lib/pacman/local");
    let q = query.trim().to_ascii_lowercase();
    let mut items = Vec::new();
    for app in APP_CATALOG {
        if category != "All" && !app.category.eq_ignore_ascii_case(category) {
            continue;
        }
        if !q.is_empty()
            && !app.name.to_ascii_lowercase().contains(&q)
            && !app.pkg.to_ascii_lowercase().contains(&q)
            && !app.description.to_ascii_lowercase().contains(&q)
            && !app.category.to_ascii_lowercase().contains(&q)
        {
            continue;
        }
        let installed = is_package_installed(alpm_dir, app.pkg);
        let selected = !installed && selected_pkgs.contains(app.pkg);
        items.push(AppItem {
            pkg: app.pkg.into(),
            name: app.name.into(),
            category: app.category.into(),
            description: app.description.into(),
            source: app.source.into(),
            installed,
            selected,
        });
    }
    ui.set_visible_apps(slint::ModelRc::new(slint::VecModel::from(items)));
    ui.set_queued_count(selected_pkgs.len() as i32);
}

#[cfg(feature = "gui")]
fn run_gui(hw: HardwareProfile) -> Result<()> {
    let ui = WelcomeWindow::new()?;
    let _ = slint::set_xdg_app_id("zenith-welcome");
    let iso = IsolationReport::probe();

    let gpus = if hw.gpus.is_empty() {
        "Generic Display".to_string()
    } else {
        hw.gpus
            .iter()
            .map(|g| g.display_name())
            .collect::<Vec<_>>()
            .join(" + ")
    };
    ui.set_hw_banner(
        format!(
            "{} ({})  •  {}  •  {} MiB RAM",
            hw.cpu_model,
            hw.isa_level.as_str(),
            gpus,
            hw.total_ram_mib
        )
        .into(),
    );
    ui.set_isolation_banner(
        format!(
            "Kernel: {}  •  Rust Isolation: {}%  •  Recommended sched_ext: {}",
            iso.kernel_release,
            iso.score_percent,
            hw.recommended_scx_scheduler()
        )
        .into(),
    );
    ui.set_isolation_score(i32::from(iso.score_percent));
    ui.set_kernel_name(iso.kernel_release.clone().into());
    ui.set_scx_name(
        iso.sched_ext_ops
            .clone()
            .unwrap_or_else(|| hw.recommended_scx_scheduler().to_string())
            .into(),
    );
    ui.set_show_on_startup(!dismissed_flag_path().exists());

    let selected_pkgs: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    if let Ok(guard) = selected_pkgs.lock() {
        rebuild_catalog_model(&ui, &guard, "All", "");
    }

    // Filter App Center by category and search query
    {
        let ui_weak = ui.as_weak();
        let sel = selected_pkgs.clone();
        ui.on_filter_catalog(move |cat, q| {
            if let Some(ui) = ui_weak.upgrade()
                && let Ok(guard) = sel.lock()
            {
                rebuild_catalog_model(&ui, &guard, &cat, &q);
            }
        });
    }

    // Toggle individual app in queue
    {
        let ui_weak = ui.as_weak();
        let sel = selected_pkgs.clone();
        ui.on_toggle_app_selection(move |pkg| {
            let pkg_str = pkg.to_string();
            if let Ok(mut set) = sel.lock() {
                if !set.remove(&pkg_str) {
                    set.insert(pkg_str);
                }
                if let Some(ui) = ui_weak.upgrade() {
                    let cat = ui.get_selected_category().to_string();
                    let q = ui.get_search_query().to_string();
                    rebuild_catalog_model(&ui, &set, &cat, &q);
                }
            }
        });
    }

    // 1-Click Stack Preset button from Home Overview
    {
        let ui_weak = ui.as_weak();
        let sel = selected_pkgs.clone();
        let hw_preset = hw.clone();
        ui.on_queue_stack_preset(move |bundle_key| {
            let alpm_dir = Path::new("/var/lib/pacman/local");
            let category = match bundle_key.as_str() {
                "daily" => "Daily",
                "gaming" => "Gaming",
                "dev" => "Developer",
                "creator" => "Creative",
                _ => "All",
            };
            if let Ok(mut set) = sel.lock() {
                if let Some(bundle) = BundleId::parse(&bundle_key) {
                    for pkg in bundle.packages(&hw_preset) {
                        if !is_package_installed(alpm_dir, pkg) {
                            set.insert(pkg.to_string());
                        }
                    }
                }
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_selected_category(category.into());
                    let q = ui.get_search_query().to_string();
                    rebuild_catalog_model(&ui, &set, category, &q);
                }
            }
        });
    }

    // Clear queued apps
    {
        let ui_weak = ui.as_weak();
        let sel = selected_pkgs.clone();
        ui.on_clear_queue(move || {
            if let Ok(mut set) = sel.lock() {
                set.clear();
                if let Some(ui) = ui_weak.upgrade() {
                    let cat = ui.get_selected_category().to_string();
                    let q = ui.get_search_query().to_string();
                    rebuild_catalog_model(&ui, &set, &cat, &q);
                }
            }
        });
    }

    ui.on_toggle_autostart(|show| {
        let path = dismissed_flag_path();
        if show {
            let _ = fs::remove_file(path);
        } else {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(path, "dismissed\n");
        }
    });

    ui.on_open_installer(|| {
        let _ = Command::new("zenith-installer")
            .args(["--dry-run", "false"])
            .spawn();
    });
    ui.on_open_control(|| {
        let _ = Command::new("zenith-control").spawn();
    });
    ui.on_open_updater(|| {
        let _ = Command::new("zenith-updater")
            .args(["--gui", "--dry-run", "false"])
            .spawn();
    });
    ui.on_open_kde_settings(|| {
        let _ = Command::new("systemsettings").spawn();
    });

    let ui_weak = ui.as_weak();
    let sel_apply = selected_pkgs.clone();
    ui.on_apply_setup(move || {
        let Some(ui) = ui_weak.upgrade() else {
            return;
        };
        if ui.get_is_busy() {
            return;
        }
        let mut queued: Vec<String> = sel_apply
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default();
        queued.sort();

        let flathub = ui.get_enable_flathub();
        let scx = ui.get_enable_scx();
        let cachy_repo = ui.get_enable_cachy_repo();
        let drivers = ui.get_install_drivers();
        let dry = ui.get_dry_run_mode();

        let mut cmds = build_custom_setup_commands(&queued, &[], flathub, scx, &hw);
        if cachy_repo {
            cmds.insert(
                0,
                zenith_core::exec::CommandSpec::elevated(
                    "/usr/bin/zenith-hwd",
                    ["cachyos-repo", "enable"],
                ),
            );
        }
        if drivers {
            cmds.push(zenith_core::exec::CommandSpec::elevated(
                "/usr/bin/zenith-hwd",
                ["drivers", "--install"],
            ));
        }
        if cmds.is_empty() {
            ui.set_status_text("Queue at least one app or enable a system option first.".into());
            return;
        }

        ui.set_is_busy(true);
        ui.set_progress_percent(5.0);
        ui.set_status_text(
            format!("Applying {} ZenithOS setup operation(s)...", cmds.len()).into(),
        );
        ui.set_output_log(String::new().into());

        let worker_ui = ui.as_weak();
        let sel_after = sel_apply.clone();
        std::thread::spawn(move || {
            let mut buf = String::new();
            let mut on_progress = |pct: f32, line: String| {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(&line);
                let handle = worker_ui.clone();
                let snap = buf.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = handle.upgrade() {
                        ui.set_progress_percent(pct);
                        ui.set_output_log(snap.into());
                    }
                });
            };

            let res = if dry {
                execute_setup_streaming(&DryRunRunner::new(), &cmds, &mut on_progress)
            } else {
                execute_setup_streaming(&SystemRunner, &cmds, &mut on_progress)
            };

            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = worker_ui.upgrade() {
                    ui.set_is_busy(false);
                    match res {
                        Ok(n) => {
                            if !dry && let Ok(mut set) = sel_after.lock() {
                                set.clear();
                                let cat = ui.get_selected_category().to_string();
                                let q = ui.get_search_query().to_string();
                                rebuild_catalog_model(&ui, &set, &cat, &q);
                            }
                            ui.set_progress_percent(100.0);
                            ui.set_status_text(
                                format!("Finished {n} setup operations cleanly.").into(),
                            );
                        }
                        Err(e) => {
                            ui.set_status_text(format!("Setup failed: {e}").into());
                        }
                    }
                }
            });
        });
    });

    ui.run()?;
    Ok(())
}
