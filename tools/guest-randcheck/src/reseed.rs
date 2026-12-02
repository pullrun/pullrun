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
