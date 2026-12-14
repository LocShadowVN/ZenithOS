// SPDX-License-Identifier: GPL-3.0-only
//! Software bundle & first-boot task planner for ZenithOS Welcome.

use std::fs;
use std::path::Path;

use zenith_core::Result;
use zenith_core::exec::{CommandRunner, CommandSpec, StreamLine};
use zenith_core::hardware::{GpuVendor, HardwareProfile};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogApp {
    pub pkg: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub description: &'static str,
    pub source: &'static str,
}

pub const APP_CATALOG: &[CatalogApp] = &[
    CatalogApp {
        pkg: "brave-bin",
        name: "Brave Browser",
        category: "Daily",
        description: "Fast, privacy-first Chromium browser with built-in ad & tracker shield.",
        source: "ZenithOS",
    },
    CatalogApp {
        pkg: "firefox",
        name: "Mozilla Firefox",
        category: "Daily",
        description: "Open-source Gecko web browser with strong privacy customization.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "vlc",
        name: "VLC Media Player",
        category: "Daily",
        description: "Universal multimedia player supporting virtually every video and audio codec.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "libreoffice-fresh",
        name: "LibreOffice Suite",
        category: "Daily",
        description: "Complete open-source office suite (Writer, Calc, Impress, Draw).",
        source: "Arch",
    },
    CatalogApp {
        pkg: "okular",
        name: "Okular Document Viewer",
        category: "Daily",
        description: "Fast KDE Plasma PDF, EPUB, and Markdown reader with annotations.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "flatpak",
        name: "Flatpak Runtime",
        category: "Daily",
        description: "Sandboxed universal Linux desktop apps backed by Flathub.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "steam",
        name: "Steam & Proton",
        category: "Gaming",
        description: "Valve PC gaming client with Proton compatibility for Windows titles.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "lutris",
        name: "Lutris Game Manager",
        category: "Gaming",
        description: "Unified game launcher for GOG, Epic Games, Battle.net, and Wine.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "mangohud",
        name: "MangoHud Overlay",
        category: "Gaming",
        description: "Vulkan & OpenGL frame-time graph, FPS counter, and GPU telemetry HUD.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "gamescope",
        name: "Gamescope Compositor",
        category: "Gaming",
        description: "SteamOS micro-compositor for crisp upscaling, FSR, and HDR gaming.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "gamemode",
        name: "Feral GameMode",
        category: "Gaming",
        description: "On-demand CPU governor, I/O priority, and GPU tuning while gaming.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "rustup",
        name: "Rustup Toolchain",
        category: "Developer",
        description: "Official Rust compiler, Cargo, Clippy, and cross-compilation manager.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "neovim",
        name: "Neovim Editor",
        category: "Developer",
        description: "Hyperextensible, ultra-fast Lua-powered modal code editor.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "podman",
        name: "Podman Containers",
        category: "Developer",
        description: "Daemonless, rootless OCI container engine compatible with Docker CLI.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "github-cli",
        name: "GitHub CLI (gh)",
        category: "Developer",
        description: "Manage pull requests, issues, releases, and Actions directly in terminal.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "clang",
        name: "Clang & LLVM",
        category: "Developer",
        description: "Modern C/C++ compiler toolchain, sanitizers, and static analysis.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "obs-studio",
        name: "OBS Studio",
        category: "Creative",
        description: "Professional screen recording, PipeWire capture, and live streaming.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "gimp",
        name: "GIMP Photo Editor",
        category: "Creative",
        description: "Full-featured raster graphics editing, retouching, and composition.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "kdenlive",
        name: "Kdenlive Video Editor",
        category: "Creative",
        description: "KDE multi-track non-linear video editor with hardware acceleration.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "blender",
        name: "Blender 3D Suite",
        category: "Creative",
        description: "Industry-standard 3D modeling, sculpting, animation, and VFX studio.",
        source: "Arch",
    },
    CatalogApp {
        pkg: "ghostty",
        name: "Ghostty Terminal",
        category: "System",
        description: "GPU-accelerated native terminal with automatic Konsole fallback.",
        source: "ZenithOS",
    },
    CatalogApp {
        pkg: "bottom",
        name: "Bottom System Monitor",
        category: "System",
        description: "Memory-safe Rust graphical CPU, RAM, disk, and process monitor (`btm`).",
        source: "Arch",
    },
    CatalogApp {
        pkg: "btrfs-progs",
        name: "Btrfs Utilities",
        category: "System",
        description: "Core filesystem tools for snapshots, zstd compression, and scrubbing.",
        source: "Arch",
    },
];

/// Checks whether a package is installed in the local Arch ALPM database.
pub fn is_package_installed(alpm_local_dir: &Path, pkg: &str) -> bool {
    let prefix = format!("{pkg}-");
    let Ok(entries) = fs::read_dir(alpm_local_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(rest) = name.strip_prefix(&prefix) {
            rest.chars().next().is_some_and(|c| c.is_ascii_digit())
        } else {
            false
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleId {
    Gaming,
    Daily,
    Developer,
    Creator,
}

impl BundleId {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "gaming" | "game" => Some(Self::Gaming),
            "daily" | "essentials" | "browser" => Some(Self::Daily),
            "dev" | "developer" | "rust" => Some(Self::Developer),
            "creator" | "media" | "creative" => Some(Self::Creator),
            _ => None,
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            Self::Gaming => "Gaming & Proton Stack",
            Self::Daily => "Browsers, Codecs & Daily Essentials",
            Self::Developer => "Rust & Systems Developer Workstation",
            Self::Creator => "Creative, Video & Audio Production",
        }
    }

    /// Returns hardware-aware Arch packages for the selected user bundle.
    pub fn packages(&self, hw: &HardwareProfile) -> Vec<&'static str> {
        match self {
            Self::Gaming => {
                let mut pkgs = vec![
                    "steam",
                    "gamemode",
                    "lib32-gamemode",
                    "mangohud",
                    "lib32-mangohud",
                    "gamescope",
                    "lutris",
                    "wine-staging",
                    "vulkan-tools",
                ];
                if hw.has_nvidia() {
                    pkgs.push("lib32-nvidia-utils");
                }
                if hw.gpus.contains(&GpuVendor::Amd) {
                    pkgs.push("lib32-mesa");
                    pkgs.push("lib32-vulkan-radeon");
                }
                if hw.gpus.contains(&GpuVendor::Intel) {
                    pkgs.push("lib32-mesa");
                    pkgs.push("lib32-vulkan-intel");
                }
                pkgs
            }
            Self::Daily => vec![
                "firefox",
                "flatpak",
                "vlc",
                "libreoffice-fresh",
                "okular",
                "gwenview",
                "gst-plugins-good",
                "gst-plugins-bad",
                "gst-plugins-ugly",
                "gst-libav",
            ],
            Self::Developer => vec![
                "rustup",
                "clang",
                "lld",
                "cmake",
                "ninja",
                "gdb",
                "podman",
                "neovim",
                "github-cli",
                "ripgrep",
                "fd",
            ],
            Self::Creator => vec![
                "obs-studio",
                "ffmpeg",
                "gimp",
                "inkscape",
                "kdenlive",
                "pipewire-jack",
                "blender",
            ],
        }
    }
}

/// Builds ordered system commands for both individual App Center packages and 1-click bundles.
pub fn build_custom_setup_commands(
    extra_packages: &[String],
    bundles: &[BundleId],
    enable_flathub: bool,
    enable_scx_service: bool,
    hw: &HardwareProfile,
) -> Vec<CommandSpec> {
    let mut cmds = Vec::new();
    let mut all_pkgs: Vec<String> = Vec::new();
    for pkg in extra_packages {
        let clean = pkg.trim();
        if !clean.is_empty() && !all_pkgs.iter().any(|p| p == clean) {
            all_pkgs.push(clean.to_string());
        }
    }
    for b in bundles {
        for pkg in b.packages(hw) {
            if !all_pkgs.iter().any(|p| p == pkg) {
                all_pkgs.push(pkg.to_string());
            }
        }
    }
    if enable_flathub && !all_pkgs.iter().any(|p| p == "flatpak") {
        all_pkgs.push("flatpak".to_string());
    }

    if !all_pkgs.is_empty() {
        let mut args = vec![
            "-S".to_string(),
            "--needed".to_string(),
            "--noconfirm".to_string(),
        ];
        args.extend(all_pkgs);
        cmds.push(CommandSpec::elevated("/usr/bin/pacman", args));
    }

    if enable_flathub {
        cmds.push(CommandSpec::new(
            "flatpak",
            [
                "remote-add",
                "--if-not-exists",
                "flathub",
                "https://dl.flathub.org/repo/flathub.flatpakrepo",
            ],
        ));
    }

    if enable_scx_service {
        cmds.push(CommandSpec::elevated(
            "/usr/bin/systemctl",
            [
                "enable",
                "--now",
                "zenith-scx.service",
                "ananicy-cpp.service",
            ],
        ));
    }

    cmds
}

/// Builds the ordered system commands to install selected bundles and optional Flathub/sched_ext setup.
pub fn build_setup_commands(
    bundles: &[BundleId],
    enable_flathub: bool,
    enable_scx_service: bool,
    hw: &HardwareProfile,
) -> Vec<CommandSpec> {
    build_custom_setup_commands(&[], bundles, enable_flathub, enable_scx_service, hw)
}

pub fn execute_setup_streaming(
    runner: &dyn CommandRunner,
    cmds: &[CommandSpec],
    on_progress: &mut dyn FnMut(f32, String),
) -> Result<usize> {
    let total = cmds.len().max(1);
    for (idx, cmd) in cmds.iter().enumerate() {
        let pct = ((idx as f32) / (total as f32)) * 100.0;
        on_progress(
            pct,
            format!("[{}/{}] {}", idx + 1, cmds.len(), cmd.display_line()),
        );
        let mut cb = |sl: StreamLine| {
            on_progress(pct, format!("    {}", sl.line));
        };
        runner.run_streaming(cmd, &mut cb)?;
    }
    on_progress(
        100.0,
        format!("Completed {} setup operations cleanly.", cmds.len()),
    );
    Ok(cmds.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenith_core::exec::DryRunRunner;
    use zenith_core::hardware::{CpuVendor, IsaLevel};

    #[test]
    fn builds_gpu_aware_gaming_and_flathub_setup() {
        let hw = HardwareProfile {
            cpu_model: "AMD Ryzen 7".into(),
            cpu_vendor: CpuVendor::Amd,
            cpu_cores: 8,
            isa_level: IsaLevel::X86_64V3,
            gpus: vec![GpuVendor::Amd, GpuVendor::Nvidia],
            total_ram_mib: 16384,
            has_battery: true,
            storage_devices: vec![],
        };
        let cmds = build_setup_commands(&[BundleId::Gaming, BundleId::Daily], true, true, &hw);
        assert_eq!(cmds.len(), 3);
        let pac = cmds[0].display_line();
        assert!(pac.contains("steam"));
        assert!(pac.contains("lib32-nvidia-utils"));
        assert!(pac.contains("lib32-vulkan-radeon"));
        assert!(pac.contains("firefox"));
        assert!(cmds[1].display_line().contains("flathub"));

        let runner = DryRunRunner::new();
        let count = execute_setup_streaming(&runner, &cmds, &mut |_pct, _line| {}).unwrap();
        assert_eq!(count, 3);
    }
}
