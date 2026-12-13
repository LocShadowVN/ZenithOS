#!/usr/bin/env bash
# shellcheck disable=SC2034

iso_name="zenithos"
iso_label="ZENITH_$(date --date="@${SOURCE_DATE_EPOCH:-$(date +%s)}" +%Y%m)"
iso_publisher="ZenithOS <https://github.com/LocShadowVN/ZenithOS>"
iso_application="ZenithOS Live/Install ISO (Arch + Hybrid Rust + Btrfs + KDE Plasma 6)"
iso_version="$(date --date="@${SOURCE_DATE_EPOCH:-$(date +%s)}" +%Y.%m.%d)"
install_dir="arch"
buildmodes=('iso')
bootmodes=(
  'bios.syslinux'
  'uefi.systemd-boot'
)
arch="x86_64"
pacman_conf="pacman.conf"
airootfs_image_type="squashfs"
airootfs_image_tool_options=('-comp' 'zstd' '-Xcompression-level' '12' '-b' '1M')
bootstrap_tarball_compression=('zstd' '-c' '-T0' '--auto-threads=logical' '-6')
file_permissions=(
  ["/etc/sudoers.d/10-zenith-live"]="0:0:440"
  ["/usr/bin/zenith-installer"]="0:0:755"
  ["/usr/bin/zenith-updater"]="0:0:755"
  ["/usr/bin/zenith-hwd"]="0:0:755"
  ["/usr/bin/zenith-control"]="0:0:755"
  ["/usr/bin/zenith-welcome"]="0:0:755"
  ["/usr/bin/scx-zenith"]="0:0:755"
  ["/usr/bin/zenith-ebpf-guard"]="0:0:755"
  ["/usr/bin/zenith-ublk"]="0:0:755"
  ["/usr/local/bin/zenith-rust-userland-check"]="0:0:755"
  ["/usr/local/bin/zenith-live-init"]="0:0:755"
  ["/usr/local/bin/zenith-plasma-probe"]="0:0:755"
  ["/usr/local/bin/zenith-terminal"]="0:0:755"
)
