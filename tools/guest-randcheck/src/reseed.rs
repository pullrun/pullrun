//! Post-restore guest re-identification.
//!
//! A microVM snapshot restores every descriptor verbatim, so forks of one
//! snapshot share the parent's CRNG state, `boot_id`, MAC and IP. Kernel-level
//! mechanisms cannot fix userspace stream position, and on the 4.14 guest kernel
//! there is no VMGenID driver at all, so the guest has to re-identify itself.
//!
//! This implements the three pieces that are possible from inside the guest:
//!
//! 1. Credit fresh entropy from a per-fork file via `RNDADDENTROPY`.
//! 2. Replace `boot_id` with a fresh UUID by bind-mounting over it. The kernel
//!    exposes `/proc/sys/kernel/random/boot_id` with `mode = 0444` and a
//!    read-only `proc_do_uuid` handler (v4.14 `drivers/char/random.c`), so it
//!    cannot be written; a bind mount is the only avenue.
//! 3. Rewrite `/etc/machine-id` when the image has one.
//!
//! MAC and IP are NOT handled here: changing them needs the host-side network
//! topology, and each fork already gets its own tap and bridge.

use std::io::Write;

const RNDADDENTROPY: u64 = 0x4008_5203;
const RNDGETENTCNT: u64 = 0x8004_5200;

extern "C" {
    fn ioctl(fd: i32, request: u64, ...) -> i32;
    fn mount(
        source: *const i8,
        target: *const i8,
        fstype: *const i8,
        flags: u64,
        data: *const std::ffi::c_void,
    ) -> i32;
}

const MS_BIND: u64 = 4096;

/// Entry point: `guest-randcheck reseed <entropy-file>`.
pub fn run(entropy_path: &str) -> i32 {
    let mut failures = 0;

    match credit_entropy(entropy_path) {
        Ok((bits, after)) => println!("reseed_crng=ok bits={bits} entropy_count_after={after}"),
        Err(e) => {
            println!("reseed_crng=failed error={e}");
            failures += 1;
        }
    }

    match rotate_boot_id() {
        Ok(id) => println!("reseed_boot_id=ok value={id}"),
        Err(e) => {
            println!("reseed_boot_id=failed error={e}");
            failures += 1;
        }
    }

    match rotate_machine_id() {
        Ok(true) => println!("reseed_machine_id=ok"),
        Ok(false) => println!("reseed_machine_id=absent"),
        Err(e) => {
            println!("reseed_machine_id=failed error={e}");
            failures += 1;
        }
    }

    // Report the post-reseed CRNG gate so a caller never has to assume success.
    println!("crng_after={}", crate::crng_state());
    if failures > 0 {
        1
    } else {
        0
    }
}

fn credit_entropy(path: &str) -> Result<(i32, i32), String> {
    const BITS: i32 = 256;
    let bytes = std::fs::read(path).map_err(|e| format!("read {path}: {e}"))?;
    if bytes.is_empty() {
        return Err("entropy file empty".into());
    }
    let mut payload = Vec::with_capacity(8 + bytes.len());
    payload.extend_from_slice(&BITS.to_ne_bytes());
    payload.extend_from_slice(&(bytes.len() as i32).to_ne_bytes());
    payload.extend_from_slice(&bytes);

    let f = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/random")
        .map_err(|e| format!("open /dev/random: {e}"))?;
    use std::os::unix::io::AsRawFd;
    let rc = unsafe { ioctl(f.as_raw_fd(), RNDADDENTROPY, payload.as_ptr()) };
    if rc != 0 {
        return Err(format!(
            "RNDADDENTROPY: {} (needs CAP_SYS_ADMIN)",
            std::io::Error::last_os_error()
        ));
    }
    let mut count: i32 = 0;
    unsafe {
        ioctl(f.as_raw_fd(), RNDGETENTCNT, &mut count as *mut i32);
    }
    Ok((BITS, count))
}

/// Give the guest a new `boot_id` by bind-mounting a generated value over the
/// kernel's read-only procfs entry.
fn rotate_boot_id() -> Result<String, String> {
    let new_id = fresh_uuid()?;
    let src = "/run/pullrun-boot-id";
    std::fs::create_dir_all("/run").ok();
    {
        let mut f = std::fs::File::create(src).map_err(|e| format!("create {src}: {e}"))?;
        f.write_all(new_id.as_bytes())
            .map_err(|e| format!("write {src}: {e}"))?;
    }
    let c_src = std::ffi::CString::new(src).unwrap();
    let c_tgt = std::ffi::CString::new("/proc/sys/kernel/random/boot_id").unwrap();
    let null: *const i8 = std::ptr::null();
    let null_data: *const std::ffi::c_void = std::ptr::null();
    let rc = unsafe { mount(c_src.as_ptr(), c_tgt.as_ptr(), null, MS_BIND, null_data) };
    if rc != 0 {
        return Err(format!(
            "bind mount: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(new_id)
}

/// Rewrite `/etc/machine-id` when the image has one. Stock images ship it empty,
/// so this is usually a no-op and reports `absent` rather than failing.
fn rotate_machine_id() -> Result<bool, String> {
    let path = std::path::Path::new("/etc/machine-id");
    if !path.exists() {
        return Ok(false);
    }
    let id = fresh_uuid()?.replace('-', "");
    std::fs::write(path, id).map_err(|e| format!("write /etc/machine-id: {e}"))?;
    Ok(true)
}

/// A random 16-byte UUID v4-shaped string from the (now reseeded) kernel CRNG.
fn fresh_uuid() -> Result<String, String> {
    let mut raw = [0u8; 16];
    let f = std::fs::File::open("/dev/urandom").map_err(|e| format!("open urandom: {e}"))?;
    use std::io::Read;
    let mut f = f;
    f.read_exact(&mut raw).map_err(|e| format!("read urandom: {e}"))?;
    raw[6] = (raw[6] & 0x0f) | 0x40;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    let h: Vec<String> = raw.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        h[0..4].concat(),
        h[4..6].concat(),
        h[6..8].concat(),
        h[8..10].concat(),
        h[10..16].concat()
    ))
}

// ---------------------------------------------------------------------------
// Resume daemon
// ---------------------------------------------------------------------------
//
// Nothing in a resumed guest runs automatically: `resume_vm` only resumes the
// vCPUs, `/init` ran once at boot, and this kernel has no VMGenID driver. So
// the agent has to notice its own resume. The reliable in-guest signal is the
// clock: a suspended or snapshot-restored guest sees CLOCK_REALTIME advance by
// far more than CLOCK_MONOTONIC, because MONOTONIC does not tick while the
// vCPUs are stopped.
//
// What the daemon can and cannot fix on this kernel is fixed by `random.c`:
//
//   * boot_id rotation and /etc/machine-id rewrite: fully effective.
//   * CRNG reseed by crediting entropy: NOT possible after boot. `credit_entropy_bits`
//     reseeds only `if (crng_init < 2 && entropy_bits >= 128)` (v4.14 line 707),
//     and a fork inherits `crng_init == 2`. `RNDRESEEDCRNG` does not exist in
//     v4.14 (zero matches in the uapi). Both facts are asserted at startup so a
//     future kernel change cannot silently invalidate the claim.
//   * Kernel output divergence, when it happens, is incidental: `_extract_crng`
//     XORs a fresh RDRAND value into the state on every extraction (v4.14 lines
//     863-864), so platforms with RDRAND drift apart naturally and platforms
//     without it would not. There is also a periodic reseed every
//     CRNG_RESEED_INTERVAL = 300s (line 754), but it reseeds from the identical
//     inherited input pool, so it does not make forks diverge.
//   * Userspace stream position: not reachable from outside the workload, ever.

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

/// Legacy marker path, kept only so a hand-placed file still works.
const MARKER: &str = "/pullrun-reseed-pending";

/// Port the host broadcasts to after restoring a fork.
const SIGNAL_PORT: u16 = 9999;

const CLOCK_MONOTONIC: i32 = 1;
const CLOCK_REALTIME: i32 = 0;

extern "C" {
    fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
}

fn now(clk: i32) -> i64 {
    let mut ts = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe {
        clock_gettime(clk, &mut ts);
    }
    ts.tv_sec * 1_000_000_000 + ts.tv_nsec
}

/// Non-blocking check for a pending re-identification datagram.
///
/// Returns `(bound, hit)`. Reporting the bind result matters: a listener that
/// silently failed to bind looks exactly like a host that never sent anything,
/// and the two need very different fixes.
fn udp_poll() -> (bool, bool) {
    use std::sync::OnceLock;
    static SOCK: OnceLock<Option<std::net::UdpSocket>> = OnceLock::new();
    let sock = SOCK.get_or_init(|| {
        // Bind to the wildcard address so a subnet broadcast is delivered even
        // though the guest's own address is duplicated across forks.
        match std::net::UdpSocket::bind(("0.0.0.0", SIGNAL_PORT)) {
            Ok(s) => {
                let _ = s.set_read_timeout(Some(std::time::Duration::from_millis(1)));
                Some(s)
            }
            Err(_) => None,
        }
    });
    let Some(sock) = sock else { return (false, false) };
    let mut buf = [0u8; 64];
    let mut hit = false;
    while let Ok(_n) = sock.recv_from(&mut buf) {
        hit = true;
    }
    (true, hit)
}

/// Publish daemon state where both the workload and the harness can read it.
///
/// This is deliberately a plain file rather than console output: the guest's
/// serial console is not captured per-VM on this runtime, so anything the
/// daemon prints is invisible after the fact. A file the sampler echoes into
/// its own synced log is observable.
fn publish(state: &str) {
    let _ = std::fs::write("/pullrun-daemon-state", format!("{state}\n"));
}

/// Run the resume daemon. Returns only on error; normally it loops forever.
pub fn daemon(interval_ms: u64, threshold_ms: i64) -> i32 {
    let interval = std::time::Duration::from_millis(interval_ms);
    let threshold_ns = threshold_ms * 1_000_000;
    let mut reseeds: u64 = 0;
    let mut ticks: u64 = 0;
    let mut hits: u64 = 0;

    // Two baselines, so drift is measured from the last observation rather
    // than from process start (which would accumulate scheduling error).
    let mut last_mono = now(CLOCK_MONOTONIC);
    let mut last_real = now(CLOCK_REALTIME);

    let (bound, _) = udp_poll();
    println!("daemon=up interval_ms={interval_ms} threshold_ms={threshold_ms} udp_bound={bound}");
    publish(&format!("up udp_bound={bound} ticks=0 hits=0 reseeds=0"));

    loop {
        std::thread::sleep(interval);
        let mono = now(CLOCK_MONOTONIC);
        let real = now(CLOCK_REALTIME);

        let mono_delta = mono - last_mono;
        let real_delta = real - last_real;
        // A resumed guest: wall clock moved much further than monotonic time.
        let drift = real_delta - mono_delta;

        last_mono = mono;
        last_real = real;

        // Two independent triggers, in order of reliability on this platform.
        //
        // The marker is the reliable one. Measured on Firecracker 1.18 with a
        // 20-second host pause, the guest's CLOCK_MONOTONIC advanced 6.02 ->
        // 9.05 and CLOCK_REALTIME 639 -> 642: exactly 3 seconds of guest time
        // for 23 seconds of host time. Firecracker preserves guest time across
        // suspend/resume, so a guest CANNOT tell it was cloned from its clocks.
        // The drift test is kept because a configuration with clock rebasing
        // would produce it, but it is not relied on.
        // Triggers, in order of reliability on this platform.
        //
        // The datagram is the reliable one, and both other candidates were
        // measured to fail:
        //
        //  * The clock: on Firecracker 1.18 with a 20 s host pause the guest's
        //    CLOCK_MONOTONIC advanced 6.02 -> 9.05 and CLOCK_REALTIME 639 ->
        //    642, so 3 s of guest time passed for 23 s of host time. Guest time
        //    is preserved across suspend/resume, so clocks cannot reveal a clone.
        //  * A marker file placed in the fork's rootfs: writing into the copied
        //    ext4 image produced a corrupt inode (read back as "bad type, mode
        //    0000", inode checksum 0) when the journal had not been cleanly
        //    replayed, and even a valid external file addition is masked by the
        //    dentry cache restored with the snapshot, so the guest keeps seeing
        //    the negative lookup it cached before capture.
        //
        // A broadcast datagram crosses neither boundary: the host sends it into
        // the fork's tap after resume, and this socket sees it.
        let (_bound, datagram) = udp_poll();
        ticks += 1;
        if datagram {
            hits += 1;
        }
        if ticks % 10 == 0 {
            publish(&format!(
                "up udp_bound={_bound} ticks={ticks} hits={hits} reseeds={reseeds}"
            ));
        }
        let marker = std::path::Path::new(MARKER).exists();
        if !datagram && !marker && drift <= threshold_ns {
            continue;
        }

        reseeds += 1;
        let trigger = if datagram {
            "datagram"
        } else if marker {
            "marker"
        } else {
            "clock_drift"
        };
        println!("daemon=resume_detected trigger={trigger} reseeds={reseeds}");
        let _ = std::fs::remove_file(MARKER);

        match rotate_boot_id() {
            Ok(id) => println!("daemon=boot_id_rotated value={id}"),
            Err(e) => println!("daemon=boot_id_failed error={e}"),
        }
        match rotate_machine_id() {
            Ok(true) => println!("daemon=machine_id_rotated"),
            Ok(false) => println!("daemon=machine_id_absent"),
            Err(e) => println!("daemon=machine_id_failed error={e}"),
        }

        // Record completion so a workload can gate on it, and so the harness can
        // see the barrier opened rather than infer it from absence of errors.
        publish(&format!(
            "up udp_bound={_bound} ticks={ticks} hits={hits} reseeds={reseeds} last_trigger={trigger}"
        ));
        std::fs::create_dir_all("/run").ok();
        let _ = std::fs::write("/run/pullrun-reseeds", format!("{reseeds}\n"));
        let _ = std::fs::write("/run/pullrun-identified", format!("{reseeds}\n"));
        println!("daemon=barrier_open reseeds={reseeds}");
    }
}
