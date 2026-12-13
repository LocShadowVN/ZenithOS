#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# Builds ZenithOS Rust binaries, Arch packages, optional linux-zenith BORE/Rust kernel,
# embedded [zenith-local] repo, and bootable KDE Plasma 6 Live ISO.
# Set ZENITH_KERNEL_MODE=prebuilt-cachyos-bore (default, fast) | build-linux-zenith | stock-arch
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK_DIR="${ROOT_DIR}/work"
OUT_DIR="${ROOT_DIR}/out"
PKG_OUT="${ROOT_DIR}/pkg-out"
ISO_PROFILE="${ROOT_DIR}/iso"
KERNEL_MODE="${ZENITH_KERNEL_MODE:-prebuilt-cachyos-bore}"

mkdir -p "${OUT_DIR}" "${PKG_OUT}"

build_via_container() {
  local runtime="$1"
  echo "[1/2] Building ZenithOS packages & Live ISO inside privileged ${runtime} (archlinux:latest, KERNEL_MODE=${KERNEL_MODE})..."
  "${runtime}" run --rm --privileged \
    -e KERNEL_MODE="${KERNEL_MODE}" \
    -e HOST_UID="$(id -u)" \
    -e HOST_GID="$(id -g)" \
    -v "${ROOT_DIR}:/workspace" \
    archlinux:latest \
    bash -euo pipefail -c '
      trap '\''chown -R "${HOST_UID}:${HOST_GID}" /workspace'\'' EXIT
      printf "Server = https://geo.mirror.pkgbuild.com/\$repo/os/\$arch\n" | cat - /etc/pacman.d/mirrorlist > /tmp/mirrorlist.new
      mv /tmp/mirrorlist.new /etc/pacman.d/mirrorlist
      pacman-key --init
      pacman-key --populate archlinux
      pacman -Syu --noconfirm archiso base-devel btrfs-progs rust cargo git pkgconf \
        libxkbcommon wayland libglvnd libxcb mesa fontconfig freetype2

      groupadd -g "${HOST_GID}" builder 2>/dev/null || true
      useradd -m -u "${HOST_UID}" -g "${HOST_GID}" builder 2>/dev/null || useradd -m builder
      chown -R builder:builder /workspace

      su - builder -c "cd /workspace && cargo build --workspace --release --locked"
      install -d /workspace/iso/airootfs/usr/bin
      for bin in zenith-installer zenith-updater zenith-hwd zenith-control zenith-welcome scx-zenith zenith-ebpf-guard zenith-ublk; do
        install -Dm755 "/workspace/target/release/${bin}" "/workspace/iso/airootfs/usr/bin/${bin}"
      done

      for pkg in zenith-core-tools zenith-kde-theme zenith-mirrorlist zenith-keyring; do
        su - builder -c "cd /workspace/packaging/${pkg} && ZENITH_SKIP_CARGO_BUILD=1 makepkg -f -d --noconfirm && cp -f *.pkg.tar.* /workspace/pkg-out/"
      done

      if [[ "${KERNEL_MODE}" == "build-linux-zenith" ]]; then
        pacman -S --noconfirm --needed bc rust-bindgen clang cpio libelf lld llvm openssl pahole perl python rust-src xxhash xz zstd
        su - builder -c "cd /workspace/kernel/linux-zenith && makepkg -f -d --noconfirm && cp -f *.pkg.tar.* /workspace/pkg-out/"
        rm -f /workspace/iso/airootfs/etc/mkinitcpio.d/linux.preset /workspace/iso/airootfs/etc/mkinitcpio.d/linux-cachyos-bore.preset
        sed -i "s/^linux-cachyos-bore-headers$/linux-zenith-headers/; s/^linux-cachyos-bore$/linux-zenith/" /workspace/iso/packages.x86_64
        sed -i "s/vmlinuz-linux-cachyos-bore/vmlinuz-linux-zenith/g; s/initramfs-linux-cachyos-bore.img/initramfs-linux-zenith.img/g" \
          /workspace/iso/efiboot/loader/entries/01-zenith-x86_64-linux.conf \
          /workspace/iso/syslinux/syslinux.cfg
      elif [[ "${KERNEL_MODE}" == "stock-arch" ]]; then
        rm -f /workspace/iso/airootfs/etc/mkinitcpio.d/linux-zenith.preset /workspace/iso/airootfs/etc/mkinitcpio.d/linux-cachyos-bore.preset
        sed -i "/^linux-cachyos-bore-headers$/d; s/^linux-cachyos-bore$/linux/" /workspace/iso/packages.x86_64
        sed -i "s/vmlinuz-linux-cachyos-bore/vmlinuz-linux/g; s/initramfs-linux-cachyos-bore.img/initramfs-linux.img/g" \
          /workspace/iso/efiboot/loader/entries/01-zenith-x86_64-linux.conf \
          /workspace/iso/syslinux/syslinux.cfg
      else
        rm -f /workspace/iso/airootfs/etc/mkinitcpio.d/linux.preset /workspace/iso/airootfs/etc/mkinitcpio.d/linux-zenith.preset
        cat >> /etc/pacman.conf <<EOF

[cachyos]
SigLevel = Optional TrustAll
Server = https://mirror.cachyos.org/repo/\$arch/\$repo
EOF
        pacman -Syw --noconfirm --nodeps --nodeps --cachedir /workspace/pkg-out linux-cachyos-bore linux-cachyos-bore-headers
      fi

      rm -rf /workspace/iso/airootfs/opt/zenith-repo /opt/zenith-repo /workspace/pkg-out/*.sig
      install -d /workspace/iso/airootfs/opt/zenith-repo
      cp -f /workspace/pkg-out/*.pkg.tar.zst /workspace/iso/airootfs/opt/zenith-repo/
      repo-add /workspace/iso/airootfs/opt/zenith-repo/zenith-local.db.tar.gz \
        /workspace/iso/airootfs/opt/zenith-repo/*.pkg.tar.zst
      ln -sfn /workspace/iso/airootfs/opt/zenith-repo /opt/zenith-repo

      rm -rf /workspace/work
      mkarchiso -v -w /workspace/work -o /workspace/out /workspace/iso
    '
}

build_native_arch() {
  echo "[1/2] Building ZenithOS binaries & packages natively on Arch Linux..."
  (cd "${ROOT_DIR}" && cargo build --workspace --release --locked)
  mkdir -p "${ISO_PROFILE}/airootfs/usr/bin"
  for bin in zenith-installer zenith-updater zenith-hwd zenith-control zenith-welcome scx-zenith zenith-ebpf-guard zenith-ublk; do
    install -Dm755 "${ROOT_DIR}/target/release/${bin}" "${ISO_PROFILE}/airootfs/usr/bin/${bin}"
  done
  for pkg in zenith-core-tools zenith-kde-theme zenith-mirrorlist zenith-keyring; do
    (cd "${ROOT_DIR}/packaging/${pkg}" && makepkg -f -d --noconfirm && cp -f ./*.pkg.tar.* "${PKG_OUT}/")
  done
  if [[ "${KERNEL_MODE}" == "build-linux-zenith" ]]; then
    (cd "${ROOT_DIR}/kernel/linux-zenith" && makepkg -f -d --noconfirm && cp -f ./*.pkg.tar.* "${PKG_OUT}/")
  fi
  rm -rf "${ISO_PROFILE}/airootfs/opt/zenith-repo"
  mkdir -p "${ISO_PROFILE}/airootfs/opt/zenith-repo"
  cp -f "${PKG_OUT}"/*.pkg.tar.* "${ISO_PROFILE}/airootfs/opt/zenith-repo/"
  repo-add "${ISO_PROFILE}/airootfs/opt/zenith-repo/zenith-local.db.tar.gz" "${ISO_PROFILE}/airootfs/opt/zenith-repo"/*.pkg.tar.*
  sudo ln -sfn "${ISO_PROFILE}/airootfs/opt/zenith-repo" /opt/zenith-repo
  sudo rm -rf "${WORK_DIR}"
  sudo mkarchiso -v -w "${WORK_DIR}" -o "${OUT_DIR}" "${ISO_PROFILE}"
}

if command -v mkarchiso >/dev/null 2>&1; then
  build_native_arch
elif command -v podman >/dev/null 2>&1; then
  build_via_container podman
elif command -v docker >/dev/null 2>&1; then
  build_via_container docker
else
  echo "Error: mkarchiso not found (non-Arch host) and neither podman nor docker is installed." >&2
  echo "Install podman/docker on Debian/Ubuntu, or run the GitHub Actions ISO workflow." >&2
  exit 1
fi

echo "[2/2] ZenithOS ISO ready in ${OUT_DIR}:"
ls -lh "${OUT_DIR}"/*.iso
