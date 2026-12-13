# Capability Map: ZenithOS CachyOS-Class Real Desktop

Approved architecture decisions:
1. Build **`linux-zenith`** (CachyOS 6.18 LTS base + BORE scheduler + `CONFIG_RUST=y` + `sched_ext` + `ublk` + `BPF_LSM` + Clang ThinLTO) and bundle it as the **default kernel** in the `[zenith]` repository and Live ISO.
2. Pair ZenithOS's own Rust apps and kernel with **automatic CPU ISA (`x86-64-v3` / `x86-64-v4` / `znver4`) CachyOS repository integration** managed by `zenith-hwd` and `zenith-welcome`/`zenith-control`.
3. Implement all 5 modules cleanly first, verify Rust workspace/eBPF/scripts locally, then build a fresh Live ISO and verify **real KDE Plasma 6 UI boot** locally in QEMU/KVM (screenshot + live markers + NVMe end-to-end install).

| Module id | Responsibility | Depends on |
| :--- | :--- | :--- |
| `live-ui-boot` | Complete KDE Plasma 6 Wayland/SDDM/Polkit packages, clean QEMU `virtio-vga` / `llvmpipe` rendering, autologin `zenith` session, Polkit `pkexec` rules, headless + visual QEMU KVM screenshot smoke test | — |
| `cachy-perf-stack` | `ananicy-cpp` + curated desktop/gaming rules, `irqbalance`, `gamemode`, `mangohud`, `gamescope`, PipeWire low-latency config, CachyOS-grade sysctl/MGLRU/THP/zram/udev I/O tuning, automatic `x86-64-v3`/`v4`/`znver4` CachyOS repo onboarding | — |
| `real-kernel-and-ebpf` | `linux-zenith` PKGBUILD on CachyOS 6.18 LTS + BORE + `CONFIG_RUST=y` + ThinLTO as default ISO/repo kernel; real BTF CO-RE `zenith-ebpf-lsm` reading kernel structs (`struct file`, `struct dentry`, `struct linux_binprm`) via `bpf_d_path`/BTF | — |
| `real-system-apps` | Make `zenith-control` (live Apply profile, `scx` switcher, `ananicy-cpp` toggle, Kernel/Repo Manager), `zenith-hwd` (real daemon + `chwd`-style auto GPU driver installer + CachyOS repo setup), `zenith-welcome`, `zenith-installer`, and `zenith-updater` 100% live via Polkit/Wayland (no preview-only or default dry-run traps) | `cachy-perf-stack`, `real-kernel-and-ebpf` |
| `e2e-install-verify` | Build full Live ISO with `linux-zenith` default kernel, boot in local QEMU/KVM with screenshot proof of KDE Plasma 6 UI + Slint apps, execute real NVMe install and verify installed OS boot | `live-ui-boot`, `real-system-apps` |

**Build order**: `live-ui-boot` → `cachy-perf-stack`, `real-kernel-and-ebpf` → `real-system-apps` → `e2e-install-verify`
