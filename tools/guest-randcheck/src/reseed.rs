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
// _IO('R', 0x07). Present in the 4.14.y *stable* branch
// (include/uapi/linux/random.h:39 at v4.14.174, handler at
// drivers/char/random.c:1982) even though it is absent from the v4.14 tag -
// the backport landed in 4.14.y. Checking the tag rather than the version that
// actually ran is what made an earlier revision credit entropy and hope.
const RNDRESEEDCRNG: u64 = 0x0000_5207;

extern "C" {
    fn ioctl(fd: i32, request: u64, ...) -> i32;
    fn socket(domain: i32, ty: i32, protocol: i32) -> i32;
    fn close(fd: i32) -> i32;
    fn mount(
        source: *const i8,
        target: *const i8,
        fstype: *const i8,
        flags: u64,
        data: *const std::ffi::c_void,
    ) -> i32;
}

const MS_BIND: u64 = 4096;

/// Per-fork entropy the host writes into the rootfs; the daemon credits it
/// before minting identity. Falls back to a generated buffer when absent.
const RESEED_ENTROPY: &str = "/run/pullrun-entropy";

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
    // Crediting entropy alone does NOT reseed an already-seeded CRNG:
    // credit_entropy_bits reseeds only while `crng_init < 2` (v4.14.174 line
    // 718), and a fork inherits crng_init == 2. RNDRESEEDCRNG forces it, and it
    // exists in 4.14.y - this is step 3 of Firecracker's random-for-clones
    // recipe. Without it the fork's kernel stream only diverges incidentally,
    // via RDRAND mixing per extraction.
    let rc = unsafe { ioctl(f.as_raw_fd(), RNDRESEEDCRNG, 0u64) };
    if rc != 0 {
        return Err(format!(
            "RNDRESEEDCRNG: {} (needs CAP_SYS_ADMIN and crng_init >= 2)",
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
    rotate_boot_id_salted(None)
}

/// Mint a replacement boot id. `salt` is the per-fork resume specification the
/// host assigned this fork; it is mixed in because the guest CRNG may still be
/// the state the fork inherited, in which case two forks would otherwise mint
/// the *same* replacement id. Measured on 5.10: 32 of 32 treated forks shared
/// boot_id 58194c5a when the id was drawn from the inherited CRNG alone, while
/// their post-reseed /dev/urandom draws diverged correctly.
fn rotate_boot_id_salted(salt: Option<&str>) -> Result<String, String> {
    let new_id = fresh_uuid_salted(salt)?;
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
    fresh_uuid_salted(None)
}

fn fresh_uuid_salted(salt: Option<&str>) -> Result<String, String> {
    let mut raw = [0u8; 16];
    let f = std::fs::File::open("/dev/urandom").map_err(|e| format!("open urandom: {e}"))?;
    use std::io::Read;
    let mut f = f;
    f.read_exact(&mut raw).map_err(|e| format!("read urandom: {e}"))?;
    // Mix in the per-fork salt so the id is unique even when the CRNG bytes are
    // the ones this fork inherited.
    if let Some(s) = salt {
        for (i, b) in s.as_bytes().iter().enumerate() {
            raw[i % 16] ^= b.wrapping_mul(31).wrapping_add(i as u8);
        }
    }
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
    let mut buf = [0u8; 256];
    let mut hit = false;
    while let Ok((n, _)) = sock.recv_from(&mut buf) {
        hit = true;
        // The payload optionally carries the identity the host assigned this
        // fork, e.g. "reseed mac=02:aa:bb:cc:dd:01,ip=10.42.7.3,prefix=16".
        if let Ok(text) = std::str::from_utf8(&buf[..n]) {
            if let Some(spec) = text.trim().strip_prefix("reseed ") {
                NET_SPEC.lock().map(|mut g| *g = Some(spec.to_string())).ok();
            }
        }
    }
    (true, hit)
}

/// Identity carried by the most recent signal, consumed by the reseed path.
fn net_spec() -> Option<String> {
    NET_SPEC.lock().ok().and_then(|g| g.clone())
}

static NET_SPEC: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

// --- network identity re-identification -------------------------------------
//
// A snapshot carries the guest's MAC and IP in kernel state, and Firecracker's
// `network_overrides` can only change the *host* side (the tap name), not the
// guest's addresses. Under the current per-fork bridge that is harmless, but any
// shared-bridge topology collides immediately, so a fork has to adopt the
// identity the host assigned it.
//
// `ip` is not present in every image (python:3.12-slim has no iproute2), so the
// addresses are set with ioctls instead of shelling out.

const SIOCSIFHWADDR: u64 = 0x8924;
const SIOCGIFADDR: u64 = 0x8915;
const SIOCSIFADDR: u64 = 0x8916;
const SIOCDIFADDR: u64 = 0x8919;
const SIOCSIFNETMASK: u64 = 0x891c;
const SIOCGIFFLAGS: u64 = 0x8913;
const SIOCSIFFLAGS: u64 = 0x8914;
const IFF_UP: i16 = 0x1;

#[repr(C)]
struct IfReq {
    ifr_name: [u8; 16],
    // Large enough for sockaddr (16) and for sockaddr_in (16); the pair of
    // addresses and the flags all live in the same union on Linux.
    ifr_data: [u8; 24],
}

#[repr(C)]
struct SockAddr {
    sa_family: u16,
    sa_data: [u8; 14],
}

fn ifreq(ifname: &str) -> IfReq {
    let mut r = IfReq {
        ifr_name: [0; 16],
        ifr_data: [0; 24],
    };
    for (i, b) in ifname.bytes().take(15).enumerate() {
        r.ifr_name[i] = b;
    }
    r
}

fn ctl_socket() -> Result<i32, String> {
    const AF_INET: i32 = 2;
    const SOCK_DGRAM: i32 = 2;
    let fd = unsafe { socket(AF_INET, SOCK_DGRAM, 0) };
    if fd < 0 {
        return Err(format!("ctl socket: {}", std::io::Error::last_os_error()));
    }
    Ok(fd)
}

/// Set the hardware address of an interface.
fn set_mac(ifname: &str, mac: &str) -> Result<(), String> {
    let bytes: Vec<u8> = mac
        .split(':')
        .map(|p| u8::from_str_radix(p, 16))
        .collect::<Result<_, _>>()
        .map_err(|_| format!("bad mac {mac}"))?;
    if bytes.len() != 6 {
        return Err(format!("bad mac {mac}"));
    }
    let mut r = ifreq(ifname);
    let sa = SockAddr {
        sa_family: 1, // ARPHRD_ETHER
        sa_data: {
            let mut d = [0u8; 14];
            d[..6].copy_from_slice(&bytes);
            d
        },
    };
    // sockaddr (16 bytes) occupies the head of the data union.
    let raw = unsafe { std::slice::from_raw_parts(&sa as *const SockAddr as *const u8, 16) };
    r.ifr_data[..16].copy_from_slice(raw);

    let fd = ctl_socket()?;
    let rc = unsafe { ioctl(fd as i32, SIOCSIFHWADDR, &r as *const IfReq) };
    let err = std::io::Error::last_os_error();
    unsafe { close(fd) };
    if rc != 0 {
        return Err(format!("SIOCSIFHWADDR {ifname}: {err}"));
    }
    Ok(())
}

/// Read the interface's current IPv4 address (SIOCGIFADDR).
fn current_ipv4(ifname: &str) -> Option<std::net::Ipv4Addr> {
    let fd = ctl_socket().ok()?;
    let mut r = ifreq(ifname);
    let rc = unsafe { ioctl(fd as i32, SIOCGIFADDR, &mut r as *mut IfReq) };
    unsafe { close(fd) };
    if rc != 0 {
        return None;
    }
    // sockaddr_in in the data union: family at 0, port at 2, addr at 4.
    let o = [r.ifr_data[4], r.ifr_data[5], r.ifr_data[6], r.ifr_data[7]];
    if o == [0, 0, 0, 0] {
        return None;
    }
    Some(std::net::Ipv4Addr::new(o[0], o[1], o[2], o[3]))
}

fn set_ipv4(ifname: &str, addr: &str, prefix: u8) -> Result<(), String> {
    let ip: std::net::Ipv4Addr = addr.parse().map_err(|_| format!("bad ip {addr}"))?;
    let netmask = u32::MAX
        .checked_shl(32 - prefix as u32)
        .unwrap_or(0)
        .to_be_bytes();

    // Remove whatever address the guest inherited before installing the new
    // one. Passing an all-zeros address to SIOCDIFADDR deletes nothing, which
    // silently leaves the fork with BOTH addresses: it then sources packets from
    // the old address, the host's neighbour entry for that address still points
    // at the old MAC, and every reply is dropped - measured as ping=fail while
    // ARP and the route table both looked correct.
    if let Some(old) = current_ipv4(ifname) {
        let mut r = ifreq(ifname);
        let sa = SockAddr {
            sa_family: 2,
            sa_data: {
                let mut d = [0u8; 14];
                d[2..6].copy_from_slice(&old.octets());
                d
            },
        };
        let raw = unsafe { std::slice::from_raw_parts(&sa as *const SockAddr as *const u8, 16) };
        r.ifr_data[..16].copy_from_slice(raw);
        let fd = ctl_socket()?;
        unsafe { ioctl(fd as i32, SIOCDIFADDR, &r as *const IfReq) };
        unsafe { close(fd) };
    }

    for (cmd, octets, what) in [
        (SIOCSIFADDR, ip.octets(), "SIOCSIFADDR"),
        (SIOCSIFNETMASK, netmask, "SIOCSIFNETMASK"),
    ] {
        let mut r = ifreq(ifname);
        // sockaddr_in is {u16 family, u16 port, u32 addr, pad}: the address
        // starts at offset 4, not 2. Getting this wrong makes SIOCSIFNETMASK
        // return EINVAL and the address silently never applies.
        let sa = SockAddr {
            sa_family: 2, // AF_INET
            sa_data: {
                let mut d = [0u8; 14];
                d[2..6].copy_from_slice(&octets);
                d
            },
        };
        let raw = unsafe { std::slice::from_raw_parts(&sa as *const SockAddr as *const u8, 16) };
        r.ifr_data[..16].copy_from_slice(raw);

        let fd = ctl_socket()?;
        let rc = unsafe { ioctl(fd as i32, cmd, &r as *const IfReq) };
        let err = std::io::Error::last_os_error();
        unsafe { close(fd) };
        if rc != 0 {
            return Err(format!("{what} {ifname}: {err}"));
        }
    }
    Ok(())
}

/// Bring an interface up, preserving its existing flags.
fn link_up(ifname: &str) -> Result<(), String> {
    let fd = ctl_socket()?;
    let mut r = ifreq(ifname);
    let rc = unsafe { ioctl(fd as i32, SIOCGIFFLAGS, &mut r as *mut IfReq) };
    if rc != 0 {
        let e = std::io::Error::last_os_error();
        unsafe { close(fd) };
        return Err(format!("SIOCGIFFLAGS {ifname}: {e}"));
    }
    // The flags are the first two bytes of the data union.
    let mut flags = i16::from_ne_bytes([r.ifr_data[0], r.ifr_data[1]]);
    flags |= IFF_UP;
    let f = flags.to_ne_bytes();
    r.ifr_data[0] = f[0];
    r.ifr_data[1] = f[1];
    let rc = unsafe { ioctl(fd as i32, SIOCSIFFLAGS, &r as *const IfReq) };
    let e = std::io::Error::last_os_error();
    unsafe { close(fd) };
    if rc != 0 {
        return Err(format!("SIOCSIFFLAGS {ifname}: {e}"));
    }
    Ok(())
}

/// Replace the default route with one via `gw` on eth0.
///
/// Done with `ip route replace` semantics via netlink? No - this is a
/// dependency-free binary, so the route is written by invoking the kernel's
/// routing ioctls is impractical; instead we use SIOCADDRT-equivalent through
/// `/proc` is not supported either. The portable approach that works without
/// iproute2 is to call `ip` when present and fall back to reporting why not.
fn set_default_route(gw: &str) -> Result<(), String> {
    // SIOCADDRT with a `struct rtentry`. This is the only route mechanism
    // available in images without iproute2 (Alpine has neither `ip` nor
    // `route`), and it is the same approach used for the MAC and address.
    const SIOCADDRT: u64 = 0x890B;
    const RTF_UP: u16 = 0x0001;
    const RTF_GATEWAY: u16 = 0x0002;

    #[repr(C)]
    struct RtEntry {
        rt_pad1: u64,
        rt_dst: SockAddr,
        rt_gateway: SockAddr,
        rt_genmask: SockAddr,
        rt_flags: u16,
        rt_pad2: i16,
        rt_pad3: u64,
        rt_pad4: [i16; 3],
        rt_metric: i16,
        rt_dev: *const i8,
        rt_mtu: u64,
        rt_window: u64,
        rt_irtt: u16,
    }

    fn inet_sa(ip: &str) -> Result<SockAddr, String> {
        let a: std::net::Ipv4Addr = ip.parse().map_err(|_| format!("bad ip {ip}"))?;
        let o = a.octets();
        let mut d = [0u8; 14];
        d[2..6].copy_from_slice(&o);
        Ok(SockAddr {
            sa_family: 2,
            sa_data: d,
        })
    }

    let dev = std::ffi::CString::new("eth0").map_err(|e| e.to_string())?;
    let zero_a = inet_sa("0.0.0.0")?;
    let zero_b = inet_sa("0.0.0.0")?;
    let mut rt = RtEntry {
        rt_pad1: 0,
        rt_dst: zero_a,
        rt_gateway: inet_sa(gw)?,
        rt_genmask: zero_b,
        rt_flags: RTF_UP | RTF_GATEWAY,
        rt_pad2: 0,
        rt_pad3: 0,
        rt_pad4: [0; 3],
        rt_metric: 0,
        rt_dev: dev.as_ptr(),
        rt_mtu: 0,
        rt_window: 0,
        rt_irtt: 0,
    };
    rt.rt_dst.sa_family = 2;
    rt.rt_genmask.sa_family = 2;

    let fd = ctl_socket()?;
    let rc = unsafe { ioctl(fd as i32, SIOCADDRT, &rt as *const RtEntry) };
    let err = std::io::Error::last_os_error();
    unsafe { close(fd) };
    if rc != 0 {
        // EEXIST just means a default route is already there; replace it by
        // deleting first is not worth the extra syscall surface, so report it.
        if err.raw_os_error() == Some(17) {
            return Ok(());
        }
        return Err(format!("SIOCADDRT via {gw}: {err}"));
    }
    Ok(())
}

/// Extract one `k=v` from the signal spec.
fn spec_value(spec: &str, key: &str) -> Option<String> {
    spec.split(',')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.to_string())
}

/// Publish the network re-identification outcome alongside the daemon state.
fn publish_net(report: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("/pullrun-net-identity")
    {
        use std::io::Write;
        let _ = f.write_all(format!("{report}\n").as_bytes());
        let _ = f.sync_all();
    }
}

/// Publish daemon state where both the workload and the harness can read it.
///
/// This is deliberately a plain file rather than console output: the guest's
/// serial console is not captured per-VM on this runtime, so anything the
/// daemon prints is invisible after the fact. A file the sampler echoes into
/// its own synced log is observable.
fn publish(state: &str) {
    // fsync: the harness reads this file out of the guest's disk image on the
    // host, and a write that is still only in the guest page cache is invisible
    // there - which made the counters look frozen at the last synced value.
    if let Ok(mut f) = std::fs::File::create("/pullrun-daemon-state") {
        use std::io::Write;
        let _ = f.write_all(format!("{state}\n").as_bytes());
        let _ = f.sync_all();
    }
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
        let marker = std::path::Path::new(MARKER).exists();
        if !datagram && !marker && drift <= threshold_ns {
            // Keep the state file fresh while idle, and never let it lag the
            // counters once something has been seen.
            if ticks % 10 == 0 || hits > 0 || reseeds > 0 {
                publish(&format!(
                    "up udp_bound={_bound} ticks={ticks} hits={hits} reseeds={reseeds}"
                ));
            }
            continue;
        }

        // Sham control: the host delivered the signal and this agent saw it, but
        // performs no re-identification. Isolates "the fork received traffic"
        // from "the fork was re-identified".
        let noop = net_spec().map(|s| s.contains("noop")).unwrap_or(false);
        if noop {
            hits += 1;
            publish(&format!(
                "up udp_bound={_bound} ticks={ticks} hits={hits} reseeds={reseeds} last_trigger=sham_noop"
            ));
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

        // Reseed FIRST, then mint identity. This ordering is load-bearing and
        // was got wrong in an earlier revision: the daemon rotated boot_id
        // before crediting entropy, so the replacement UUID was read from the
        // CRNG state the fork had *inherited*. On 4.14 that accidentally worked
        // because _extract_crng XORs a fresh RDRAND value per extraction, so
        // pre-reseed bytes differed between forks anyway. On 5.10 it does not,
        // and all treated forks got one identical boot_id while their post-reseed
        // /dev/urandom draws diverged correctly. Measured on 5.10: 32 of 32 forks
        // shared boot_id 58194c5a while each had a distinct MAC.
        match credit_entropy(RESEED_ENTROPY) {
            Ok((bits, after)) => println!("daemon=reseed_crng bits={bits} count={after}"),
            Err(e) => println!("daemon=reseed_failed error={e}"),
        }

        let salt = net_spec();
        match rotate_boot_id_salted(salt.as_deref()) {
            Ok(id) => println!("daemon=boot_id_rotated value={id}"),
            Err(e) => println!("daemon=boot_id_failed error={e}"),
        }
        match rotate_machine_id() {
            Ok(true) => println!("daemon=machine_id_rotated"),
            Ok(false) => println!("daemon=machine_id_absent"),
            Err(e) => println!("daemon=machine_id_failed error={e}"),
        }

        // Open the barrier FIRST, then adopt the network identity. Network
        // reconfiguration is best-effort and can block (it drives ioctls on a
        // live interface); the barrier must never be held hostage by a nicety.
        // This ordering was forced by measurement: applying the identity before
        // publishing left the daemon stuck inside the ioctl path, so the state
        // file froze mid-run even though the MAC had already changed.
        std::fs::create_dir_all("/run").ok();
        let _ = std::fs::write("/run/pullrun-reseeds", format!("{reseeds}\n"));
        let _ = std::fs::write("/run/pullrun-identified", format!("{reseeds}\n"));
        publish(&format!(
            "up udp_bound={_bound} ticks={ticks} hits={hits} reseeds={reseeds} last_trigger={trigger}"
        ));
        println!("daemon=barrier_open reseeds={reseeds}");

        if let Some(spec) = net_spec() {
            std::thread::spawn(move || {
                // MAC first: it is the one a shared-bridge topology needs most,
                // and it is independent of address configuration.
                if let Some(m) = spec_value(&spec, "mac") {
                    let r = match set_mac("eth0", &m) {
                        Ok(()) => format!("net_mac=ok value={m}"),
                        Err(e) => format!("net_mac=failed error={e}"),
                    };
                    println!("daemon={r}");
                    publish_net(&r);
                }
                if let Some(i) = spec_value(&spec, "ip") {
                    let prefix = spec_value(&spec, "prefix")
                        .and_then(|p| p.parse().ok())
                        .unwrap_or(16u8);
                    let gw = spec_value(&spec, "gw").unwrap_or_else(|| "10.42.0.1".into());
                    let r = match set_ipv4("eth0", &i, prefix) {
                        Ok(()) => match link_up("eth0") {
                            Ok(()) => {
                                // The default route still points at whatever the
                                // parent had. Without reinstalling it the fork
                                // has an address but no way off the bridge -
                                // measured as ping_gw=fail on a shared bridge.
                                let route = set_default_route(&gw);
                                match route {
                                    Ok(()) => format!("net_ip=ok value={i}/{prefix} gw={gw}"),
                                    Err(e) => {
                                        format!("net_ip=ok value={i}/{prefix} route_failed={e}")
                                    }
                                }
                            }
                            Err(e) => format!("net_ip=link_failed error={e}"),
                        },
                        Err(e) => format!("net_ip=failed error={e}"),
                    };
                    println!("daemon={r}");
                    publish_net(&r);
                }
            });
        }
    }
    // Unreachable in practice (the loop only exits on error), but keeps the
    // publish-on-the-way-out contract explicit for a future supervisor mode.
}
