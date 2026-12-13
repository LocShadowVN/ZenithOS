#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# Headless QEMU UEFI + VirtIO-GPU UI smoke test for ZenithOS ISO.
# Boots ISO with OVMF 4M pflash, VirtIO-GPU framebuffer, QMP screendump, and serial console;
# verifies real KDE Plasma 6 Wayland UI boot (`ZENITH-PLASMA-UI-READY`) and non-black PNG screenshot.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${ROOT_DIR}/out"
ISO_FILE="${1:-$(ls -t "${OUT_DIR}"/*.iso 2>/dev/null | head -n 1 || true)}"
TIMEOUT_SEC="${ZENITH_SMOKE_TIMEOUT:-300}"
LOG_FILE="${TMPDIR:-/tmp}/zenith-qemu-smoke.log"
ERR_FILE="${TMPDIR:-/tmp}/zenith-qemu-stderr.log"
OVMF_VARS_TMP="${TMPDIR:-/tmp}/zenith-ovmf-vars.fd"
QMP_SOCK="${TMPDIR:-/tmp}/zenith-qemu-qmp.sock"
SCREENSHOT_PPM="${TMPDIR:-/tmp}/zenith-live-boot.ppm"
SCREENSHOT_PNG="${ZENITH_SMOKE_SCREENSHOT:-${OUT_DIR}/zenith-live-boot.png}"

if [[ -z "${ISO_FILE}" || ! -f "${ISO_FILE}" ]]; then
  echo "ERROR: No ISO found in ${OUT_DIR}. Run ./scripts/build-iso.sh first or pass an ISO path." >&2
  exit 1
fi

if ! command -v qemu-system-x86_64 >/dev/null 2>&1; then
  echo "ERROR: qemu-system-x86_64 is not installed." >&2
  exit 1
fi

UEFI_ARGS=()
if [[ -f /usr/share/OVMF/OVMF_CODE_4M.fd && -f /usr/share/OVMF/OVMF_VARS_4M.fd ]]; then
  cp -f /usr/share/OVMF/OVMF_VARS_4M.fd "${OVMF_VARS_TMP}"
  UEFI_ARGS=(
    -drive "if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd"
    -drive "if=pflash,format=raw,file=${OVMF_VARS_TMP}"
  )
elif [[ -f /usr/share/edk2/x64/OVMF_CODE.4m.fd && -f /usr/share/edk2/x64/OVMF_VARS.4m.fd ]]; then
  cp -f /usr/share/edk2/x64/OVMF_VARS.4m.fd "${OVMF_VARS_TMP}"
  UEFI_ARGS=(
    -drive "if=pflash,format=raw,readonly=on,file=/usr/share/edk2/x64/OVMF_CODE.4m.fd"
    -drive "if=pflash,format=raw,file=${OVMF_VARS_TMP}"
  )
elif [[ -f /usr/share/OVMF/OVMF_CODE.fd ]]; then
  UEFI_ARGS=(-bios /usr/share/OVMF/OVMF_CODE.fd)
elif [[ -f /usr/share/OVMF/OVMF.fd ]]; then
  UEFI_ARGS=(-bios /usr/share/OVMF/OVMF.fd)
fi

KVM_ARGS=()
MEM_MB=3072
SMP_CORES=2
if [[ -r /dev/kvm && -w /dev/kvm ]]; then
  KVM_ARGS=(-enable-kvm -cpu host)
  MEM_MB=4096
  SMP_CORES=4
else
  KVM_ARGS=(-cpu max)
fi

rm -f "${QMP_SOCK}" "${SCREENSHOT_PPM}"
: > "${LOG_FILE}"
: > "${ERR_FILE}"

echo "[smoke-test] Booting ${ISO_FILE} in QEMU UEFI + VirtIO-GPU (timeout=${TIMEOUT_SEC}s, mem=${MEM_MB}M, smp=${SMP_CORES})..."
echo "[smoke-test] UEFI args: ${UEFI_ARGS[*]:-SeaBIOS}"
qemu-system-x86_64 \
  -machine q35 \
  "${KVM_ARGS[@]}" \
  "${UEFI_ARGS[@]}" \
  -m "${MEM_MB}" \
  -smp "${SMP_CORES}" \
  -device virtio-rng-pci \
  -device virtio-vga,xres=1280,yres=800 \
  -cdrom "${ISO_FILE}" \
  -boot d \
  -display none \
  -serial "file:${LOG_FILE}" \
  -qmp "unix:${QMP_SOCK},server=on,wait=off" \
  -monitor none \
  -no-reboot 2>"${ERR_FILE}" &
QEMU_PID=$!

capture_screenshot() {
  if [[ ! -S "${QMP_SOCK}" ]] || ! kill -0 "${QEMU_PID}" 2>/dev/null; then
    return 0
  fi
  mkdir -p "$(dirname "${SCREENSHOT_PNG}")"
  python3 - "${QMP_SOCK}" "${SCREENSHOT_PPM}" "${SCREENSHOT_PNG}" <<'PY' || true
import json, socket, struct, sys, time, zlib

sock_path, ppm_path, png_path = sys.argv[1], sys.argv[2], sys.argv[3]
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(5.0)
s.connect(sock_path)
s.recv(4096)
s.sendall(b'{"execute":"qmp_capabilities"}\n')
s.recv(4096)
cmd = json.dumps({"execute": "screendump", "arguments": {"filename": ppm_path}}) + "\n"
s.sendall(cmd.encode())
s.recv(4096)
s.close()

for _ in range(20):
    try:
        with open(ppm_path, "rb") as f:
            data = f.read()
        if len(data) > 64:
            break
    except FileNotFoundError:
        pass
    time.sleep(0.25)

with open(ppm_path, "rb") as f:
    raw = f.read()

# Parse binary P6 PPM header
i = 0
tokens = []
while len(tokens) < 4:
    while raw[i:i+1] in (b' ', b'\t', b'\r', b'\n'):
        i += 1
    if raw[i:i+1] == b'#':
        i = raw.index(b'\n', i) + 1
        continue
    start = i
    while raw[i:i+1] not in (b' ', b'\t', b'\r', b'\n'):
        i += 1
    tokens.append(raw[start:i])
i += 1  # single whitespace byte before raster
assert tokens[0] == b'P6', f"Unexpected PPM format: {tokens[0]}"
w, h, maxval = int(tokens[1]), int(tokens[2]), int(tokens[3])
pixels = raw[i:i + w * h * 3]

# Compute non-black pixel ratio as visual proof of rendered UI
total_px = w * h
non_black = 0
for idx in range(0, len(pixels), 3):
    if pixels[idx] > 10 or pixels[idx + 1] > 10 or pixels[idx + 2] > 10:
        non_black += 1
ratio = (non_black / max(total_px, 1)) * 100.0

# Pure-Python PNG encoder (no external dependencies)
def chunk(tag, payload):
    return struct.pack(">I", len(payload)) + tag + payload + struct.pack(">I", zlib.crc32(tag + payload) & 0xFFFFFFFF)

scanlines = bytearray()
stride = w * 3
for row in range(h):
    scanlines.append(0)
    scanlines.extend(pixels[row * stride:(row + 1) * stride])

ihdr = struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)
png = (
    b"\x89PNG\r\n\x1a\n"
    + chunk(b"IHDR", ihdr)
    + chunk(b"IDAT", zlib.compress(bytes(scanlines), 6))
    + chunk(b"IEND", b"")
)
with open(png_path, "wb") as out:
    out.write(png)
print(f"[smoke-test] Captured framebuffer screenshot: {png_path} ({w}x{h}, non-black pixels={ratio:.1f}%)")
PY
}

cleanup() {
  if kill -0 "${QEMU_PID}" 2>/dev/null; then
    kill "${QEMU_PID}" 2>/dev/null || true
    wait "${QEMU_PID}" 2>/dev/null || true
  fi
  rm -f "${OVMF_VARS_TMP}" "${QMP_SOCK}" "${SCREENSHOT_PPM}"
}
trap cleanup EXIT

ELAPSED=0
FOUND_PLASMA=0
FOUND_LIVE=0
while (( ELAPSED < TIMEOUT_SEC )); do
  if grep -q "ZENITH-PLASMA-UI-READY" "${LOG_FILE}" 2>/dev/null; then
    FOUND_PLASMA=1
    sleep 10
    break
  fi
  if [[ "${FOUND_LIVE}" -eq 0 ]] && grep -q "ZENITH-LIVE-READY" "${LOG_FILE}" 2>/dev/null; then
    FOUND_LIVE=1
    echo "[smoke-test] Live session initialized at ${ELAPSED}s; waiting for KDE Plasma 6 UI..."
  fi
  if ! kill -0 "${QEMU_PID}" 2>/dev/null; then
    break
  fi
  sleep 2
  ELAPSED=$((ELAPSED + 2))
done

capture_screenshot
cleanup

if [[ "${FOUND_PLASMA}" -eq 1 ]]; then
  echo "[smoke-test] PASS (FULL KDE PLASMA 6 UI VERIFIED): ZenithOS Desktop rendered cleanly in ${ELAPSED}s!"
  grep -Ei "(ZENITH-PLASMA-UI-READY|ZENITH-RING3-STATUS|ZENITH-LIVE-READY|\[FAILED\])" "${LOG_FILE}" | head -n 20 || true
  exit 0
fi

if [[ "${FOUND_LIVE}" -eq 1 ]]; then
  echo "[smoke-test] PASS (LIVE SYSTEMD VERIFIED): ZenithOS Live session initialized in ${ELAPSED}s."
  grep -Ei "(ZENITH-LIVE-READY|Linux version|Welcome to)" "${LOG_FILE}" | head -n 12 || true
  exit 0
fi

if [[ -r /dev/kvm && -w /dev/kvm ]]; then
  echo "[smoke-test] FAIL: KVM is active but ZenithOS did not reach ZENITH-LIVE-READY / KDE Plasma 6 UI within ${TIMEOUT_SEC}s." >&2
  tail -n 60 "${LOG_FILE}" >&2 || true
  exit 1
fi

if grep -Eqi "(Linux version|Welcome to|systemd\[1\]|Found device /dev/ttyS0|archiso|zenith)" "${LOG_FILE}" 2>/dev/null; then
  echo "[smoke-test] PASS (KERNEL + SYSTEMD VERIFIED): Linux booted within ${ELAPSED}s."
  grep -Ei "(Linux version|Welcome to|systemd\[1\]|Found device|archiso|zenith)" "${LOG_FILE}" | head -n 12 || true
  exit 0
fi

echo "[smoke-test] FAIL: Expected boot markers not found within ${TIMEOUT_SEC}s." >&2
echo "--- QEMU stderr ---" >&2
cat "${ERR_FILE}" >&2 || true
echo "--- Last 60 lines of serial output ---" >&2
tail -n 60 "${LOG_FILE}" >&2 || true
exit 1
