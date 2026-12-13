// SPDX-License-Identifier: GPL-3.0-only
//! `zenith-ebpf-lsm` — Pure-Rust Linux eBPF LSM security sandbox for ZenithOS.
//!
//! Uses verified Linux kernel `bpf_d_path()` on `CONFIG_SECURITY_PATH` LSM hooks
//! (`path_truncate`, `path_unlink`, `path_rmdir`) plus `kernel_module_request` to
//! resolve real canonical VFS paths directly from trusted kernel `struct path *`
//! pointers — zero brittle struct-offset guessing, 100% portable across Linux 6.12–6.18+.
//!
//! Protected OS surfaces:
//! - `/.snapshots` (Btrfs transactional rollback integrity)
//! - `/boot/limine.conf` (bootloader integrity)
//! - `/etc/sudoers` & `/etc/sudoers.d` (privilege escalation guard)
//! - `/usr/lib/zenith` (signed system eBPF & isolation assets)
//! - Dynamic kernel module autoloading (`kernel_module_request`)
//!
//! Build target: `bpfel-unknown-none` using `cargo +nightly` + `bpf-linker`.

#![no_std]
#![no_main]

use aya_ebpf::{
    bindings::path as kernel_path,
    cty::c_char,
    helpers::{bpf_d_path, bpf_probe_read_kernel_str_bytes},
    macros::{lsm, map},
    maps::{Array, RingBuf},
    programs::LsmContext,
    EbpfContext,
};
use zenith_ebpf_common::{
    match_policy_table, LsmAuditEvent, LsmHookKind, PolicyConfig, ProtectedPrefix,
    MAX_AUDIT_PATH_LEN, MAX_PROTECTED_PREFIXES, PREFIX_ALLOW_ROOT_UPDATER, PREFIX_PROTECT_UNLINK,
    PREFIX_PROTECT_WRITE,
};

const EPERM: i32 = -1;

/// Global policy flags pushed from `zenith-ebpf-guard`.
#[map]
static POLICY_CONFIG: Array<PolicyConfig> = Array::with_max_entries(1, 0);

/// Protected path prefix table (`/.snapshots`, `/boot/limine.conf`, `/etc/sudoers`, ...).
#[map]
static PROTECTED_PREFIXES: Array<ProtectedPrefix> =
    Array::with_max_entries(MAX_PROTECTED_PREFIXES as u32, 0);

/// Structured security audit events streamed to `zenith-ebpf-guard` in Ring 3.
#[map]
static AUDIT_EVENTS: RingBuf = RingBuf::with_byte_size(256 * 1024, 0);

/// Blocks unauthorized truncation/overwrite of protected files via real `struct path *` + `bpf_d_path`.
/// Kernel signature: `int security_path_truncate(const struct path *path)`
#[lsm(hook = "path_truncate")]
pub fn zenith_path_truncate(ctx: LsmContext) -> i32 {
    match try_path_hook(ctx, LsmHookKind::PathTruncate, PREFIX_PROTECT_WRITE) {
        Ok(ret) => ret,
        Err(_) => 0,
    }
}

/// Blocks destructive deletion inside protected directories (`/.snapshots`, `/etc/sudoers.d`, ...).
/// Kernel signature: `int security_path_unlink(const struct path *dir, struct dentry *dentry)`
#[lsm(hook = "path_unlink")]
pub fn zenith_path_unlink(ctx: LsmContext) -> i32 {
    match try_path_hook(ctx, LsmHookKind::PathUnlink, PREFIX_PROTECT_UNLINK) {
        Ok(ret) => ret,
        Err(_) => 0,
    }
}

/// Blocks directory removal inside protected OS trees (`/.snapshots`, `/usr/lib/zenith`, ...).
/// Kernel signature: `int security_path_rmdir(const struct path *dir, struct dentry *dentry)`
#[lsm(hook = "path_rmdir")]
pub fn zenith_path_rmdir(ctx: LsmContext) -> i32 {
    match try_path_hook(ctx, LsmHookKind::PathRmdir, PREFIX_PROTECT_UNLINK) {
        Ok(ret) => ret,
        Err(_) => 0,
    }
}

/// Restricts dynamic Ring 0 kernel module autoloading when `FLAG_BLOCK_UNSIGNED_KMODS` is set.
/// Kernel signature: `int security_kernel_module_request(char *kmod_name)`
#[lsm(hook = "kernel_module_request")]
pub fn zenith_kernel_module_request(ctx: LsmContext) -> i32 {
    match try_kernel_module_request(ctx) {
        Ok(ret) => ret,
        Err(_) => 0,
    }
}

fn try_path_hook(
    ctx: LsmContext,
    hook: LsmHookKind,
    required_prefix_flag: u32,
) -> Result<i32, i64> {
    let cfg = match POLICY_CONFIG.get(0) {
        Some(c) => *c,
        None => return Ok(0),
    };

    // Trusted BTF pointer: arg(0) is `const struct path *` in path_truncate / path_unlink / path_rmdir.
    let path_ptr: *const kernel_path = unsafe { ctx.arg(0) };
    if path_ptr.is_null() {
        return Ok(0);
    }

    // Stack-allocated 64-byte buffer (verifier-guaranteed ARG_PTR_TO_MEM for `bpf_d_path`).
    let mut path_buf = [0u8; MAX_AUDIT_PATH_LEN];
    let raw_len = unsafe {
        bpf_d_path(
            path_ptr.cast_mut(),
            path_buf.as_mut_ptr() as *mut c_char,
            MAX_AUDIT_PATH_LEN as u32,
        )
    };
    if raw_len <= 1 {
        return Ok(0);
    }

    // `bpf_d_path` returns byte count including trailing NUL byte.
    let mut path_len = (raw_len as usize).saturating_sub(1);
    if path_len > MAX_AUDIT_PATH_LEN {
        path_len = MAX_AUDIT_PATH_LEN;
    }
    let path_bytes = &path_buf[..path_len];

    let count = (cfg.prefix_count as usize).min(MAX_PROTECTED_PREFIXES);
    let mut matched: Option<ProtectedPrefix> = None;

    // Bounded verifier-safe scan over PROTECTED_PREFIXES
    for idx in 0..MAX_PROTECTED_PREFIXES {
        if idx >= count {
            break;
        }
        if let Some(entry) = PROTECTED_PREFIXES.get(idx as u32) {
            if (entry.flags & required_prefix_flag) != 0
                && match_policy_table(path_bytes, core::slice::from_ref(entry), 1).is_some()
            {
                matched = Some(*entry);
                break;
            }
        }
    }

    let Some(rule) = matched else {
        return Ok(0);
    };

    let pid = ctx.pid();
    let uid = ctx.uid();

    // Allow the authenticated ZenithOS transactional updater PID when explicitly authorized
    if (rule.flags & PREFIX_ALLOW_ROOT_UPDATER) != 0
        && uid == 0
        && cfg.trusted_updater_pid != 0
        && pid == cfg.trusted_updater_pid
    {
        return Ok(0);
    }

    let deny = cfg.is_enforcing();
    emit_audit_event(&ctx, pid, uid, hook, deny, rule.hash, &path_buf);

    if deny {
        Ok(EPERM)
    } else {
        Ok(0)
    }
}

fn try_kernel_module_request(ctx: LsmContext) -> Result<i32, i64> {
    let cfg = match POLICY_CONFIG.get(0) {
        Some(c) => *c,
        None => return Ok(0),
    };
    if !cfg.blocks_kmods() {
        return Ok(0);
    }

    let uid = ctx.uid();
    let pid = ctx.pid();
    let kmod_name_ptr: *const u8 = unsafe { ctx.arg::<*const u8>(0) };

    let mut sample = [0u8; MAX_AUDIT_PATH_LEN];
    let _ = unsafe { bpf_probe_read_kernel_str_bytes(kmod_name_ptr, &mut sample) };

    let denied = uid != 0 || (cfg.trusted_updater_pid != 0 && pid != cfg.trusted_updater_pid);
    emit_audit_event(
        &ctx,
        pid,
        uid,
        LsmHookKind::KernelModuleRequest,
        denied && cfg.is_enforcing(),
        0,
        &sample,
    );

    if denied && cfg.is_enforcing() {
        Ok(EPERM)
    } else {
        Ok(0)
    }
}

fn emit_audit_event(
    ctx: &LsmContext,
    pid: u32,
    uid: u32,
    hook: LsmHookKind,
    denied: bool,
    matched_hash: u64,
    path_sample: &[u8; MAX_AUDIT_PATH_LEN],
) {
    if let Some(mut entry) = AUDIT_EVENTS.reserve::<LsmAuditEvent>(0) {
        let mut ev = LsmAuditEvent::zeroed();
        ev.pid = pid;
        ev.uid = uid;
        ev.hook = hook as u32;
        ev.denied = u32::from(denied);
        ev.matched_hash = matched_hash;
        if let Ok(comm) = ctx.command() {
            ev.comm = comm;
        }
        ev.path_sample = *path_sample;
        entry.write(ev);
        entry.submit(0);
    }
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    unsafe { core::hint::unreachable_unchecked() }
}
