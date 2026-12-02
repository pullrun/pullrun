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

fn main() {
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
    println!("hwrng={}", if std::path::Path::new("/dev/hwrng").exists() { "present" } else { "absent" });
    // Whether the operator actually passed the trust hint: a kernel built
    // without the matching early_param ignores it silently, so recording the
    // cmdline is what distinguishes "not requested" from "requested but not
    // honoured".
    println!("trust_cpu_arg={}", if read_trimmed("/proc/cmdline").contains("random.trust_cpu=on") { "present" } else { "absent" });
}

/// `seeded`, `unseeded`, or `no-device`.
fn crng_state() -> &'static str {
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
        Ok(1) => "seeded",
        Ok(_) => "short-read",
        Err(e) if e.raw_os_error() == Some(EAGAIN) => "unseeded",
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
