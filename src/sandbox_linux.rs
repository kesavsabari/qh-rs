//! The Linux sandbox for the model's commands (S2). qh runs itself again as `qh __sandbox`, which
//! 1. moves into new user, network and mount namespaces where the kernel allows unprivileged ones:
//!    only loopback exists there, and a bridge on 127.0.0.1:<port> carries connections out to the
//!    allowlist proxy over a Unix socket; protected paths are bind-mounted read-only;
//! 2. runs the command under Landlock (writes only in the policy's folders, secrets unreadable) and
//!    a seccomp filter: no new Unix sockets, which reach daemons that run things unsandboxed
//!    (unless Landlock ABI 9+ refuses connecting to every socket made outside the sandbox, see below)
//!    (systemd, tmux, docker); no io_uring, which would bypass the filter.
//!
//! A tab's commands share one network namespace, held open by a small `qh __sandbox --holder`
//! process: a server one command starts (in the background) is reachable from the tab's later
//! commands, while other tabs and the host's own localhost services stay out of reach. The holder
//! runs the proxy bridge; commands join its user and network namespaces with setns.
//!
//! Without namespaces the network is held to the proxy's port by Landlock (kernel 6.7+) and UDP is
//! refused, and qh puts protected paths back after the command (sandbox::Snapshot).
use crate::sandbox::{Net, Policy};
use serde_json::{json, Value};
use std::ffi::CString;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

// Landlock (include/uapi/linux/landlock.h)
const FS_EXECUTE: u64 = 1;
const FS_WRITE_FILE: u64 = 1 << 1;
const FS_READ_FILE: u64 = 1 << 2;
const FS_READ_DIR: u64 = 1 << 3;
const FS_REFER: u64 = 1 << 13; // ABI 2
const FS_TRUNCATE: u64 = 1 << 14; // ABI 3
const FS_IOCTL_DEV: u64 = 1 << 15; // ABI 5
/// connect/sendto a pathname Unix socket made outside the sandbox (ABI 9). Handled, never granted:
/// docker.sock, D-Bus, systemd, ssh-agent, tmux, Wayland all refuse, while sockets the command
/// makes itself (Chrome's, a test server's) work, so Unix sockets no longer need seccomp's ban.
const FS_RESOLVE_UNIX: u64 = 1 << 16;
const NET_CONNECT_TCP: u64 = 1 << 1; // ABI 4
const SCOPE_ABSTRACT_UNIX: u64 = 1; // ABI 6
const SCOPE_SIGNAL: u64 = 1 << 1;
const RULE_PATH_BENEATH: libc::c_int = 1;
const RULE_NET_PORT: libc::c_int = 2;

#[repr(C)]
struct RulesetAttr {
    fs: u64,
    net: u64,
    scoped: u64,
}

#[repr(C, packed)]
struct PathBeneath {
    access: u64,
    fd: i32,
}

#[repr(C)]
struct NetPort {
    access: u64,
    port: u64,
}

/// Every file-system right this kernel knows; the rights that make sense on a file (not a folder).
fn fs_rights(abi: i32) -> (u64, u64) {
    let mut all = (1u64 << 13) - 1; // ABI 1: execute … make_sym
    let mut file = FS_EXECUTE | FS_WRITE_FILE | FS_READ_FILE;
    if abi >= 2 { all |= FS_REFER }
    if abi >= 3 { all |= FS_TRUNCATE; file |= FS_TRUNCATE }
    if abi >= 5 { all |= FS_IOCTL_DEV; file |= FS_IOCTL_DEV }
    (all, file)
}

/// What this kernel offers, probed once in a fresh helper (namespaces can't be tried from qh's
/// own process: it has threads).
pub struct Caps {
    /// Landlock ABI version, 0 without Landlock
    pub abi: i32,
    /// unprivileged user + network + mount namespaces work
    pub userns: bool,
}

pub fn caps() -> &'static Caps {
    static C: std::sync::OnceLock<Caps> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        let out = helper().and_then(|h| Command::new(h).args(["__sandbox", "--probe"]).output().ok());
        let text = out.map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
        let get = |k: &str| text.split_whitespace().find_map(|w| w.strip_prefix(k)).and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
        Caps { abi: get("abi="), userns: get("userns=") == 1 }
    })
}

/// The qh binary to run as the helper: this one (by /proc/self/exe, which still works after
/// `qh update` replaced the file), or QH_SANDBOX_HELPER. None in unit tests: the test binary
/// isn't qh.
pub fn helper() -> Option<PathBuf> {
    if let Some(h) = std::env::var_os("QH_SANDBOX_HELPER") {
        return Some(h.into());
    }
    (!cfg!(test)).then(|| PathBuf::from("/proc/self/exe"))
}

/// A tab's network-namespace holder: lives until the tab closes, or qh exits (its stdin closes).
struct Holder {
    /// the network it was made for: the proxy's port and socket, or "off"
    key: String,
    child: std::process::Child,
    /// the proxy bridge's port in the namespace: never forwarded out
    bridge: Option<u16>,
    /// the holder's door on the host's 127.0.0.1 (bound before it left the host's network), and
    /// the token that opens it
    door: u16,
    token: String,
    /// ports forwarded to the host's 127.0.0.1, each with its listeners' stop flag
    out: std::collections::HashMap<u16, std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for (p, stop) in self.out.drain() {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            // wake the accepts so they see it
            let _ = std::net::TcpStream::connect(("127.0.0.1", p));
            let _ = std::net::TcpStream::connect(("::1", p));
        }
    }
}

static HOLDERS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, Holder>>> = std::sync::LazyLock::new(Default::default);

fn holders() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, Holder>> {
    HOLDERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The pid of the process holding `tab`'s network namespace, started on first use. None (each
/// command gets a namespace of its own, as before) without unprivileged namespaces, with an open
/// network (no namespace at all), or if the holder can't start.
pub fn tab_netns(tab: &str, net: &Net, sock: Option<&Path>) -> Option<u32> {
    if *net == Net::Open || !caps().userns || std::env::var("QH_SANDBOX_NO_NS").as_deref() == Ok("1") {
        return None;
    }
    let token: String = crate::oauth::random()[..16].iter().map(|b| format!("{b:02x}")).collect();
    let (key, spec, bridge) = match net {
        Net::Proxy { port } => (format!("{port} {}", sock.map(|s| s.display().to_string()).unwrap_or_default()),
                                json!({"port": port, "sock": sock.map(|s| s.display().to_string())}), Some(*port)),
        _ => ("off".to_string(), json!({}), None),
    };
    let mut hs = holders();
    if let Some(h) = hs.get_mut(tab) {
        if h.key == key && matches!(h.child.try_wait(), Ok(None)) {
            return Some(h.child.id());
        }
    }
    hs.remove(tab); // the network changed, or the holder died: a new one
    let mut c = Command::new(helper()?);
    c.args(["__sandbox", "--holder", &spec.to_string()]).current_dir("/")
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null())
        .process_group(0); // not killed with a command's process group
    let mut child = c.spawn().ok()?;
    // the door's token on stdin, not argv: /proc/<pid>/cmdline is readable to anyone
    let _ = child.stdin.as_mut().map(|i| writeln!(i, "{token}"));
    let mut line = String::new();
    let ready = child.stdout.take().map(|o| std::io::BufRead::read_line(&mut std::io::BufReader::new(o), &mut line).is_ok()).unwrap_or(false);
    let door = line.trim().strip_prefix("ready ").and_then(|p| p.parse().ok());
    let h = Holder { key, child, bridge, door: door.unwrap_or(0), token, out: Default::default() };
    if !ready || door.is_none() {
        return None; // dropped: killed
    }
    let pid = h.child.id();
    hs.insert(tab.to_string(), h);
    Some(pid)
}

/// The tab closed: its namespace goes (its background tasks were already stopped).
pub fn close_tab(tab: &str) {
    let h = holders().remove(tab);
    drop(h);
}

/// TCP ports listening in a /proc/net/tcp or tcp6 table.
fn listening(table: &str) -> Vec<u16> {
    table.lines().skip(1).filter_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.get(3) == Some(&"0A")).then(|| u16::from_str_radix(f.get(1)?.rsplit(':').next()?, 16).ok()).flatten()
    }).collect()
}

/// The ports listening in a namespace (as `pid` sees it), but the bridge's.
fn ns_ports(pid: &str, bridge: Option<u16>) -> Vec<u16> {
    let mut v: Vec<u16> = ["tcp", "tcp6"].iter().flat_map(|t| listening(&std::fs::read_to_string(format!("/proc/{pid}/net/{t}")).unwrap_or_default()))
        .filter(|p| Some(*p) != bridge).collect();
    v.sort();
    v.dedup();
    v
}

/// The tab's own servers (ports its tasks listen on in its namespace), each forwarded to the same
/// port on the host's 127.0.0.1 and ::1 so the browser can open it. A port the host already uses
/// is left out: the browser would reach the host's server, not the tab's.
pub fn tab_ports(tab: &str) -> Vec<u16> {
    let mut hs = holders();
    let Some(h) = hs.get_mut(tab) else { return vec![] };
    let ports = ns_ports(&h.child.id().to_string(), h.bridge);
    for &p in &ports {
        if !h.out.contains_key(&p) {
            if let Some(stop) = forward(p, h.door, &h.token) {
                h.out.insert(p, stop);
            }
        }
    }
    ports.into_iter().filter(|p| h.out.contains_key(p)).collect()
}

/// Listen on the host's 127.0.0.1:port (and ::1 where there is one); each connection goes through
/// the holder's door to the same port inside.
fn forward(port: u16, door: u16, token: &str) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
    let v4 = std::net::TcpListener::bind(("127.0.0.1", port)).ok()?;
    let v6 = match std::net::TcpListener::bind(("::1", port)) {
        Ok(l) => Some(l),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => return None,
        Err(_) => None, // no IPv6 here
    };
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    for l in std::iter::once(v4).chain(v6) {
        let (stop, token) = (stop.clone(), token.to_string());
        std::thread::spawn(move || for c in l.incoming().flatten() {
            if stop.load(std::sync::atomic::Ordering::SeqCst) { return }
            let token = token.clone();
            std::thread::spawn(move || {
                let Ok(mut d) = std::net::TcpStream::connect(("127.0.0.1", door)) else { return };
                if d.write_all(format!("{token} {port}\n").as_bytes()).is_ok() {
                    pipe(c, d);
                }
            });
        });
    }
    Some(stop)
}

pub fn close_all() {
    let all = std::mem::take(&mut *holders());
    drop(all);
}

/// `qh __sandbox <policy> -- program args…`, or None when the helper can't run here. With `join`
/// (a holder's pid) the command enters that tab's network namespace instead of making its own.
pub fn command(p: &Policy, sock: Option<&Path>, join: Option<u32>, program: &Path, args: &[&str]) -> Option<Command> {
    let h = helper()?;
    let net = match &p.net {
        Net::Off => json!("off"),
        Net::Open => json!("open"),
        Net::Proxy { port } => json!({"port": port, "sock": sock.map(|s| s.display().to_string())}),
    };
    let paths = |v: &[PathBuf]| v.iter().map(|x| x.display().to_string()).collect::<Vec<_>>();
    // namespaces only where the probe saw them work end to end: on Ubuntu 24.04 AppArmor lets the
    // unshare itself through and then refuses what follows, leaving the helper unable to run anything
    let spec = json!({"write": paths(&p.write), "deny_read": paths(&p.deny_read), "protect": paths(&p.protect), "net": net,
                      "ns": caps().userns, "join": join});
    let mut c = Command::new(h);
    c.arg("__sandbox").arg(spec.to_string()).arg("--").arg(program).args(args);
    Some(c)
}

fn errno() -> std::io::Error {
    std::io::Error::last_os_error()
}

fn landlock_abi() -> i32 {
    // LANDLOCK_CREATE_RULESET_VERSION
    let v = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, std::ptr::null::<u8>(), 0usize, 1u32) };
    v.max(0) as i32
}

fn cpath(p: &Path) -> std::io::Result<CString> {
    CString::new(p.as_os_str().as_encoded_bytes()).map_err(|_| std::io::ErrorKind::InvalidInput.into())
}

fn write_file(path: &str, body: &str) -> std::io::Result<()> {
    std::fs::OpenOptions::new().write(true).open(path)?.write_all(body.as_bytes())
}

/// New user, mount and (unless the network is open) network namespaces, mapped to our own ids.
fn unshare(net: bool) -> std::io::Result<()> {
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let flags = libc::CLONE_NEWUSER | libc::CLONE_NEWNS | if net { libc::CLONE_NEWNET } else { 0 };
    if unsafe { libc::unshare(flags) } != 0 {
        return Err(errno());
    }
    write_file("/proc/self/setgroups", "deny")?;
    write_file("/proc/self/uid_map", &format!("{uid} {uid} 1"))?;
    write_file("/proc/self/gid_map", &format!("{gid} {gid} 1"))?;
    // our mounts stay ours: nothing propagates back to the real system
    if unsafe { libc::mount(std::ptr::null(), c"/".as_ptr(), std::ptr::null(), libc::MS_REC | libc::MS_PRIVATE, std::ptr::null()) } != 0 {
        return Err(errno());
    }
    if net {
        lo_up()?;
    }
    Ok(())
}

/// Enter the user and network namespaces of the holder `pid`, then a mount namespace of our own.
/// setns into a user namespace needs a single-threaded caller: the helper is, at this point.
fn enter(pid: u32) -> std::io::Result<()> {
    for (ns, flag) in [("user", libc::CLONE_NEWUSER), ("net", libc::CLONE_NEWNET)] {
        let f = std::fs::File::open(format!("/proc/{pid}/ns/{ns}"))?;
        if unsafe { libc::setns(f.as_raw_fd(), flag) } != 0 {
            return Err(errno());
        }
    }
    if unsafe { libc::unshare(libc::CLONE_NEWNS) } != 0 {
        return Err(errno());
    }
    if unsafe { libc::mount(std::ptr::null(), c"/".as_ptr(), std::ptr::null(), libc::MS_REC | libc::MS_PRIVATE, std::ptr::null()) } != 0 {
        return Err(errno());
    }
    Ok(())
}

/// A new network namespace starts with loopback down.
fn lo_up() -> std::io::Result<()> {
    let s = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if s < 0 {
        return Err(errno());
    }
    let s = unsafe { OwnedFd::from_raw_fd(s) };
    let mut req: libc::ifreq = unsafe { std::mem::zeroed() };
    for (d, b) in req.ifr_name.iter_mut().zip(b"lo\0") {
        *d = *b as libc::c_char;
    }
    if unsafe { libc::ioctl(s.as_raw_fd(), libc::SIOCGIFFLAGS, &mut req) } != 0 {
        return Err(errno());
    }
    unsafe { req.ifr_ifru.ifru_flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short };
    if unsafe { libc::ioctl(s.as_raw_fd(), libc::SIOCSIFFLAGS, &req) } != 0 {
        return Err(errno());
    }
    Ok(())
}

/// Bind `p` over itself read-only. In a user namespace the mount's locked flags (nosuid, nodev…)
/// must be repeated or the remount is refused.
fn ro_bind(p: &Path) -> std::io::Result<()> {
    let c = cpath(p)?;
    if unsafe { libc::mount(c.as_ptr(), c.as_ptr(), std::ptr::null(), libc::MS_BIND | libc::MS_REC, std::ptr::null()) } != 0 {
        return Err(errno());
    }
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    unsafe { libc::statvfs(c.as_ptr(), &mut st) };
    let keep = [(libc::ST_NOSUID, libc::MS_NOSUID), (libc::ST_NODEV, libc::MS_NODEV), (libc::ST_NOEXEC, libc::MS_NOEXEC),
                (libc::ST_NOATIME, libc::MS_NOATIME), (libc::ST_NODIRATIME, libc::MS_NODIRATIME), (libc::ST_RELATIME, libc::MS_RELATIME)];
    let flags = keep.iter().filter(|(s, _)| st.f_flag & *s != 0).fold(0, |f, (_, m)| f | m);
    if unsafe { libc::mount(std::ptr::null(), c.as_ptr(), std::ptr::null(), libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | flags, std::ptr::null()) } != 0 {
        return Err(errno());
    }
    Ok(())
}

/// Inside the namespace, 127.0.0.1:port forwards each connection to the proxy's Unix socket outside.
fn bridge(port: u16, sock: PathBuf) -> std::io::Result<()> {
    let l = std::net::TcpListener::bind(("127.0.0.1", port))?;
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let sock = sock.clone();
            std::thread::spawn(move || {
                let Ok(u) = std::os::unix::net::UnixStream::connect(&sock) else { return };
                pipe(c, u);
            });
        }
    });
    Ok(())
}

/// A stream `pipe` can copy both ways.
trait Duplex: std::io::Read + Write + Send + Sized + 'static {
    fn dup(&self) -> std::io::Result<Self>;
    fn close_write(&self);
}

impl Duplex for std::net::TcpStream {
    fn dup(&self) -> std::io::Result<Self> { self.try_clone() }
    fn close_write(&self) { let _ = self.shutdown(std::net::Shutdown::Write); }
}

impl Duplex for std::os::unix::net::UnixStream {
    fn dup(&self) -> std::io::Result<Self> { self.try_clone() }
    fn close_write(&self) { let _ = self.shutdown(std::net::Shutdown::Write); }
}

/// Copy `a` ⇄ `b` until both sides are done.
fn pipe(mut a: impl Duplex, mut b: impl Duplex) {
    let (Ok(mut a2), Ok(mut b2)) = (a.dup(), b.dup()) else { return };
    let up = std::thread::spawn(move || { let _ = std::io::copy(&mut a2, &mut b2); b2.close_write(); });
    let _ = std::io::copy(&mut b, &mut a);
    a.close_write();
    let _ = up.join();
}

/// The holder's door (bound on the host's 127.0.0.1 before it left the host's network): qh sends
/// "<token> <port>" and is joined to that port inside, if a server of the tab listens there and
/// it isn't the proxy bridge. Nothing else in the namespace can be reached through it.
fn door(l: std::net::TcpListener, token: String, bridge: Option<u16>) {
    std::thread::spawn(move || for c in l.incoming().flatten() {
        let token = token.clone();
        std::thread::spawn(move || {
            let mut line = vec![];
            let mut r = std::io::Read::take(&c, 80);
            let mut b = [0u8; 1];
            while let Ok(1) = std::io::Read::read(&mut r, &mut b) {
                if b[0] == b'\n' { break }
                line.push(b[0]);
            }
            let line = String::from_utf8_lossy(&line).to_string();
            let Some((t, p)) = line.split_once(' ') else { return };
            let Ok(port) = p.parse::<u16>() else { return };
            if t != token || !ns_ports("self", bridge).contains(&port) { return }
            let Ok(s) = std::net::TcpStream::connect(("127.0.0.1", port)).or_else(|_| std::net::TcpStream::connect(("::1", port))) else { return };
            pipe(c, s);
        });
    });
}

struct Ruleset {
    fd: OwnedFd,
    all: u64,
    file: u64,
}

impl Ruleset {
    fn new(abi: i32, connect_port: Option<Option<u16>>) -> std::io::Result<Ruleset> {
        let (all, file) = fs_rights(abi);
        let net = if abi >= 4 && connect_port.is_some() { NET_CONNECT_TCP } else { 0 };
        // `all` is what folders get granted; FS_RESOLVE_UNIX is only handled, so nothing grants it
        let handled = all | if unix_guard(abi) { FS_RESOLVE_UNIX } else { 0 };
        let attr = RulesetAttr { fs: handled, net, scoped: if abi >= 6 { SCOPE_ABSTRACT_UNIX | SCOPE_SIGNAL } else { 0 } };
        let size = if abi >= 6 { 24 } else if abi >= 4 { 16 } else { 8 };
        let fd = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, &attr, size as usize, 0u32) };
        if fd < 0 {
            return Err(errno());
        }
        let r = Ruleset { fd: unsafe { OwnedFd::from_raw_fd(fd as i32) }, all, file };
        if let Some(Some(port)) = connect_port.filter(|_| net != 0) {
            let a = NetPort { access: NET_CONNECT_TCP, port: port as u64 };
            if unsafe { libc::syscall(libc::SYS_landlock_add_rule, r.fd.as_raw_fd(), RULE_NET_PORT, &a, 0u32) } != 0 {
                return Err(errno());
            }
        }
        Ok(r)
    }

    fn add(&self, p: &Path, access: u64) -> std::io::Result<()> {
        let c = cpath(p)?;
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(errno());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let dir = std::fs::metadata(p).is_ok_and(|m| m.is_dir());
        let a = PathBeneath { access: if dir { access & self.all } else { access & self.file }, fd: fd.as_raw_fd() };
        if unsafe { libc::syscall(libc::SYS_landlock_add_rule, self.fd.as_raw_fd(), RULE_PATH_BENEATH, &a, 0u32) } != 0 {
            return Err(errno());
        }
        Ok(())
    }

    /// Grant `access` on `dir` minus the `deny` paths beneath it: Landlock only allows, so a denied
    /// path is left out by granting each of its siblings instead, down to it. Symlinks are skipped:
    /// what they point at is governed by its own place in the tree.
    fn carve(&self, dir: &Path, access: u64, deny: &[PathBuf]) {
        if deny.iter().any(|d| d == dir) {
            return;
        }
        if !deny.iter().any(|d| d.starts_with(dir)) {
            let _ = self.add(dir, access);
            return;
        }
        // the folder itself stays listable (`ls ~`, `find ~`), or a command can't even see what's in
        // home; Landlock passes READ_DIR down, so a secret folder's names show but never its contents
        let _ = self.add(dir, access & FS_READ_DIR);
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                self.carve(&e.path(), access, deny);
            } else if !t.is_symlink() && !deny.contains(&e.path()) {
                let _ = self.add(&e.path(), access);
            }
        }
    }
}

/// Landlock can refuse outside Unix sockets (pathname ones by FS_RESOLVE_UNIX, abstract ones by
/// SCOPE_ABSTRACT_UNIX), so seccomp may let the command make its own.
fn unix_guard(abi: i32) -> bool {
    abi >= 9 && std::env::var("QH_SANDBOX_NO_UNIX").as_deref() != Ok("1")
}

/// seccomp: refuse io_uring always, new Unix sockets unless `unix` (Landlock guards them then), and
/// UDP/raw sockets when `udp` is false.
/// Another architecture's syscalls (32-bit binaries) are refused outright: their numbers differ.
fn seccomp_filter(udp: bool, unix: bool) -> Vec<libc::sock_filter> {
    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xC000_00B7;
    #[derive(Clone, Copy, PartialEq)]
    enum J { Next, Skip, Allow, Deny }
    use J::*;
    let (ld, ret, and) = ((libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16, (libc::BPF_RET | libc::BPF_K) as u16,
                          (libc::BPF_ALU | libc::BPF_AND | libc::BPF_K) as u16);
    let (jeq, jge) = ((libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16, (libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K) as u16);
    // seccomp_data: nr @0, arch @4, args[0] @16, args[1] @24 (low halves, little-endian)
    let mut p: Vec<(u16, u32, J, J)> = vec![(ld, 4, Next, Next), (jeq, ARCH, Next, Deny), (ld, 0, Next, Next)];
    if cfg!(target_arch = "x86_64") {
        p.push((jge, 0x4000_0000, Deny, Next)); // x32: the same numbers with bit 30 set
    }
    p.extend([(jeq, libc::SYS_io_uring_setup as u32, Deny, Next), (jeq, libc::SYS_socket as u32, Next, Allow),
              (ld, 16, Next, Next), (jeq, libc::AF_UNIX as u32, if unix { Allow } else { Deny }, Next)]);
    if !udp {
        p.extend([(jeq, libc::AF_INET as u32, Skip, Next), (jeq, libc::AF_INET6 as u32, Next, Allow),
                  (ld, 24, Next, Next), (and, 0xf, Next, Next), (jeq, libc::SOCK_STREAM as u32, Allow, Deny)]);
    }
    let (allow, deny) = (p.len(), p.len() + 1);
    let mut f: Vec<libc::sock_filter> = p.iter().enumerate().map(|(i, &(code, k, t, e))| {
        let off = |j: J| match j { Next => 0, Skip => 1, Allow => (allow - i - 1) as u8, Deny => (deny - i - 1) as u8 };
        libc::sock_filter { code, jt: off(t), jf: off(e), k }
    }).collect();
    f.push(libc::sock_filter { code: ret, jt: 0, jf: 0, k: libc::SECCOMP_RET_ALLOW });
    f.push(libc::sock_filter { code: ret, jt: 0, jf: 0, k: libc::SECCOMP_RET_ERRNO | libc::EPERM as u32 });
    f
}

/// What the helper was asked to do, parsed from its argument.
fn parse(spec: &str) -> Option<(Policy, Option<PathBuf>, bool, Option<u32>)> {
    let v: Value = serde_json::from_str(spec).ok()?;
    let paths = |k: &str| v[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(PathBuf::from)).collect::<Vec<_>>();
    let (net, sock) = match &v["net"] {
        Value::String(s) if s == "open" => (Net::Open, None),
        Value::Object(o) => (Net::Proxy { port: o.get("port")?.as_u64()? as u16 }, o.get("sock").and_then(|s| s.as_str()).map(PathBuf::from)),
        _ => (Net::Off, None),
    };
    let join = v["join"].as_u64().and_then(|p| u32::try_from(p).ok());
    Some((Policy { write: paths("write"), deny_read: paths("deny_read"), protect: paths("protect"), net, local_ports: vec![] }, sock, v["ns"] == true, join))
}

/// `qh __sandbox --probe` or `qh __sandbox <policy> -- program args…`. Fails closed: if the
/// sandbox can't be set up the command doesn't run.
pub fn helper_main(args: &[String]) -> i32 {
    let fail = |e: String| { eprintln!("qh sandbox: {e}"); 126 };
    if args.first().map(String::as_str) == Some("--probe") {
        let abi = landlock_abi();
        let ns = unshare(true).is_ok();
        println!("abi={abi} userns={}", ns as i32);
        return 0;
    }
    if args.first().map(String::as_str) == Some("--holder") {
        return holder_main(args.get(1).map(String::as_str).unwrap_or("{}"));
    }
    let (Some(spec), Some(dash)) = (args.first(), args.iter().position(|a| a == "--")) else { return fail("usage".into()) };
    let Some((p, sock, try_ns, join)) = parse(spec) else { return fail("bad policy".into()) };
    let Some(prog) = args.get(dash + 1) else { return fail("no command".into()) };
    let abi = landlock_abi();
    if abi < 1 {
        return fail("this kernel has no Landlock (5.13+ with landlock in lsm=)".into());
    }
    // QH_SANDBOX_NO_NS=1: behave as on a system without unprivileged namespaces (tests, CI)
    let ns = try_ns && std::env::var("QH_SANDBOX_NO_NS").as_deref() != Ok("1");
    if ns {
        let made = match join {
            Some(pid) if p.net != Net::Open => enter(pid),
            _ => unshare(p.net != Net::Open),
        };
        if let Err(e) = made {
            return fail(format!("namespaces: {e}")); // half set up: don't run anything
        }
    }
    if ns {
        for x in p.protect.iter().filter(|x| x.exists()) {
            if let Err(e) = ro_bind(x) {
                return fail(format!("can't protect {}: {e}", x.display()));
            }
        }
        // a joined namespace already has the holder's bridge
        if let (Net::Proxy { port }, Some(sock), None) = (&p.net, sock, join) {
            if let Err(e) = bridge(*port, sock) {
                return fail(format!("network bridge: {e}"));
            }
        }
    }
    // without a network namespace Landlock holds TCP to the proxy's port (or nothing)
    let connect = match (&p.net, ns) {
        (Net::Open, _) | (_, true) => None,
        (Net::Proxy { port }, false) => Some(Some(*port)),
        (Net::Off, false) => Some(None),
    };
    let rs = match Ruleset::new(abi, connect) {
        Ok(r) => r,
        Err(e) => return fail(format!("landlock: {e}")),
    };
    let read = FS_EXECUTE | FS_READ_FILE | FS_READ_DIR | FS_IOCTL_DEV;
    rs.carve(Path::new("/"), read, &p.deny_read);
    for w in &p.write {
        rs.carve(w, rs.all, &p.deny_read);
    }
    let _ = rs.add(Path::new("/dev"), read | FS_WRITE_FILE | FS_TRUNCATE);
    let filter = seccomp_filter(ns || p.net == Net::Open, unix_guard(abi));
    let fd = rs.fd.as_raw_fd();
    let mut cmd = Command::new(prog);
    cmd.args(&args[dash + 2..]);
    // runs in the forked child just before exec: only syscalls, no allocation
    unsafe {
        cmd.pre_exec(move || {
            let prog = libc::sock_fprog { len: filter.len() as u16, filter: filter.as_ptr() as *mut _ };
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::syscall(libc::SYS_landlock_restrict_self, fd, 0u32) != 0
                || libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &prog as *const libc::sock_fprog) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    // whatever this command leaves running goes with it, wherever it went (setsid, a double fork:
    // orphans come to this process): a leftover could write protected files after they're checked
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
        let on_term: extern "C" fn(libc::c_int) = term_seen;
        libc::signal(libc::SIGTERM, on_term as *const () as libc::sighandler_t);
    }
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return fail(format!("{prog}: {e}")),
    };
    let code = wait_for(child.id() as libc::pid_t);
    let left = stop_leftovers();
    if left > 0 && code < 128 {
        eprintln!("qh sandbox: stopped {left} process(es) this command left running; start a server with background=true");
    }
    code
}

static TERM_SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn term_seen(_: libc::c_int) {
    TERM_SEEN.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// The command's exit code, reaping orphans meanwhile; 143 if qh asked to stop it.
fn wait_for(pid: libc::pid_t) -> i32 {
    let mut pause = 1;
    loop {
        let mut st = 0;
        let r = unsafe { libc::waitpid(-1, &mut st, libc::WNOHANG) };
        if r == pid {
            return if libc::WIFEXITED(st) { libc::WEXITSTATUS(st) } else { 128 + libc::WTERMSIG(st) };
        }
        if r < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD) {
            return 126;
        }
        if TERM_SEEN.load(std::sync::atomic::Ordering::SeqCst) {
            return 143;
        }
        if r <= 0 {
            std::thread::sleep(std::time::Duration::from_millis(pause));
            pause = (pause * 2).min(20);
        }
    }
}

/// This process's descendants, from /proc: (pid, parent) of every process, walked from here.
fn descendants() -> Vec<libc::pid_t> {
    let all: Vec<(libc::pid_t, libc::pid_t)> = std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| {
        let pid: libc::pid_t = e.file_name().to_str()?.parse().ok()?;
        let stat = std::fs::read_to_string(e.path().join("stat")).ok()?;
        // pid (name, which may hold spaces and parens) state ppid …
        let ppid = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()?;
        Some((pid, ppid))
    }).collect();
    let mut out = vec![];
    let mut todo = vec![unsafe { libc::getpid() }];
    while let Some(p) = todo.pop() {
        for (c, _) in all.iter().filter(|(_, pp)| *pp == p) {
            out.push(*c);
            todo.push(*c);
        }
    }
    out
}

/// Kill every descendant, again until none are left (a fork can race the scan). How many there were.
fn stop_leftovers() -> usize {
    // what is finishing anyway (git's own maintenance after a commit) gets a moment; this is safe
    // because protected files are checked only after this process ends
    if !TERM_SEEN.load(std::sync::atomic::Ordering::SeqCst) {
        for _ in 0..20 {
            unsafe { while libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) > 0 {} }
            if descendants().is_empty() {
                return 0;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    let mut seen = std::collections::HashSet::new();
    for _ in 0..200 {
        let kids = descendants();
        if kids.is_empty() {
            break;
        }
        for k in kids {
            seen.insert(k);
            unsafe { libc::kill(k, libc::SIGKILL) };
        }
        unsafe { while libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) > 0 {} }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    seen.len()
}

fn holder_main(spec: &str) -> i32 {
    let v: Value = serde_json::from_str(spec).unwrap_or_default();
    let mut token = String::new();
    let _ = std::io::stdin().read_line(&mut token);
    // the door stays on the host's network: bound before we leave it
    let d = match std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| Ok((l.local_addr()?.port(), l))) {
        Ok(d) => d,
        Err(e) => { eprintln!("qh sandbox holder: door: {e}"); return 126 }
    };
    if let Err(e) = unshare(true) {
        eprintln!("qh sandbox holder: {e}");
        return 126;
    }
    let bridge_port = v["port"].as_u64().map(|p| p as u16);
    if let (Some(port), Some(sock)) = (bridge_port, v["sock"].as_str()) {
        if let Err(e) = bridge(port, sock.into()) {
            eprintln!("qh sandbox holder: network bridge: {e}");
            return 126;
        }
    }
    let token = token.trim().to_string();
    if token.len() >= 32 {
        door(d.1, token, bridge_port);
    }
    println!("ready {}", d.0);
    let _ = std::io::stdout().flush();
    let mut buf = [0u8; 64];
    while matches!(std::io::Read::read(&mut std::io::stdin(), &mut buf), Ok(n) if n > 0) {}
    0
}

/// For /sandbox: what's enforced on this machine.
pub fn describe() -> String {
    let c = caps();
    let unix = if unix_guard(c.abi) {
        "\nUnix sockets: a command may make its own (Chrome, Electron, test servers); ones made outside (D-Bus, docker, ssh-agent, Wayland) refuse"
    } else {
        "\nUnix sockets: refused (Landlock before ABI 9 can't tell a command's own from a daemon's), so Chrome and Electron need unsandboxed"
    };
    let s: String = match (c.abi, c.userns) {
        (0, _) => "not enforced: this kernel has no Landlock (needs Linux 5.13+ with landlock in the lsm= list)".into(),
        (a, true) => format!("Landlock ABI {a} + own network and mount namespaces + seccomp; a tab's commands share one network \
namespace, so they reach servers the tab started in the background, and nothing else on localhost"),
        (a, false) if a >= 4 => format!("Landlock ABI {a} + seccomp; no unprivileged namespaces, so the network is held to the proxy's port and protected paths are restored after each command"),
        (a, false) => format!("Landlock ABI {a} + seccomp; no unprivileged namespaces and Landlock before ABI 4, so TCP isn't confined (only UDP is blocked)"),
    };
    if c.abi == 0 { s } else { s + unix }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_round_trips_through_the_helper_argument() {
        let p = Policy { write: vec!["/w".into()], deny_read: vec!["/h/.ssh".into()], protect: vec!["/w/.git/hooks".into()], net: Net::Proxy { port: 4321 }, local_ports: vec![] };
        std::env::set_var("QH_SANDBOX_HELPER", "/bin/true");
        let c = command(&p, Some(Path::new("/tmp/s.sock")), Some(4242), Path::new("bash"), &["-c", "ls"]).unwrap();
        let args: Vec<String> = c.get_args().map(|a| a.to_string_lossy().to_string()).collect();
        let (q, sock, _, join) = parse(&args[1]).unwrap();
        assert_eq!(join, Some(4242));
        assert_eq!((q.write, q.deny_read, q.protect, q.net), (p.write, p.deny_read, p.protect, p.net));
        assert_eq!(sock, Some(PathBuf::from("/tmp/s.sock")));
        assert_eq!(&args[2..], ["--", "bash", "-c", "ls"]);
    }

    #[test]
    fn only_listening_ports_count() {
        let t = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100007F:1645 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1 1\n\
   1: 0100007F:A2B1 0100007F:1645 01 00000000:00000000 00:00000000 00000000  1000        0 2 1\n\
   0: 00000000000000000000000001000000:0050 00000000000000000000000000000000:0000 0A 0 0 0 1000 0 3 1\n";
        assert_eq!(listening(t), [5701, 80], "the established connection's port isn't a server");
    }

    #[test]
    fn seccomp_jumps_stay_in_the_program() {
        for (udp, unix) in [(true, true), (true, false), (false, true), (false, false)] {
            let f = seccomp_filter(udp, unix);
            for (i, ins) in f.iter().enumerate() {
                if ins.code as u32 & libc::BPF_JMP != 0 && ins.code as u32 & 0x07 == libc::BPF_JMP {
                    assert!(i + 1 + (ins.jt.max(ins.jf) as usize) < f.len(), "jump out of range at {i}");
                }
            }
            assert_eq!(f[f.len() - 2].k, libc::SECCOMP_RET_ALLOW);
        }
    }
}
