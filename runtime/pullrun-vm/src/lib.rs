// Copyright 2026 Mohammed Boukaba.
// SPDX-License-Identifier: Apache-2.0

#![allow(clippy::doc_lazy_continuation)]

pub mod attach;
pub mod egress;
pub mod ext4;
pub mod network;
pub mod oci_kernel;
pub mod pool;
pub mod snapshot;

#[cfg(target_os = "macos")]
pub mod apple;

#[cfg(target_os = "macos")]
pub use apple::{
    AcquiredVm, AppleVirtError, AppleVirtPool, AppleVirtPoolConfig, DEFAULT_POOL_SIZE,
    DEFAULT_VM_CPUS, DEFAULT_VM_MEM_MIB,
};

pub use attach::VmPersistentHandle;
pub use attach::{
    attach_to_vm, run_session_blocking, spawn_apple_virt_vm, spawn_vm, AppleVirtAttachConfig,
    AppleVirtAttachHandle, AttachError, FrameSink, FrameSource, VmCommand, DEFAULT_VSOCK_PORT,
};
pub use oci_kernel::{OciKernelError, StagedKernel, KERNEL_INITRAMFS_PATH, KERNEL_VMLINUX_PATH};

pub use network::{
    create_slirp_tap, create_tap, create_tap_on_bridge, derive_cidr, ensure_bridge,
    ensure_bridge_named, mac_from_ip, teardown_tap, VmNetError, VmNetwork, BRIDGE_NAME, GATEWAY_IP,
    NETMASK,
};
pub use pool::{PooledVm, VmPool, VmPoolConfig};

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use pullrun_exec::types::{
    Backend, ExecOutput, ExitStatus, SnapshotFidelity, SnapshotInfo, SnapshotNetwork, WorkloadSpec,
    WorkloadStats,
};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tracing::{info, warn};

use pullrun_exec::types::NetworkMode;
use pullrun_exec::{ExecError, Executor, ProcessHandle};
use pullrun_net::{Ipam, NetworkEndpoint, NetworkManager, ProxyNetwork};
use pullrun_oci::cow;
use pullrun_store::{Digest, MmapStore};

use crate::snapshot::FirecrackerApi;

pub use ext4::{
    ext4_path_for, firecracker_config, materialize_ext4_rootfs, Ext4Error, Ext4Options,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmSidecar {
    pub vm_net: VmNetwork,
    pub endpoint: NetworkEndpoint,
    pub tap_name: String,
    /// True for `--net none`: no IP, tap, bridge, or network device.
    #[serde(default)]
    pub network_disabled: bool,
}

#[derive(Debug, Clone)]
pub struct FirecrackerConfig {
    pub firecracker_path: PathBuf,
    pub kernel_path: PathBuf,
    pub rootfs_dir: PathBuf,
    pub jailer_path: Option<PathBuf>,
    pub vcpus: u8,
    pub mem_mib: u32,
    pub size_mb: u64,
}

impl FirecrackerConfig {
    pub fn new(firecracker_path: PathBuf, kernel_path: PathBuf, rootfs_dir: PathBuf) -> Self {
        Self {
            firecracker_path,
            kernel_path,
            rootfs_dir,
            jailer_path: None,
            vcpus: 2,
            mem_mib: 512,
            size_mb: 256,
        }
    }
}

pub struct FirecrackerExecutor {
    config: FirecrackerConfig,
    store: Arc<MmapStore>,
    /// Shared IPAM with the container backend. Firecracker VMs and
    /// runc containers get IPs from the same `10.42.0.0/16` pool, so
    /// they can talk to each other over the bridge.
    ipam: Arc<Ipam>,
    /// Used to start inbound TCP proxy listeners (`0.0.0.0:port` →
    /// `vm_ip:port`) for declared inbound rules.
    proxy: Arc<ProxyNetwork>,
    /// Open fds on `/dev/net/tun`, keyed by workload id. Kept alive to
    /// prevent the kernel from destroying the TAP devices. Held briefly
    /// (insert/remove of a `File` handle + optional `teardown_tap()`), so
    /// the `Mutex` contention is negligible. The inner `File` is `Send` but
    /// not `Sync`, hence `Mutex` rather than `RwLock`.
    tap_fds: Mutex<HashMap<String, File>>,
    /// Long-running slirp4netns child processes, keyed by workload id.
    /// Each child provides userspace NAT for one VM's TAP device. Killed
    /// in `stop()`.
    slirp_children: Mutex<HashMap<String, std::process::Child>>,
    /// Warm VM pool: pre-booted Firecracker VMs for fast allocation.
    /// When set, `create()` attempts to acquire from the pool before
    /// falling back to cold boot.
    pool: Option<Arc<VmPool>>,
    /// Track workload ids that were allocated from the warm pool.
    /// These skip certain cleanup in `stop()` because the pool entry
    /// has already been consumed.
    pool_allocations: Mutex<HashSet<String>>,
    /// Single-flight locks for per-digest ext4 base images.
    base_locks: Mutex<HashMap<Digest, Arc<tokio::sync::Mutex<()>>>>,
    /// Reflink capability of the rootfs filesystem. Without reflink a
    /// shared base would only add one more full copy, so ext4 hosts
    /// keep building each VM's image directly.
    cow_mode: cow::CowMode,
}

impl FirecrackerExecutor {
    pub fn new(
        config: FirecrackerConfig,
        store: Arc<MmapStore>,
        ipam: Arc<Ipam>,
        proxy: Arc<ProxyNetwork>,
    ) -> Self {
        let cow_mode = cow::probe(&config.rootfs_dir);
        Self {
            config,
            store,
            ipam,
            proxy,
            tap_fds: Mutex::new(HashMap::new()),
            slirp_children: Mutex::new(HashMap::new()),
            pool: None,
            pool_allocations: Mutex::new(HashSet::new()),
            base_locks: Mutex::new(HashMap::new()),
            cow_mode,
        }
    }

    pub fn with_pool(mut self, pool: Arc<VmPool>) -> Self {
        self.pool = Some(pool);
        self
    }

    fn vm_dir(&self, id: &str) -> PathBuf {
        self.config.rootfs_dir.join(id)
    }

    /// Public accessor: where the sidecar file for a given VM id lives.
    /// `RuntimeService` uses this to detect whether a given workload id
    /// belongs to the VM backend (and route `stop()` / `status()` to it).
    pub fn sidecar_path_for(&self, id: &str) -> PathBuf {
        self.vm_dir(id).join("network.json")
    }

    async fn check_firecracker(&self) -> Result<(), ExecError> {
        let output = Command::new(&self.config.firecracker_path)
            .arg("--version")
            .output()
            .await
            .map_err(|e| {
                ExecError::BackendNotAvailable(format!(
                    "firecracker not found at {}: {e}",
                    self.config.firecracker_path.display()
                ))
            })?;

        if !output.status.success() {
            return Err(ExecError::BackendNotAvailable(
                "firecracker returned non-zero".into(),
            ));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        info!(version = %stdout.trim(), "firecracker found");
        Ok(())
    }

    fn tap_name_for(&self, id: &str) -> String {
        // Linux tap names max out at 15 chars. Use a stable prefix and a
        // hash of the id so we don't collide.
        use sha2::{Digest, Sha256};
        let h = Sha256::digest(id.as_bytes());
        let suffix = format!("{:02x}{:02x}{:02x}{:02x}", h[0], h[1], h[2], h[3]);
        format!("tap-{suffix}")
    }

    fn ext4_base_path(&self, digest: &Digest) -> PathBuf {
        self.config
            .rootfs_dir
            .join("bases")
            .join(format!("{}.ext4", digest.as_hex()))
    }

    /// Build (once) the flattened ext4 image for `digest`.
    async fn ensure_ext4_base(&self, digest: &Digest) -> Result<PathBuf, ExecError> {
        let base = self.ext4_base_path(digest);
        let ready = PathBuf::from(format!("{}.ready", base.display()));
        if base.is_file() && ready.is_file() {
            return Ok(base);
        }

        let lock = {
            let mut locks = self.base_locks.lock().expect("base_locks poisoned");
            locks
                .entry(*digest)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _guard = lock.lock().await;

        if base.is_file() && ready.is_file() {
            return Ok(base);
        }

        let bases_dir = self.config.rootfs_dir.join("bases");
        std::fs::create_dir_all(&bases_dir)
            .map_err(|e| ExecError::ExecutionFailed(format!("create bases dir: {e}")))?;
        let tmp = bases_dir.join(format!(
            ".tmp-{}-{}.ext4",
            digest.as_hex(),
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        let options = Ext4Options {
            size_mb: self.config.size_mb,
            label: Some("pullrun-base".to_string()),
            env: Vec::new(),
        };
        info!(%digest, path = %base.display(), "building ext4 image base");
        materialize_ext4_rootfs(&self.store, digest, &tmp, options, &[])
            .await
            .map_err(|e| ExecError::ExecutionFailed(format!("ext4 base build: {e}")))?;
        match std::fs::rename(&tmp, &base) {
            Ok(()) => {}
            Err(_) if base.is_file() => {
                let _ = std::fs::remove_file(&tmp);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(ExecError::ExecutionFailed(format!(
                    "install ext4 base: {e}"
                )));
            }
        }
        std::fs::write(&ready, b"v1")
            .map_err(|e| ExecError::ExecutionFailed(format!("write base marker: {e}")))?;
        Ok(base)
    }

    /// Provision this VM's ext4 image as a CoW clone of the base.
    async fn provision_vm_rootfs(
        &self,
        digest: &Digest,
        id: &str,
        init_command: &[String],
        env: &[String],
    ) -> Result<PathBuf, ExecError> {
        let dest = ext4_path_for(&self.config.rootfs_dir, id);
        // A workload command needs its own /init, so it cannot reuse the
        // per-digest base image (which carries the OCI default command).
        if self.cow_mode == cow::CowMode::Copy || !init_command.is_empty() {
            // No reflink: a shared base cannot save bytes, so build the
            // VM image directly (same as the previous behaviour).
            let options = Ext4Options {
                size_mb: self.config.size_mb,
                label: Some(format!("pullrun-{id}")),
                env: env.to_vec(),
            };
            materialize_ext4_rootfs(&self.store, digest, &dest, options, init_command)
                .await
                .map_err(|e| ExecError::ExecutionFailed(format!("ext4 materialization: {e}")))?;
            return Ok(dest);
        }
        let base = self.ensure_ext4_base(digest).await?;
        let dest_for_clone = dest.clone();
        let cloned =
            tokio::task::spawn_blocking(move || cow::try_clone_file(&base, &dest_for_clone))
                .await
                .map_err(|e| ExecError::ExecutionFailed(format!("clone join: {e}")))?
                .map_err(|e| ExecError::ExecutionFailed(format!("clone ext4 base: {e}")))?;
        debug_assert!(dest.is_file());
        let _ = cloned;
        Ok(dest)
    }

    /// Fast path: create a workload from a pre-booted pool VM.
    /// Materializes the workload's ext4 rootfs, hot-swaps it into the
    /// running pool VM via the Firecracker API, and reboots the VM so
    /// it boots with the new rootfs. Returns a `ProcessHandle` with the
    /// pool VM's pre-allocated IP and network info.
    async fn create_from_pool(
        &self,
        spec: WorkloadSpec,
        pooled: crate::pool::PooledVm,
    ) -> Result<ProcessHandle, ExecError> {
        let pool_id = pooled.pool_id().to_string();
        let guest_ip = pooled.guest_ip();
        let vm_dir = self.vm_dir(&spec.id);
        std::fs::create_dir_all(&vm_dir)?;

        // Provision the workload's ext4 rootfs from the image base.
        let env_vec: Vec<String> = spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let ext4_path = self
            .provision_vm_rootfs(&spec.image_root, &spec.id, &spec.command, &env_vec)
            .await?;

        // Hot-swap the rootfs on the running pool VM.
        pooled
            .swap_rootfs(&ext4_path)
            .map_err(|e| ExecError::ExecutionFailed(format!("rootfs hot-swap: {e}")))?;

        // Persist the network sidecar (pool VM's pre-configured network).
        let sidecar = VmSidecar {
            vm_net: pooled.vm_net().clone(),
            endpoint: pooled.endpoint().clone(),
            tap_name: pooled.tap_name().to_string(),
            network_disabled: false,
        };
        let sidecar_path = vm_dir.join("network.json");
        let sidecar_json = serde_json::to_string_pretty(&sidecar)
            .map_err(|e| ExecError::ExecutionFailed(format!("serialize sidecar: {e}")))?;
        std::fs::write(&sidecar_path, sidecar_json)?;

        // Persist the kernel path sidecar if specified.
        if let Some(kp) = &spec.kernel_path {
            let kernel_path_sidecar = vm_dir.join("kernel_path");
            std::fs::write(&kernel_path_sidecar, kp.to_string_lossy().as_bytes())?;
        }

        // Copy the pool VM's console.log for attach streaming.
        let pool_console = pooled.vm_dir().join("console.log");
        let wl_console = vm_dir.join("console.log");
        if pool_console.exists() {
            let _ = std::fs::copy(&pool_console, &wl_console);
        }

        // Reboot the VM so it boots with the new rootfs.
        pooled
            .reboot()
            .map_err(|e| ExecError::ExecutionFailed(format!("reboot: {e}")))?;

        info!(
            id = %spec.id,
            pool_id = %pool_id,
            ip = %guest_ip,
            "workload created from warm pool VM"
        );

        // Track this id as a pool allocation so start() becomes a no-op
        // and stop() skips Firecracker-specific cleanup.
        self.pool_allocations
            .lock()
            .expect("pool_allocations lock poisoned")
            .insert(spec.id.clone());

        // Register proxy listeners for declared inbound rules.
        let _ = self
            .proxy
            .register_endpoint(&spec.id, guest_ip.to_string(), &spec.network_rules)
            .await;

        let handle = ProcessHandle {
            id: spec.id.clone(),
            pid: None,
            internal_ip: Some(guest_ip.to_string()),
            host_ports: vec![],
            gateway: None,
            backend: "vm".to_string(),
            bridge_name: None,
            network_join: None,
        };

        Ok(handle)
    }

    fn is_pool_allocated(&self, id: &str) -> bool {
        self.pool_allocations
            .lock()
            .expect("pool_allocations lock poisoned")
            .contains(id)
    }
}

impl FirecrackerExecutor {
    /// Actual rootfs path for a VM. Restored snapshots keep the drive
    /// path recorded in the snapshot, so a sidecar overrides the
    /// default `<rootfs_dir>/<id>.ext4`.
    fn drive_path_for(&self, id: &str) -> std::path::PathBuf {
        let sidecar = self.vm_dir(id).join("drive_path");
        if let Ok(p) = std::fs::read_to_string(&sidecar) {
            let p = p.trim();
            if !p.is_empty() {
                return std::path::PathBuf::from(p);
            }
        }
        ext4_path_for(&self.config.rootfs_dir, id)
    }
}

/// Copy a VM disk image, preserving holes where the platform supports it.
/// Signal a restored fork's guest that it is a clone.
///
/// Measured constraint: routing a UDP broadcast to the guest's duplicated IP
/// does **not** work — ping to 10.42.0.2 across the fork bridge is 100% loss and
/// a broadcast sendto() returns success while the guest receives nothing. What
/// does work is writing a raw Ethernet frame straight into the fork's tap, which
/// the guest's virtio-net sees as a normal inbound packet. Verified end to end:
/// the in-guest daemon's reseed counter went 0 -> 1 and `/run/pullrun-boot-id`
/// was written.
///
/// The frame is a bare IPv4/UDP datagram carrying `reseed` to port 9999 on the
/// guest's own address, with the guest's MAC as the destination and a made-up
/// source MAC (the guest has no reason to reply).
fn signal_fork_reseed(
    tap: &str,
    guest_mac: &str,
    workload_id: &str,
    fork_bridge: &str,
) -> Result<(), String> {
    let payload_vec = reseed_payload(workload_id, fork_bridge);
    let payload: &[u8] = &payload_vec;
    const SIGNAL_PORT: u16 = 9999;
    const GUEST_IP: [u8; 4] = [10, 42, 0, 2];
    const HOST_IP: [u8; 4] = [10, 42, 249, 1];

    let dst_mac = parse_mac(guest_mac).ok_or_else(|| format!("bad guest mac {guest_mac}"))?;
    let src_mac = [0x02u8, 0x00, 0x00, 0x00, 0x00, 0x02];

    // Ethernet
    let mut frame = Vec::with_capacity(64);
    frame.extend_from_slice(&dst_mac);
    frame.extend_from_slice(&src_mac);
    frame.extend_from_slice(&0x0800u16.to_be_bytes());

    // IPv4 header (no options), checksum computed below.
    // The payload carries the identity this fork must adopt. Derived from the
    // workload id so it is stable for the life of the fork and does not collide
    // across forks: a locally-administered MAC (02:...) and a /16 host address.
    let udp_len = (8 + payload.len()) as u16;
    let total_len = 20u16 + udp_len;
    let mut ip = Vec::with_capacity(20);
    ip.push(0x45);
    ip.push(0);
    ip.extend_from_slice(&total_len.to_be_bytes());
    ip.extend_from_slice(&0u16.to_be_bytes()); // identification
    ip.extend_from_slice(&0u16.to_be_bytes()); // flags/fragment
    ip.push(64); // ttl
    ip.push(17); // UDP
    ip.extend_from_slice(&0u16.to_be_bytes()); // checksum placeholder
    ip.extend_from_slice(&HOST_IP);
    ip.extend_from_slice(&GUEST_IP);
    let ck = ipv4_checksum(&ip);
    ip[10..12].copy_from_slice(&ck.to_be_bytes());
    frame.extend_from_slice(&ip);

    // UDP header, checksum 0 (legal for IPv4).
    frame.extend_from_slice(&SIGNAL_PORT.to_be_bytes()); // src port
    frame.extend_from_slice(&SIGNAL_PORT.to_be_bytes()); // dst port
    frame.extend_from_slice(&udp_len.to_be_bytes());
    frame.extend_from_slice(&0u16.to_be_bytes());
    frame.extend_from_slice(payload);

    // AF_PACKET/SOCK_RAW bound to the tap. Sent several times because the first
    // frames can be lost while the guest's rx queue is still waking up.
    // `libc` does not expose AF_PACKET/sockaddr_ll for every target, so the two
    // constants and the struct are declared here: on Linux AF_PACKET is 17,
    // SOCK_RAW is 3, and sockaddr_ll is this 20-byte layout.
    const AF_PACKET: i32 = 17;
    const SOCK_RAW_AF: i32 = 3;
    #[repr(C)]
    struct SockaddrLl {
        sll_family: u16,
        sll_protocol: u16,
        sll_ifindex: i32,
        sll_hatype: u16,
        sll_pkttype: u8,
        sll_halen: u8,
        sll_addr: [u8; 8],
    }
    let s = unsafe { libc::socket(AF_PACKET, SOCK_RAW_AF, 0) };
    if s < 0 {
        return Err(format!(
            "AF_PACKET socket: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut addr: SockaddrLl = unsafe { std::mem::zeroed() };
    addr.sll_family = AF_PACKET as u16;
    addr.sll_protocol = 0x0800u16.to_be();
    addr.sll_ifindex = if_nametoindex(tap).ok_or_else(|| format!("no ifindex for {tap}"))?;
    addr.sll_halen = 6;
    addr.sll_addr[..6].copy_from_slice(&dst_mac);

    let rc = unsafe {
        libc::bind(
            s,
            &addr as *const SockaddrLl as *const libc::sockaddr,
            std::mem::size_of::<SockaddrLl>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(s) };
        return Err(format!("AF_PACKET bind {tap}: {e}"));
    }

    let mut last_err = None;
    for _ in 0..5 {
        let n = unsafe { libc::send(s, frame.as_ptr() as *const libc::c_void, frame.len(), 0) };
        if n < 0 {
            last_err = Some(std::io::Error::last_os_error());
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
    }
    unsafe { libc::close(s) };
    match last_err {
        Some(e) => Err(format!("send frame to {tap}: {e}")),
        None => Ok(()),
    }
}

/// Build the identity the host assigns a fork, derived from its workload id.
///
/// Locally administered MAC (the 02 bit) so it cannot collide with a real
/// vendor address, and a host address inside the shared 10.42.0.0/16. Both are
/// stable per fork, which is what a shared-bridge topology needs.
fn reseed_payload(workload_id: &str, fork_bridge: &str) -> Vec<u8> {
    // Sham arm: same frame, same delivery, no re-identification.
    if std::env::var("PULLRUN_FORK_SIGNAL")
        .map(|v| v == "sham")
        .unwrap_or(false)
    {
        return b"reseed noop".to_vec();
    }
    let digest = {
        // Small FNV-1a: no dependency, and stability across processes matters
        // more than cryptographic quality here (the id is already random).
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in workload_id.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    };
    let mac = format!(
        "02:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        (digest >> 32) as u8,
        (digest >> 24) as u8,
        (digest >> 16) as u8,
        (digest >> 8) as u8,
        digest as u8
    );
    // The address must live inside the /24 this fork's bridge was given, or the
    // host route will not point at the fork's tap. Both sides call the same
    // derivation in `network`, so they cannot disagree.
    let ip = match crate::network::fork_guest_ip(fork_bridge) {
        Ok(ip) => ip,
        Err(_) => {
            let third = 10 + ((digest >> 12) % 40) as u8;
            let fourth = 2 + ((digest >> 4) % 250) as u8;
            format!("10.42.{third}.{fourth}")
        }
    };
    // The default route must point at this fork bridge's own gateway, not the
    // parent's 10.42.0.1, which is not reachable from the fork's /24. That was
    // measured as route_failed=SIOCADDRT via 10.42.0.1: Network unreachable.
    let gw = match crate::network::fork_subnet_third(fork_bridge) {
        Ok(third) => format!("10.42.{third}.1"),
        Err(_) => "10.42.0.1".to_string(),
    };
    format!("reseed mac={mac},ip={ip},prefix=24,gw={gw}").into_bytes()
}

fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let mut out = [0u8; 6];
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 6 {
        return None;
    }
    for (i, p) in parts.iter().enumerate() {
        out[i] = u8::from_str_radix(p, 16).ok()?;
    }
    Some(out)
}

fn ipv4_checksum(hdr: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < hdr.len() {
        sum += ((hdr[i] as u32) << 8) | hdr[i + 1] as u32;
        i += 2;
    }
    if i < hdr.len() {
        sum += (hdr[i] as u32) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn if_nametoindex(name: &str) -> Option<i32> {
    let c = std::ffi::CString::new(name).ok()?;
    let idx = unsafe { libc::if_nametoindex(c.as_ptr()) };
    if idx == 0 {
        None
    } else {
        Some(idx as i32)
    }
}

fn copy_image_file(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let ok = std::process::Command::new("cp")
            .arg("--sparse=always")
            .arg(src)
            .arg(dst)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            return Ok(());
        }
    }
    std::fs::copy(src, dst).map(|_| ())
}

/// Spawn Firecracker with the snapshot's recorded block-device path bound to
/// this fork's own rootfs image.
///
/// Firecracker stores the block device path *inside* the snapshot state and
/// offers no drive override when loading (`SnapshotLoadParams` carries only
/// `network_overrides` and `vsock_override`). Copying the image to a per-fork
/// path is therefore not enough — the load fails with
/// `Error manipulating the backing file: No such file or directory <path>`.
///
/// A private mount namespace with a bind mount makes the recorded path resolve
/// to the fork's image, so each fork gets its own writable filesystem instead of
/// sharing the parent's. Without this, `copy_image_file` copies a file onto
/// itself and every fork can observe and corrupt the others' writes.
#[cfg(target_os = "linux")]
fn spawn_firecracker_with_private_rootfs(
    firecracker: &std::path::Path,
    api_socket: &std::path::Path,
    console: std::fs::File,
    recorded_drive: &std::path::Path,
    fork_drive: &std::path::Path,
) -> std::io::Result<tokio::process::Child> {
    // A launch script is used rather than `pre_exec` + raw `mount(2)`: the
    // shell form is the one that is actually verified to work with
    // `unshare --mount --propagation private` (a direct mount(2) in pre_exec
    // returned EINVAL here), and it keeps argument quoting out of the parent.
    // `mount --bind` needs its target to exist. The recorded path is the
    // parent's image, which the snapshot capture already removed, so provide a
    // zero-length placeholder. No process ever reads it: inside each fork's
    // private mount namespace it is replaced by that fork's own image, so the
    // placeholder being shared is harmless.
    if !recorded_drive.exists() {
        if let Some(parent) = recorded_drive.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::File::create(recorded_drive)?;
    }

    let script = recorded_drive.with_extension("launch.sh");
    let script_body = format!(
        "#!/bin/sh\n\
         mount --bind {fork} {target} || exit 97\n\
         exec {fc} --api-sock {sock}\n",
        fork = shell_single_quote(&fork_drive.display().to_string()),
        target = shell_single_quote(&recorded_drive.display().to_string()),
        fc = shell_single_quote(&firecracker.display().to_string()),
        sock = shell_single_quote(&api_socket.display().to_string()),
    );
    std::fs::write(&script, script_body)?;

    let mut cmd = tokio::process::Command::new("unshare");
    cmd.arg("--mount")
        .arg("--propagation")
        .arg("private")
        .arg("/bin/sh")
        .arg(&script);
    cmd.stdout(console.try_clone()?);
    cmd.stderr(console);
    cmd.kill_on_drop(false);
    cmd.spawn()
}

/// Quote a string for safe use as a single shell word.
#[cfg(target_os = "linux")]
fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

async fn restore_snapshot_inner(
    exec: &FirecrackerExecutor,
    id: &str,
    paths: pullrun_exec::types::RestorePaths<'_>,
    network: Option<SnapshotNetwork>,
) -> Result<ProcessHandle, ExecError> {
    let state_path = paths.state;
    let mem_path = paths.mem;
    let rootfs_path = paths.rootfs;
    let drive_path = paths.drive;
    let recorded_drive = paths.recorded_drive;
    // Only the Linux path rebinds the recorded drive; keep the bindings used on
    // every target so the non-Linux build does not warn.
    let _ = (drive_path, recorded_drive);
    let vm_dir = exec.vm_dir(id);
    std::fs::create_dir_all(&vm_dir)?;
    if let Some(parent) = drive_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    copy_image_file(rootfs_path, drive_path).map_err(|e| {
        ExecError::ExecutionFailed(format!(
            "restore rootfs {} -> {}: {e}",
            rootfs_path.display(),
            drive_path.display()
        ))
    })?;

    // Tell the resumed guest it was cloned. This has to come from the host:
    // measured on Firecracker 1.18 with a 20 s pause, the guest's
    // CLOCK_MONOTONIC advanced 6.02 -> 9.05 and CLOCK_REALTIME 639 -> 642, so
    // exactly 3 s of guest time passed for 23 s of host time. Guest time is
    // preserved across suspend/resume, so a guest cannot detect its own clone
    // from its clocks, and the 4.14 kernel has no VMGenID driver to notify it.
    // The in-guest daemon polls for this marker and re-identifies on finding it.
    let is_fork = network.as_ref().map(|n| n.fork).unwrap_or(false);

    // The snapshot references the host TAP by name, so it must exist
    // before Firecracker loads the state. Fork restores get a unique TAP
    // and a dedicated no-IP bridge; the TAP is overridden at load time.
    // A fork normally gets its own no-IP bridge, which makes duplicate guest
    // addresses harmless. With `shared_bridge` the forks share one bridge - the
    // topology a fleet wants - which is only safe because the agent assigns each
    // fork a distinct address. The bridge gets a gateway address and NAT so those
    // assigned addresses are actually routable, rather than merely configured.
    let shared = network.as_ref().map(|n| n.shared_bridge).unwrap_or(false);
    let fork_bridge = if shared {
        network
            .as_ref()
            .map(|n| n.bridge_name.clone())
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| "pullrun-fork0".to_string())
    } else {
        format!("pf-{}", &id[id.len().saturating_sub(8)..])
    };
    let actual_tap = network.as_ref().map(|net| {
        if net.fork || net.slirp {
            format!("fc-{}", &id[id.len().saturating_sub(8)..])
        } else {
            net.tap_name.clone()
        }
    });
    let tap_override = network
        .as_ref()
        .zip(actual_tap.as_ref())
        .and_then(|(net, tap)| (tap != &net.tap_name).then(|| tap.clone()));
    if let (Some(net), Some(tap_name)) = (&network, &actual_tap) {
        if net.fork {
            let fd = crate::network::create_fork_tap(tap_name, &fork_bridge)
                .map_err(|e| ExecError::ExecutionFailed(format!("fork tap: {e}")))?;
            if shared {
                // Program the host side once per fork; each call is idempotent
                // (address already present / NAT rule already installed).
                if let Err(e) = crate::network::enable_fork_routing(&fork_bridge) {
                    tracing::warn!(
                        bridge = %fork_bridge,
                        error = %e,
                        "could not program shared-bridge routing"
                    );
                }
            }
            exec.tap_fds
                .lock()
                .expect("tap_fds lock poisoned")
                .insert(id.to_string(), fd);
        } else if net.slirp {
            let (_, child) =
                crate::network::create_slirp_tap(tap_name, net.guest_ip, net.netmask, net.gateway)
                    .map_err(|e| ExecError::ExecutionFailed(format!("slirp restore setup: {e}")))?;
            exec.slirp_children
                .lock()
                .expect("slirp_children lock poisoned")
                .insert(id.to_string(), child);
        } else if !net.bridge_name.is_empty() {
            let (gw, nm, _) = crate::network::derive_cidr(&net.bridge_name);
            let cidr = format!("10.{}.{}.0/24", gw.octets()[1], gw.octets()[2]);
            crate::network::ensure_bridge_named(&net.bridge_name, &cidr, gw)
                .map_err(|e| ExecError::ExecutionFailed(format!("bridge restore: {e}")))?;
            let (_, fd) = create_tap_on_bridge(tap_name, net.guest_ip, &net.bridge_name, nm, gw)
                .map_err(|e| ExecError::ExecutionFailed(format!("tap restore: {e}")))?;
            exec.tap_fds
                .lock()
                .expect("tap_fds lock poisoned")
                .insert(id.to_string(), fd);
        } else {
            let (_, fd) = create_tap(tap_name, net.guest_ip)
                .map_err(|e| ExecError::ExecutionFailed(format!("tap restore: {e}")))?;
            exec.tap_fds
                .lock()
                .expect("tap_fds lock poisoned")
                .insert(id.to_string(), fd);
        }
    }

    let api_socket = vm_dir.join("firecracker.sock");
    if api_socket.exists() {
        std::fs::remove_file(&api_socket).ok();
    }
    let console_path = vm_dir.join("console.log");

    // A rejected `/snapshot/load` kills the Firecracker process, so a retry
    // cannot reuse it: spawn a fresh process per attempt. `clock_realtime` is
    // the one option known to be rejected by valid snapshots (those without a
    // kvm-clock realtime clock), hence the single documented fallback.
    // The rejection is a property of the snapshot, not of this attempt, so
    // remember it next to the state file: without that, every fork of a
    // snapshot with no kvm-clock realtime state pays a doomed restart (~11 s
    // per fork measured at N=32, which is what made the 32-fork run time out).
    // Key the marker off the *persistent* snapshot directory. `state_path` points
    // into a throwaway `.restore-<workload>` copy that is deleted after each
    // restore, so a marker written there would never be seen again; the rootfs
    // path is the snapshot's own file and survives.
    let no_realtime_marker = rootfs_path
        .parent()
        .map(|d| d.join("no-realtime-clock"))
        .unwrap_or_else(|| std::path::PathBuf::from("no-realtime-clock"));
    let known_lacks_realtime = no_realtime_marker.exists();
    let attempts: &[bool] = if known_lacks_realtime {
        &[false]
    } else {
        &[true, false]
    };

    let mut loaded: Option<(tokio::process::Child, u32)> = None;
    let mut load_error: Option<String> = None;
    for &attempt_clock_realtime in attempts {
        if api_socket.exists() {
            std::fs::remove_file(&api_socket).ok();
        }
        let console_file = std::fs::File::create(&console_path)?;
        #[cfg(target_os = "linux")]
        let spawned = match recorded_drive {
            // A fork: make the snapshot's recorded path resolve to this fork's
            // own image inside a private mount namespace.
            Some(recorded) if recorded != drive_path => spawn_firecracker_with_private_rootfs(
                &exec.config.firecracker_path,
                &api_socket,
                console_file,
                recorded,
                drive_path,
            )?,
            _ => Command::new(&exec.config.firecracker_path)
                .arg("--api-sock")
                .arg(&api_socket)
                .stdout(console_file.try_clone()?)
                .stderr(console_file)
                .spawn()?,
        };
        #[cfg(not(target_os = "linux"))]
        let spawned = Command::new(&exec.config.firecracker_path)
            .arg("--api-sock")
            .arg(&api_socket)
            .stdout(console_file.try_clone()?)
            .stderr(console_file)
            .spawn()?;
        let pid = spawned.id().unwrap_or(0);
        std::fs::write(vm_dir.join("firecracker.pid"), pid.to_string())?;

        if let Err(e) =
            crate::snapshot::wait_for_api(&api_socket, std::time::Duration::from_secs(10)).await
        {
            unsafe {
                libc::kill(pid as i32, libc::SIGKILL);
            }
            return Err(ExecError::ExecutionFailed(format!("restore API: {e}")));
        }

        let api = FirecrackerApi::new(&api_socket);
        match api
            .load_snapshot_with_options(
                state_path,
                mem_path,
                crate::snapshot::LoadOptions {
                    resume: true,
                    clock_realtime: attempt_clock_realtime,
                    tap_override: tap_override.as_deref(),
                },
            )
            .await
        {
            Ok(()) => {
                // The fork is resumed: tell its guest it was cloned, since the
                // guest provably cannot tell (its clock does not jump and the
                // dentry cache restored with the snapshot hides host-side file
                // changes). Best-effort: a fork that misses the signal keeps the
                // inherited identity, which is exactly what the control arm
                // measures.
                // `PULLRUN_FORK_SIGNAL=off` produces the control arm: forks resume
                // with the parent's inherited identity, which is what the
                // no-fix baseline must measure.
                let signalling_enabled = std::env::var("PULLRUN_FORK_SIGNAL")
                    .map(|v| v != "off")
                    .unwrap_or(true);
                if is_fork && signalling_enabled {
                    // Signal through the tap: routing to the guest's duplicated
                    // IP does not work across the fork bridge (measured 100%
                    // packet loss), but a raw frame written into the tap is seen
                    // by the guest's virtio-net as an ordinary inbound packet.
                    let tap = actual_tap.clone().unwrap_or_default();
                    let mac = network
                        .as_ref()
                        .map(|n| n.guest_mac.clone())
                        .unwrap_or_default();
                    match signal_fork_reseed(&tap, &mac, id, &fork_bridge) {
                        Ok(()) => tracing::info!(
                            tap = %tap,
                            "signalled fork for re-identification"
                        ),
                        Err(e) => tracing::warn!(
                            tap = %tap,
                            error = %e,
                            "could not signal fork for re-identification"
                        ),
                    }
                }
                loaded = Some((spawned, pid));
                break;
            }
            Err(e) => {
                unsafe {
                    libc::kill(pid as i32, libc::SIGKILL);
                }
                let retryable = attempt_clock_realtime && e.contains("clock_realtime");
                if retryable {
                    info!(error = %e, "snapshot has no kvm-clock realtime state; reloading with the snapshot clock");
                    // Record it so subsequent forks skip the doomed attempt.
                    let _ = std::fs::write(&no_realtime_marker, b"1\n");
                }
                load_error = Some(e);
                if !retryable {
                    break;
                }
            }
        }
    }
    let Some((child, pid)) = loaded else {
        let detail = load_error.unwrap_or_else(|| "unknown failure".to_string());
        return Err(ExecError::ExecutionFailed(format!(
            "load snapshot: {detail}"
        )));
    };
    std::mem::forget(child);

    let (sidecar, internal_ip) = match &network {
        Some(net) => (
            VmSidecar {
                vm_net: VmNetwork {
                    tap_name: actual_tap.clone().unwrap_or_default(),
                    bridge_name: if net.fork {
                        fork_bridge.clone()
                    } else {
                        net.bridge_name.clone()
                    },
                    guest_ip: net.guest_ip,
                    guest_mac: net.guest_mac.clone(),
                    netmask: net.netmask,
                    gateway: net.gateway,
                },
                endpoint: NetworkEndpoint {
                    internal_ip: net.guest_ip.to_string(),
                    host_port_mappings: vec![],
                    namespace_path: None,
                },
                tap_name: net.tap_name.clone(),
                network_disabled: false,
            },
            Some(net.guest_ip.to_string()),
        ),
        None => (
            VmSidecar {
                vm_net: VmNetwork {
                    tap_name: String::new(),
                    bridge_name: String::new(),
                    guest_ip: Ipv4Addr::LOCALHOST,
                    guest_mac: String::new(),
                    netmask: Ipv4Addr::UNSPECIFIED,
                    gateway: Ipv4Addr::UNSPECIFIED,
                },
                endpoint: NetworkEndpoint {
                    internal_ip: String::new(),
                    host_port_mappings: vec![],
                    namespace_path: None,
                },
                tap_name: String::new(),
                network_disabled: true,
            },
            None,
        ),
    };
    std::fs::write(
        vm_dir.join("network.json"),
        serde_json::to_vec_pretty(&sidecar)
            .map_err(|e| ExecError::ExecutionFailed(format!("serialize sidecar: {e}")))?,
    )?;
    std::fs::write(
        vm_dir.join("drive_path"),
        drive_path.to_string_lossy().as_bytes(),
    )?;

    info!(id = %id, pid, "restored Firecracker VM from snapshot");
    Ok(ProcessHandle {
        id: id.to_string(),
        pid: Some(pid),
        internal_ip,
        host_ports: vec![],
        gateway: None,
        backend: "vm".to_string(),
        bridge_name: None,
        network_join: None,
    })
}

#[async_trait]
impl Executor for FirecrackerExecutor {
    async fn create(&self, spec: WorkloadSpec) -> Result<ProcessHandle, ExecError> {
        // VMs cannot share a network namespace with another workload
        // (no netns inside the guest); reject the pod model outright.
        if matches!(
            spec.network_mode,
            pullrun_exec::types::NetworkMode::Container(_)
        ) {
            return Err(ExecError::ExecutionFailed(
                "network mode 'container:<id>' is only valid for container backends, not VMs"
                    .to_string(),
            ));
        }
        self.check_firecracker().await?;

        // `Loopback` is Pullrun's isolated/none mode for VMs: no external
        // network device, no IP, no tap/bridge.
        if spec.egress_deny && matches!(spec.network_mode, NetworkMode::Slirp) {
            return Err(ExecError::BackendNotAvailable(
                "fail-closed VM egress requires bridge networking, not slirp".into(),
            ));
        }
        let no_network = matches!(spec.network_mode, NetworkMode::Loopback);
        info!(id = %spec.id, no_network, "creating Firecracker VM");

        // Try warm pool first (fast path: pre-booted VM, hot-swap rootfs).
        // Pool VMs have networking pre-configured, so `--net none` must
        // take the cold path.
        if !no_network {
            if let Some(pool) = &self.pool {
                if let Some(pooled) = pool.acquire() {
                    return self.create_from_pool(spec, pooled).await;
                }
                info!("warm pool exhausted, falling back to cold boot");
            }
        }

        // 1. Allocate an IP. Use a per-project IPAM if bridge_name
        //    is set (per-project isolation), otherwise the global pool.
        let (_bridge_name, _netmask, _gateway, guest_ip, _ipam_owned) =
            if let Some(ref bn) = spec.bridge_name {
                let (gateway, netmask, project_ipam) = crate::network::derive_cidr(bn);
                let ip_u32 = project_ipam
                    .allocate()
                    .ok_or_else(|| ExecError::ExecutionFailed("no IPs in project subnet".into()))?;
                let guest_ip = Ipv4Addr::from(ip_u32);
                (bn.clone(), netmask, gateway, guest_ip, Some(project_ipam))
            } else {
                let ip_u32 = self.ipam.allocate().ok_or_else(|| {
                    ExecError::ExecutionFailed("no IPs available in shared IPAM".into())
                })?;
                let guest_ip = Ipv4Addr::from(ip_u32);
                (
                    crate::network::BRIDGE_NAME.to_string(),
                    crate::network::NETMASK,
                    crate::network::GATEWAY_IP,
                    guest_ip,
                    None,
                )
            };

        // 2. Plumb the host-side network: bridge + tap, or slirp4netns.
        let tap_name = self.tap_name_for(&spec.id);
        let use_slirp = matches!(spec.network_mode, NetworkMode::Slirp);
        let (vm_net, tap_fd, slirp_child) = if no_network {
            (
                VmNetwork {
                    tap_name: String::new(),
                    bridge_name: String::new(),
                    guest_ip,
                    guest_mac: String::new(),
                    netmask: Ipv4Addr::UNSPECIFIED,
                    gateway: Ipv4Addr::UNSPECIFIED,
                },
                None,
                None,
            )
        } else if use_slirp {
            let (vm_net, child) =
                crate::network::create_slirp_tap(&tap_name, guest_ip, _netmask, _gateway)
                    .map_err(|e| ExecError::ExecutionFailed(format!("slirp network setup: {e}")))?;
            (vm_net, None, Some(child))
        } else if let Some(ref bn) = spec.bridge_name {
            let (gw, nm, _) = crate::network::derive_cidr(bn);
            let cidr = format!("10.{}.{}.0/24", gw.octets()[1], gw.octets()[2]);
            crate::network::ensure_bridge_named(bn, &cidr, gw)
                .map_err(|e| ExecError::ExecutionFailed(format!("bridge setup: {e}")))?;
            let (vm_net, fd) = create_tap_on_bridge(&tap_name, guest_ip, bn, nm, gw)
                .map_err(|e| ExecError::ExecutionFailed(format!("vm network setup: {e}")))?;
            (vm_net, Some(fd), None)
        } else {
            let (vm_net, fd) = create_tap(&tap_name, guest_ip)
                .map_err(|e| ExecError::ExecutionFailed(format!("vm network setup: {e}")))?;
            (vm_net, Some(fd), None)
        };
        if let Some(fd) = tap_fd {
            self.tap_fds
                .lock()
                .expect("tap_fds lock poisoned")
                .insert(spec.id.clone(), fd);
        }
        if let Some(child) = slirp_child {
            self.slirp_children
                .lock()
                .expect("slirp_children lock poisoned")
                .insert(spec.id.clone(), child);
        }

        // 3. Start the inbound proxy listeners (for any declared rules).
        //    The listeners bind on 0.0.0.0:host_port and forward into
        //    the VM over the bridge. The VM does not need any extra
        //    configuration: the kernel `ip=` boot arg already set the
        //    guest's IP and gateway.
        let endpoint = if no_network {
            NetworkEndpoint {
                internal_ip: String::new(),
                host_port_mappings: vec![],
                namespace_path: None,
            }
        } else {
            self.proxy
                .register_endpoint(&spec.id, guest_ip.to_string(), &spec.network_rules)
                .await
                .map_err(|e| ExecError::ExecutionFailed(format!("proxy register: {e}")))?
        };

        let vm_dir = self.vm_dir(&spec.id);
        std::fs::create_dir_all(&vm_dir)?;

        // 4. Provision the ext4 rootfs as a CoW clone of the image base.
        let env_vec: Vec<String> = spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        self.provision_vm_rootfs(&spec.image_root, &spec.id, &spec.command, &env_vec)
            .await?;
        let ext4_id = spec.id.clone();

        info!(id = %ext4_id, ip = %guest_ip, "ext4 rootfs ready, VM wired to bridge");

        // 5. Persist the kernel path sidecar if the workload
        //    specified a kernel_image (OCI-staged kernel).
        if let Some(kp) = &spec.kernel_path {
            let kernel_path_sidecar = vm_dir.join("kernel_path");
            std::fs::write(&kernel_path_sidecar, kp.to_string_lossy().as_bytes())?;
            info!(id = %ext4_id, kernel = %kp.display(), "per-workload kernel path saved");
        }

        // 6. Persist the network sidecar (so stop() can teardown).
        let sidecar = VmSidecar {
            vm_net: vm_net.clone(),
            endpoint: endpoint.clone(),
            tap_name: tap_name.clone(),
            network_disabled: no_network,
        };
        let sidecar_path = vm_dir.join("network.json");
        let sidecar_json = serde_json::to_string_pretty(&sidecar)
            .map_err(|e| ExecError::ExecutionFailed(format!("serialize sidecar: {e}")))?;
        std::fs::write(&sidecar_path, sidecar_json)?;

        if spec.egress_deny && !no_network {
            let bridge = if vm_net.bridge_name.is_empty() {
                crate::network::BRIDGE_NAME
            } else {
                &vm_net.bridge_name
            };
            let nameservers: Vec<std::net::IpAddr> = spec
                .dns
                .nameservers
                .iter()
                .filter_map(|n| n.parse().ok())
                .collect();
            crate::egress::install(
                &spec.id,
                guest_ip,
                bridge,
                &spec.network_rules,
                &nameservers,
                spec.egress_proxy,
            )
            .map_err(|e| ExecError::ExecutionFailed(format!("VM egress policy: {e}")))?;
        }

        let handle = ProcessHandle {
            id: spec.id.clone(),
            pid: None,
            internal_ip: if no_network {
                None
            } else {
                Some(guest_ip.to_string())
            },
            host_ports: endpoint.host_port_mappings.to_vec(),
            gateway: None,
            backend: "vm".to_string(),
            bridge_name: None,
            network_join: None,
        };

        Ok(handle)
    }

    async fn start(&self, handle: &mut ProcessHandle) -> Result<(), ExecError> {
        // Pool-allocated VMs are already booted — no-op.
        {
            let pa = self
                .pool_allocations
                .lock()
                .expect("pool_allocations lock poisoned");
            if pa.contains(&handle.id) {
                info!(id = %handle.id, "pool VM already running; skipping start");
                return Ok(());
            }
        }

        info!(id = %handle.id, "starting Firecracker VM");

        let vm_dir = self.vm_dir(&handle.id);
        let api_socket = vm_dir.join("firecracker.sock");

        if api_socket.exists() {
            std::fs::remove_file(&api_socket).ok();
        }

        // Read the sidecar so we know which tap device and IP to use.
        let sidecar_path = vm_dir.join("network.json");
        let sidecar: VmSidecar = serde_json::from_str(
            &std::fs::read_to_string(&sidecar_path)
                .map_err(|e| ExecError::NotFound(format!("sidecar: {e}")))?,
        )
        .map_err(|e| ExecError::ExecutionFailed(format!("parse sidecar: {e}")))?;

        let ext4_path = ext4_path_for(&self.config.rootfs_dir, &handle.id);

        // Use per-workload kernel path if available (OCI-staged kernel),
        // otherwise fall back to the default kernel_path from config.
        let kernel_path_sidecar = vm_dir.join("kernel_path");
        let kernel_path = if let Ok(kp) = std::fs::read_to_string(&kernel_path_sidecar) {
            let trimmed = kp.trim().to_string();
            if !trimmed.is_empty() {
                info!(path = %trimmed, "using per-workload kernel path");
                PathBuf::from(trimmed)
            } else {
                self.config.kernel_path.clone()
            }
        } else {
            self.config.kernel_path.clone()
        };

        let vm_net = if sidecar.network_disabled {
            None
        } else {
            Some(&sidecar.vm_net)
        };
        let config = firecracker_config(
            &handle.id,
            &kernel_path,
            &ext4_path,
            vm_net,
            self.config.vcpus,
            self.config.mem_mib,
        );

        let config_path = vm_dir.join("vm-config.json");
        std::fs::write(
            &config_path,
            serde_json::to_string_pretty(&config).expect("config serialization never fails"),
        )?;

        // Firecracker's --log-path target must exist before the process starts.
        let log_path = vm_dir.join("firecracker.log");
        if !log_path.exists() {
            std::fs::write(&log_path, b"")?;
        }

        // Redirect serial console output (ttyS0) to console.log so
        // the AttachWorkload handler can stream it to the client.
        let console_path = vm_dir.join("console.log");
        let console_file = std::fs::File::create(&console_path)
            .map_err(|e| ExecError::ExecutionFailed(format!("create console.log: {e}")))?;

        let child = Command::new(&self.config.firecracker_path)
            .arg("--api-sock")
            .arg(&api_socket)
            .arg("--config-file")
            .arg(&config_path)
            .arg("--log-path")
            .arg(&log_path)
            .arg("--level")
            .arg("Info")
            .stdout(
                console_file
                    .try_clone()
                    .map_err(|e| ExecError::ExecutionFailed(format!("clone console fd: {e}")))?,
            )
            .stderr(console_file)
            .spawn()?;

        let pid_path = vm_dir.join("firecracker.pid");
        std::fs::write(&pid_path, child.id().unwrap_or(0).to_string())?;

        info!(
            id = %handle.id,
            ip = %sidecar.vm_net.guest_ip,
            tap = %sidecar.vm_net.tap_name,
            pid = ?child.id(),
            socket = %api_socket.display(),
            "Firecracker VM started"
        );

        std::mem::forget(child);
        Ok(())
    }

    async fn stop(&self, id: &str) -> Result<(), ExecError> {
        // Pool-allocated VMs: the Firecracker process and TAP device
        // belong to the pool, not the workload. We only clean up the
        // workload's ext4 rootfs and vm_dir.
        if self.is_pool_allocated(id) {
            self.pool_allocations
                .lock()
                .expect("pool_allocations lock poisoned")
                .remove(id);
            info!(%id, "stopping pool-allocated VM workload (keeping FC + TAP)");
            let ext4_path = self.drive_path_for(id);
            if ext4_path.exists() {
                let _ = std::fs::remove_file(&ext4_path);
            }
            let vm_dir = self.vm_dir(id);
            if vm_dir.exists() {
                tokio::fs::remove_dir_all(&vm_dir).await.ok();
            }
            let proxy = self.proxy.clone();
            let id_owned = id.to_string();
            let dummy_endpoint = pullrun_net::NetworkEndpoint {
                internal_ip: String::new(),
                host_port_mappings: vec![],
                namespace_path: None,
            };
            tokio::spawn(async move {
                let _ = proxy.teardown(&id_owned, &dummy_endpoint).await;
            });
            return Ok(());
        }

        info!(%id, "stopping Firecracker VM");

        let vm_dir = self.vm_dir(id);

        let pid_file = vm_dir.join("firecracker.pid");
        if pid_file.exists() {
            if let Ok(pid_str) = std::fs::read_to_string(&pid_file) {
                if let Ok(pid) = pid_str.trim().parse::<u32>() {
                    let _ = Command::new("kill")
                        .arg("-9")
                        .arg(pid.to_string())
                        .output()
                        .await;
                }
            }
        }

        // Tear down the host-side tap device (and proxy listeners).
        let sidecar_path = vm_dir.join("network.json");
        if let Ok(json) = std::fs::read_to_string(&sidecar_path) {
            if let Ok(sidecar) = serde_json::from_str::<VmSidecar>(&json) {
                // Extract the TAP fd for this workload and drop it
                // (which destroys the device), also run ip link del.
                let tap_fd = self
                    .tap_fds
                    .lock()
                    .expect("tap_fds lock poisoned")
                    .remove(id);
                if !sidecar.network_disabled {
                    if let Err(e) = teardown_tap(&sidecar.tap_name, tap_fd) {
                        warn!(tap = %sidecar.tap_name, "tap teardown warning: {e}");
                    }
                    if let Err(e) = crate::egress::remove(id) {
                        warn!(id = %id, "egress teardown warning: {e}");
                    }
                }
                // Inbound listeners for this workload id are owned by
                // the proxy; ask it to release them. The endpoint
                // argument is mostly informational for the proxy.
                let endpoint_for_proxy = sidecar.endpoint.clone();
                let proxy = self.proxy.clone();
                let id_owned = id.to_string();
                tokio::spawn(async move {
                    let _ = proxy.teardown(&id_owned, &endpoint_for_proxy).await;
                });
            }
        }

        // Kill slirp4netns if it was used (closes the TAP fd, destroying
        // the device). This runs unconditionally — the map entry is
        // absent for bridge-mode VMs.
        if let Some(mut child) = self
            .slirp_children
            .lock()
            .expect("slirp_children lock poisoned")
            .remove(id)
        {
            let _ = child.kill();
            let _ = child.wait();
            info!(%id, "slirp4netns child killed");
        }

        let ext4_path = self.drive_path_for(id);
        if ext4_path.exists() {
            let _ = std::fs::remove_file(&ext4_path);
        }

        if vm_dir.exists() {
            tokio::fs::remove_dir_all(&vm_dir).await.ok();
        }

        Ok(())
    }

    async fn wait(&self, id: &str) -> Result<ExitStatus, ExecError> {
        warn!(%id, "Firecracker wait not fully implemented in Phase 2 scaffold");
        Ok(ExitStatus {
            exit_code: 0,
            signal: None,
        })
    }

    async fn status(&self, id: &str) -> Result<String, ExecError> {
        let vm_dir = self.vm_dir(id);
        // The guest writes PULLRUN_EXIT=<code> to ttyS0 and powers off.
        // Firecracker itself stays alive after the guest halts, so use
        // the marker as the authoritative exit and reap the VMM.
        if let Ok(console) = std::fs::read_to_string(vm_dir.join("console.log")) {
            if let Some(pos) = console.rfind("PULLRUN_EXIT=") {
                let digits: String = console[pos + "PULLRUN_EXIT=".len()..]
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '-')
                    .collect();
                if let Ok(code) = digits.parse::<i32>() {
                    if let Ok(pid_str) = std::fs::read_to_string(vm_dir.join("firecracker.pid")) {
                        if let Ok(pid) = pid_str.trim().parse::<i32>() {
                            unsafe {
                                libc::kill(pid, libc::SIGKILL);
                            }
                        }
                    }
                    return Ok(format!("exited({code})"));
                }
            }
        }
        let pid_file = vm_dir.join("firecracker.pid");
        if pid_file.exists() {
            if let Ok(pid_str) = std::fs::read_to_string(&pid_file) {
                if let Ok(pid) = pid_str.trim().parse::<i32>() {
                    // Check if the process is still running.
                    // `kill(pid, 0)` returns 0 if the process exists
                    // (including zombies).  We follow up with
                    // `waitpid(WNOHANG)` to reap a zombie and return
                    // "stopped" for a process that has exited.
                    let exists = unsafe { libc::kill(pid, 0) == 0 };
                    if exists {
                        let mut status: i32 = 0;
                        let reaped =
                            unsafe { libc::waitpid(pid, &mut status as *mut _, libc::WNOHANG) };
                        if reaped > 0 {
                            // Child was a zombie and has been reaped
                            // (or just exited). Report as stopped.
                            return Ok("stopped".to_string());
                        }
                        // Child is still running (reaped == 0, or
                        // reaped == -1 with ECHILD if another task
                        // already reaped it while we were in the
                        // syscall — in that case also treat as
                        // stopped).
                        if reaped == 0 {
                            return Ok("running".to_string());
                        }
                    }
                }
            }
            // Process is gone but PID file still exists (firecracker
            // exited, or the PID was recycled). Report as stopped.
            Ok("stopped".to_string())
        } else {
            Ok("stopped".to_string())
        }
    }

    async fn snapshot(
        &self,
        id: &str,
        out_dir: &std::path::Path,
        fidelity: SnapshotFidelity,
    ) -> Result<SnapshotInfo, ExecError> {
        let vm_dir = self.vm_dir(id);
        let api = FirecrackerApi::new(vm_dir.join("firecracker.sock"));
        tokio::fs::create_dir_all(out_dir).await?;
        let ext4_path = self.drive_path_for(id);
        let rootfs_path = out_dir.join("rootfs.ext4");

        if matches!(fidelity, SnapshotFidelity::Volumes) {
            return Err(ExecError::BackendNotAvailable(
                "VOLUMES fidelity is not implemented for Firecracker snapshots yet".into(),
            ));
        }

        api.pause()
            .await
            .map_err(|e| ExecError::ExecutionFailed(format!("pause VM: {e}")))?;

        if matches!(fidelity, SnapshotFidelity::Memory) {
            let state_path = out_dir.join("state");
            let mem_path = out_dir.join("mem");
            if let Err(e) = api.create_full_snapshot(&state_path, &mem_path).await {
                let _ = api.resume().await;
                return Err(ExecError::ExecutionFailed(format!("create snapshot: {e}")));
            }
            let copy_src = ext4_path.clone();
            let copy_dst = rootfs_path.clone();
            let copied = tokio::task::spawn_blocking(move || copy_image_file(&copy_src, &copy_dst))
                .await
                .map_err(|e| ExecError::ExecutionFailed(format!("copy join: {e}")))?;
            if let Err(e) = copied {
                let _ = api.resume().await;
                return Err(ExecError::ExecutionFailed(format!(
                    "copy snapshot rootfs {}: {e}",
                    ext4_path.display()
                )));
            }
            let mem_bytes = std::fs::metadata(&mem_path).map(|m| m.len()).unwrap_or(0);
            return Ok(SnapshotInfo {
                state_path,
                mem_path,
                rootfs_path,
                drive_path: ext4_path,
                mem_bytes,
            });
        }

        // ROOTFS fidelity: copy the disk while paused, then let the
        // source VM keep running.
        let copy_src = ext4_path.clone();
        let copy_dst = rootfs_path.clone();
        let copied = tokio::task::spawn_blocking(move || copy_image_file(&copy_src, &copy_dst))
            .await
            .map_err(|e| ExecError::ExecutionFailed(format!("copy join: {e}")))?;
        let _ = api.resume().await;
        if let Err(e) = copied {
            return Err(ExecError::ExecutionFailed(format!(
                "copy rootfs snapshot {}: {e}",
                ext4_path.display()
            )));
        }
        let mem_bytes = 0;
        Ok(SnapshotInfo {
            state_path: std::path::PathBuf::new(),
            mem_path: std::path::PathBuf::new(),
            rootfs_path,
            drive_path: ext4_path,
            mem_bytes,
        })
    }

    async fn restore_snapshot(
        &self,
        id: &str,
        paths: pullrun_exec::types::RestorePaths<'_>,
    ) -> Result<ProcessHandle, ExecError> {
        restore_snapshot_inner(self, id, paths, None).await
    }

    async fn restore_snapshot_with_network(
        &self,
        id: &str,
        paths: pullrun_exec::types::RestorePaths<'_>,
        network: SnapshotNetwork,
    ) -> Result<ProcessHandle, ExecError> {
        restore_snapshot_inner(self, id, paths, Some(network)).await
    }

    async fn restore_rootfs(
        &self,
        id: &str,
        rootfs_path: &std::path::Path,
        drive_path: &std::path::Path,
        kernel_path: &std::path::Path,
        vcpus: u8,
        mem_mib: u32,
    ) -> Result<ProcessHandle, ExecError> {
        let vm_dir = self.vm_dir(id);
        std::fs::create_dir_all(&vm_dir)?;
        if let Some(parent) = drive_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        copy_image_file(rootfs_path, drive_path).map_err(|e| {
            ExecError::ExecutionFailed(format!(
                "restore rootfs {} -> {}: {e}",
                rootfs_path.display(),
                drive_path.display()
            ))
        })?;
        let config = firecracker_config(id, kernel_path, drive_path, None, vcpus, mem_mib);
        let config_path = vm_dir.join("vm-config.json");
        std::fs::write(
            &config_path,
            serde_json::to_vec_pretty(&config)
                .map_err(|e| ExecError::ExecutionFailed(format!("serialize config: {e}")))?,
        )?;
        let console_path = vm_dir.join("console.log");
        let console_file = std::fs::File::create(&console_path)?;
        let child = Command::new(&self.config.firecracker_path)
            .arg("--api-sock")
            .arg(vm_dir.join("firecracker.sock"))
            .arg("--config-file")
            .arg(&config_path)
            .stdout(console_file.try_clone()?)
            .stderr(console_file)
            .spawn()?;
        let pid = child.id().unwrap_or(0);
        std::fs::write(vm_dir.join("firecracker.pid"), pid.to_string())?;
        let sidecar = VmSidecar {
            vm_net: VmNetwork {
                tap_name: String::new(),
                bridge_name: String::new(),
                guest_ip: Ipv4Addr::LOCALHOST,
                guest_mac: String::new(),
                netmask: Ipv4Addr::UNSPECIFIED,
                gateway: Ipv4Addr::UNSPECIFIED,
            },
            endpoint: NetworkEndpoint {
                internal_ip: String::new(),
                host_port_mappings: vec![],
                namespace_path: None,
            },
            tap_name: String::new(),
            network_disabled: true,
        };
        std::fs::write(
            vm_dir.join("network.json"),
            serde_json::to_vec_pretty(&sidecar)
                .map_err(|e| ExecError::ExecutionFailed(format!("serialize sidecar: {e}")))?,
        )?;
        std::fs::write(
            vm_dir.join("drive_path"),
            drive_path.to_string_lossy().as_bytes(),
        )?;
        std::mem::forget(child);
        info!(id = %id, pid, "cold-booted VM from ROOTFS snapshot");
        Ok(ProcessHandle {
            id: id.to_string(),
            pid: Some(pid),
            internal_ip: None,
            host_ports: vec![],
            gateway: None,
            backend: "vm".to_string(),
            bridge_name: None,
            network_join: None,
        })
    }

    async fn update(
        &self,
        _id: &str,
        _cpu_millicores: Option<u64>,
        _memory_bytes: Option<u64>,
    ) -> Result<(), ExecError> {
        Err(ExecError::BackendNotAvailable(
            "FirecrackerExecutor does not support live resource updates yet".into(),
        ))
    }

    async fn stats(&self, _id: &str) -> Result<WorkloadStats, ExecError> {
        Err(ExecError::BackendNotAvailable(
            "FirecrackerExecutor does not support live stats yet".into(),
        ))
    }

    async fn exec(
        &self,
        _id: &str,
        _command: &[String],
        _timeout_secs: u64,
    ) -> Result<ExecOutput, ExecError> {
        Err(ExecError::BackendNotAvailable(
            "Firecracker VM exec: use 'pullrun run --backend vm --cmd <cmd>' to run a one-shot command, \
             or 'pullrun exec --tty <id> -- <cmd>' for interactive container exec".into(),
        ))
    }
}

#[derive(Debug, Clone)]
pub struct AppleVirtConfig {
    pub linux_runtime_path: PathBuf,
    pub warm_pool_size: usize,
}

pub struct AppleVirtExecutor {
    pub config: AppleVirtConfig,
}

impl AppleVirtExecutor {
    pub fn new(config: AppleVirtConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Executor for AppleVirtExecutor {
    async fn create(&self, _spec: WorkloadSpec) -> Result<ProcessHandle, ExecError> {
        Err(ExecError::BackendNotAvailable(
            "AppleVirtExecutor is a Phase 5 stub - macOS VM support requires Virtualization framework bindings".into(),
        ))
    }

    async fn start(&self, _handle: &mut ProcessHandle) -> Result<(), ExecError> {
        Err(ExecError::BackendNotAvailable(
            "AppleVirtExecutor stub".into(),
        ))
    }

    async fn stop(&self, _id: &str) -> Result<(), ExecError> {
        Err(ExecError::BackendNotAvailable(
            "AppleVirtExecutor stub".into(),
        ))
    }

    async fn wait(&self, _id: &str) -> Result<ExitStatus, ExecError> {
        Err(ExecError::BackendNotAvailable(
            "AppleVirtExecutor stub".into(),
        ))
    }

    async fn status(&self, _id: &str) -> Result<String, ExecError> {
        Ok("unavailable".to_string())
    }

    async fn update(
        &self,
        _id: &str,
        _cpu_millicores: Option<u64>,
        _memory_bytes: Option<u64>,
    ) -> Result<(), ExecError> {
        Err(ExecError::BackendNotAvailable(
            "AppleVirtExecutor stub".into(),
        ))
    }

    async fn stats(&self, _id: &str) -> Result<WorkloadStats, ExecError> {
        Err(ExecError::BackendNotAvailable(
            "AppleVirtExecutor stub".into(),
        ))
    }

    async fn exec(
        &self,
        _id: &str,
        _command: &[String],
        _timeout_secs: u64,
    ) -> Result<ExecOutput, ExecError> {
        Err(ExecError::BackendNotAvailable(
            "Apple Virt VM exec: use 'pullrun workload run <id> --tty' for interactive shell, \
             or 'pullrun exec --tty <id> -- <cmd>' for interactive container exec"
                .into(),
        ))
    }
}

pub fn select_executor_for(spec: &WorkloadSpec) -> &'static str {
    match spec.backend {
        Backend::Container => "LinuxContainerExecutor",
        Backend::ContainerRootless => "RootlessContainerExecutor",
        Backend::Vm => "FirecrackerExecutor / AppleVirtExecutor",
        Backend::Sandbox => "SandboxExecutor (Phase 5)",
    }
}

#[cfg(all(test, target_os = "linux"))]
mod ext4_base_cache_tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};

    fn have_mkfs() -> bool {
        std::process::Command::new("mkfs.ext4")
            .arg("-V")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    #[tokio::test]
    async fn ext4_base_is_built_once_and_cloned() {
        if !have_mkfs() {
            eprintln!("skipping: mkfs.ext4 not available");
            return;
        }
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("etc")).unwrap();
        std::fs::write(src.path().join("etc/passwd"), b"root:x:0:0\n").unwrap();
        let store_dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MmapStore::new(store_dir.path().to_path_buf()));
        let built = pullrun_oci::build_dag_from_directory(&store, src.path())
            .await
            .expect("build DAG from dir");

        let vm_root = tempfile::tempdir().unwrap();
        let proxy = Arc::new(ProxyNetwork::new().unwrap());
        let mut cfg = FirecrackerConfig::new(
            PathBuf::from("/nonexistent/firecracker"),
            PathBuf::from("/nonexistent/vmlinux"),
            vm_root.path().to_path_buf(),
        );
        cfg.size_mb = 32;
        let exec = FirecrackerExecutor::new(cfg, store, proxy.ipam_handle(), proxy);

        let base_a = exec.ensure_ext4_base(&built.manifest_digest).await.unwrap();
        let base_b = exec.ensure_ext4_base(&built.manifest_digest).await.unwrap();
        assert_eq!(base_a, base_b, "base must be built once per digest");
        assert!(base_a.is_file());

        let vm_a = exec
            .provision_vm_rootfs(&built.manifest_digest, "vm-a", &[], &[])
            .await
            .unwrap();
        let vm_b = exec
            .provision_vm_rootfs(&built.manifest_digest, "vm-b", &[], &[])
            .await
            .unwrap();
        assert_ne!(vm_a, vm_b);

        // Bytes at offset 0 (the ext4 superblock area) must be
        // independent: writing to one clone cannot change the base or
        // the other clone.
        let read4 = |p: &std::path::Path| -> Vec<u8> {
            let mut f = std::fs::File::open(p).unwrap();
            let mut buf = [0u8; 8];
            f.seek(SeekFrom::Start(0)).unwrap();
            let _ = f.read(&mut buf);
            buf.to_vec()
        };
        let base_before = read4(&base_a);
        let b_before = read4(&vm_b);
        {
            let mut f = std::fs::OpenOptions::new().write(true).open(&vm_a).unwrap();
            f.seek(SeekFrom::Start(0)).unwrap();
            f.write_all(b"COWPROBE").unwrap();
        }
        assert_eq!(read4(&base_a), base_before, "base image was modified");
        assert_eq!(read4(&vm_b), b_before, "sibling clone was modified");
    }
}
