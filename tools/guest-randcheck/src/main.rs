//! Non-blocking guest randomness probe.
//!
//! Answers "is this guest's CRNG initialised, and does the guest CPU expose a
//! hardware RNG?" without ever blocking. A shell `dd if=/dev/random` cannot do
//! this safely: when the CRNG is unseeded the read blocks indefinitely, and a
//! guest whose `init` blocks there never runs its workload at all.
//!
//! Opening `/dev/random` with `O_NONBLOCK` is the portable equivalent of
//! `getrandom(GRND_NONBLOCK)`: it returns `EAGAIN` when the CRNG is not yet
//! seeded instead of waiting.
//!
//! Output is one `key=value` per line so it can be grepped from a console log.

use std::fs;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;

/// `O_NONBLOCK` on Linux x86_64/aarch64.
const O_NONBLOCK: i32 = 0o4000;
/// `EAGAIN`, returned when the CRNG is unseeded.
const EAGAIN: i32 = 11;

mod reseed;

/// `RNDADDENTROPY` from Linux 4.14 `include/uapi/linux/random.h`:
/// `_IOW('R', 0x03, int[2])` — note `_IOW` (write) with an 8-byte size, which
/// is why the constant is computed here rather than copied from a 5.x header.
const RNDADDENTROPY: u64 = 0x4008_5203;

extern "C" {
    fn ioctl(fd: i32, request: u64, ...) -> i32;
    fn syscall(num: i64, ...) -> i64;
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 2 && args[1] == "daemon" {
        let interval = args
            .windows(2)
            .find(|w| w[0] == "--interval-ms")
            .and_then(|w| w[1].parse().ok())
            .unwrap_or(100u64);
        let threshold = args
            .windows(2)
            .find(|w| w[0] == "--threshold-ms")
            .and_then(|w| w[1].parse().ok())
            .unwrap_or(1000i64);
        std::process::exit(reseed::daemon(interval, threshold));
    }
    if args.len() >= 2 && args[1] == "reseed" {
        match args.get(2) {
            Some(path) => std::process::exit(reseed::run(path)),
            None => {
                eprintln!("usage: guest-randcheck reseed <entropy-file>");
                std::process::exit(2);
            }
        }
    }
    if args.len() >= 2 && args[1] == "seed" {
        match args.get(2) {
            Some(path) => seed_from_file(path),
            None => {
                eprintln!("usage: guest-randcheck seed <file>");
                std::process::exit(2);
            }
        }
        return;
    }

    // The CRNG probe comes first: it is the only line that can distinguish
    // "unseeded" from "no device at all".
    // The kernel version decides which random.c semantics apply: pre-5.4 the
    // CRNG fast-init path and /dev/random behaviour differ, so a probe result
    // is not interpretable without it.
    println!("kernel={}", read_trimmed("/proc/sys/kernel/osrelease"));
    println!("crng={}", crng_state());

    println!("entropy_avail={}", read_trimmed("/proc/sys/kernel/random/entropy_avail"));
    println!("boot_id={}", read_trimmed("/proc/sys/kernel/random/boot_id"));
    println!("clocksource={}", read_trimmed("/sys/devices/system/clocksource/clocksource0/current_clocksource"));
    println!("rdrand={}", cpu_has_flag("rdrand"));
    println!("rdseed={}", cpu_has_flag("rdseed"));
    println!("dev_random_pool={}", dev_random_pool_state());
    println!("hwrng={}", if std::path::Path::new("/dev/hwrng").exists() { "present" } else { "absent" });
    // Whether the operator actually passed the trust hint: a kernel built
    // without the matching early_param ignores it silently, so recording the
    // cmdline is what distinguishes "not requested" from "requested but not
    // honoured".
    println!("trust_cpu_arg={}", if read_trimmed("/proc/cmdline").contains("random.trust_cpu=on") { "present" } else { "absent" });
}

/// Authoritative CRNG state, via the `getrandom(2)` syscall.
///
/// `/dev/random` with `O_NONBLOCK` is NOT equivalent on 4.14: that path gates on
/// the *blocking pool* entropy estimate, so it returns `EAGAIN` even once the
/// CRNG is initialised. Only `getrandom(GRND_NONBLOCK)` answers "would
/// `getrandom()` block?", which is the question that predicts the TLS stall.
pub(crate) fn crng_state() -> &'static str {
    const SYS_GETRANDOM: i64 = 318; // x86_64
    const GRND_NONBLOCK: u64 = 1;
    let mut buf = [0u8; 1];
    let rc = unsafe {
        syscall(
            SYS_GETRANDOM,
            buf.as_mut_ptr() as u64,
            buf.len() as u64,
            GRND_NONBLOCK,
        )
    };
    if rc == 1 {
        return "seeded";
    }
    if rc == -1 {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(e) if e == 11 => "unseeded", // EAGAIN
            Some(e) if e == 38 => "no-syscall", // ENOSYS
            _ => "error",
        };
    }
    "short-read"
}

/// The legacy `/dev/random` blocking-pool gate, reported separately because it
/// is a different quantity from CRNG readiness.
fn dev_random_pool_state() -> &'static str {
    let opened = fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open("/dev/random");
    let mut f = match opened {
        Ok(f) => f,
        Err(_) => return "no-device",
    };
    let mut byte = [0u8; 1];
    match f.read(&mut byte) {
        Ok(1) => "has-entropy",
        Ok(_) => "short-read",
        Err(e) if e.raw_os_error() == Some(EAGAIN) => "below-threshold",
        Err(_) => "error",
    }
}

fn read_trimmed(path: &str) -> String {
    fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unavailable".to_string())
}

/// Whether `/proc/cpuinfo` advertises a `flags`/`features` entry.
fn cpu_has_flag(flag: &str) -> &'static str {
    let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo") else {
        return "unknown";
    };
    for line in cpuinfo.lines() {
        if line.starts_with("flags") || line.starts_with("Features") {
            if line.split([':', ' ']).any(|tok| tok == flag) {
                return "yes";
            }
        }
    }
    "no"
}

/// Credit `CRNG_SEED_BITS` bits of host-supplied entropy to the kernel input
/// pool, which reseeds the CRNG on kernels where `getrandom()` would otherwise
/// block forever.
///
/// Verified against Linux v4.14 `drivers/char/random.c`, `credit_entropy_bits`:
/// for the input pool, `if (crng_init < 2 && entropy_bits >= 128)
/// crng_reseed(&primary_crng, r)` — so crediting >=128 bits is sufficient and
/// `RNDRESEEDCRNG` (which does not exist in 4.14) is not required.
fn seed_from_file(path: &str) {
    /// Must be >= 128 to trip the v4.14 reseed threshold.
    const CRNG_SEED_BITS: i32 = 256;

    let bytes = match std::fs::read(path) {
        Ok(b) if !b.is_empty() => b,
        Ok(_) => {
            eprintln!("seed=error reason=empty-file");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("seed=error reason=read:{e}");
            std::process::exit(1);
        }
    };

    // struct rand_pool_info { int entropy_count; int buf_size; __u32 buf[]; }
    let mut payload = Vec::with_capacity(8 + bytes.len());
    payload.extend_from_slice(&CRNG_SEED_BITS.to_ne_bytes());
    payload.extend_from_slice(&(bytes.len() as i32).to_ne_bytes());
    payload.extend_from_slice(&bytes);

    let file = match std::fs::OpenOptions::new().write(true).open("/dev/random") {
        Ok(f) => f,
        Err(e) => {
            eprintln!("seed=error reason=open:{e}");
            std::process::exit(1);
        }
    };
    use std::os::unix::io::AsRawFd;
    let rc = unsafe { ioctl(file.as_raw_fd(), RNDADDENTROPY, payload.as_ptr()) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        eprintln!("seed=error reason=ioctl:{err} (needs CAP_SYS_ADMIN)");
        std::process::exit(1);
    }
    // Report the post-seed state so the caller never has to assume it worked.
    println!("seed=ok bits={CRNG_SEED_BITS} bytes={}", bytes.len());
    println!("crng_after={}", crng_state());
}
