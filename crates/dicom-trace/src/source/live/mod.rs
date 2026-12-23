//! Live capture (plan-65 §6): libpcap/Npcap loaded at runtime, so the
//! binary builds and starts without it. Safe Rust over [`ffi`].

#[allow(unsafe_code)]
mod ffi;

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub use ffi::{Interface, PcapLib};

use super::{Linktype, Next, PacketSource, RawPacket, SourceError};

/// Bytes captured per packet: whole jumbo frames and TSO super-segments.
pub const SNAPLEN: i32 = 262_144;
/// Kernel buffer, raised against drops in bursts.
const BUFFER_SIZE: i32 = 64 << 20;
/// Read timeout and poll interval: the latency of *Stop*.
const READ_TIMEOUT: Duration = Duration::from_millis(100);
/// Packets buffered between the capture thread and the pipeline.
const CHANNEL_CAPACITY: usize = 8192;
/// A failed load is retried at most this often.
const RETRY_AFTER: Duration = Duration::from_secs(5);

static LIBRARY: OnceLock<Arc<PcapLib>> = OnceLock::new();
static LAST_FAILURE: Mutex<Option<(Instant, String)>> = Mutex::new(None);

/// The process-wide libpcap. Only a success is cached; a failure is retried
/// after [`RETRY_AFTER`], so installing Npcap/libpcap needs no restart.
pub fn library() -> Result<Arc<PcapLib>, String> {
    if let Some(lib) = LIBRARY.get() {
        return Ok(Arc::clone(lib));
    }
    let mut last = LAST_FAILURE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, reason)) = last.as_ref()
        && at.elapsed() < RETRY_AFTER
    {
        return Err(reason.clone());
    }
    match PcapLib::load() {
        Ok(lib) => {
            log::info!("trace: loaded {}", lib.version());
            *last = None;
            Ok(Arc::clone(LIBRARY.get_or_init(|| Arc::new(lib))))
        }
        Err(detail) => {
            log::debug!("trace: libpcap not loadable: {detail}");
            let reason = format!("{NOT_INSTALLED}\n\n({detail})");
            *last = Some((Instant::now(), reason.clone()));
            Err(reason)
        }
    }
}

const NOT_INSTALLED: &str = not_installed_for(Platform::NATIVE);

/// The platforms whose capture guidance differs (plan-66 §2: texts take the
/// platform as a value, so every platform's text is tested on every host).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    Windows,
    MacOs,
}

impl Platform {
    #[cfg(windows)]
    pub const NATIVE: Platform = Platform::Windows;
    #[cfg(target_os = "macos")]
    pub const NATIVE: Platform = Platform::MacOs;
    /// Linux, and any other unix (unchanged from before plan-66).
    #[cfg(not(any(windows, target_os = "macos")))]
    pub const NATIVE: Platform = Platform::Linux;
}

/// Why no capture library loaded; [`library`] appends the raw load errors.
const fn not_installed_for(platform: Platform) -> &'static str {
    match platform {
        Platform::Windows => {
            "Live capture needs Npcap (npcap.com). Opening capture files works without it."
        }
        Platform::Linux => {
            "Live capture needs libpcap (package libpcap0.8 or libpcap). Opening capture files \
             works without it."
        }
        Platform::MacOs => "libpcap is part of macOS but could not be loaded.",
    }
}

/// Whether live capture can work here (plan-65 §6.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveAvailability {
    /// No libpcap/Npcap could be loaded.
    Unavailable { reason: String },
    /// The library is there, the process may not capture: Linux lacks
    /// `CAP_NET_RAW`, macOS lacks access to `/dev/bpf*`.
    NeedsRights { version: String, hint: String },
    Available {
        version: String,
        /// E.g. legacy WinPcap instead of Npcap.
        warning: Option<String>,
    },
}

/// Loads the library and checks capture rights. Opens no interface; cheap,
/// but call it off the UI thread.
pub fn probe() -> LiveAvailability {
    let lib = match library() {
        Ok(lib) => lib,
        Err(reason) => return LiveAvailability::Unavailable { reason },
    };
    let version = lib.version().to_owned();
    if lacks_capture_rights() {
        return LiveAvailability::NeedsRights {
            version,
            hint: rights_hint(),
        };
    }
    let warning = version.starts_with("WinPcap").then(|| {
        "WinPcap is unmaintained and unreliable on current Windows; install Npcap instead \
         (npcap.com)."
            .to_owned()
    });
    LiveAvailability::Available { version, warning }
}

/// Linux: bit 13 (`CAP_NET_RAW`) of the effective capabilities. Root has it.
#[cfg(target_os = "linux")]
fn lacks_capture_rights() -> bool {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return false;
    };
    status
        .lines()
        .find_map(|l| l.strip_prefix("CapEff:"))
        .and_then(|v| u64::from_str_radix(v.trim(), 16).ok())
        .is_some_and(|caps| caps & (1 << 13) == 0)
}

/// macOS: read/write access to `/dev/bpf0` (Wireshark's ChmodBPF grants it
/// to the `access_bpf` group). Root has it.
#[cfg(target_os = "macos")]
fn lacks_capture_rights() -> bool {
    ffi::lacks_bpf_access()
}

/// Elsewhere there is no way to tell without trying (Windows admin-only
/// Npcap surfaces at *Start*).
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn lacks_capture_rights() -> bool {
    false
}

/// The capture-rights guidance for this platform and binary.
pub fn rights_hint() -> String {
    rights_hint_for(Platform::NATIVE, &current_exe_text())
}

/// The command that grants capture rights to this binary, where one is
/// offered (Linux only).
pub fn rights_command() -> Option<String> {
    rights_command_for(Platform::NATIVE, &current_exe_text())
}

/// The capture-rights guidance on `platform` for the binary `exe`.
pub fn rights_hint_for(platform: Platform, exe: &str) -> String {
    match platform {
        Platform::Windows => "Npcap refused access. If it was installed with “Restrict Npcap \
                              driver's access to Administrators only”, reinstall it without that \
                              option, or start the browser as administrator."
            .to_owned(),
        Platform::Linux => format!(
            "Live capture needs the capture capabilities on the browser binary. Run once:\n\n{}\n\n\
             A rebuild or update of the binary removes them again. Don't run the browser as root.",
            setcap_command_for(exe)
        ),
        // No command: a one-off `sudo chmod o+rw /dev/bpf*` gives every local
        // user capture access and is lost at reboot (plan-66 M3).
        Platform::MacOs => "Live capture needs access to the packet-capture devices \
                            (/dev/bpf*). Install ChmodBPF, which ships with Wireshark, then log \
                            out and back in (group membership). Don't run the browser with sudo."
            .to_owned(),
    }
}

/// The command that grants capture rights on `platform` to the binary `exe`.
pub fn rights_command_for(platform: Platform, exe: &str) -> Option<String> {
    match platform {
        Platform::Linux => Some(setcap_command_for(exe)),
        Platform::Windows | Platform::MacOs => None,
    }
}

/// The file capabilities live capture needs (Linux).
const CAPTURE_CAPS: &str = "cap_net_raw,cap_net_admin+eip";

/// `sudo setcap cap_net_raw,cap_net_admin+eip '<exe>'`.
fn setcap_command_for(exe: &str) -> String {
    format!("sudo setcap {CAPTURE_CAPS} '{exe}'")
}

fn current_exe_text() -> String {
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "/path/to/dicom_browser".to_owned())
}

/// Linux: sets the capture capabilities on the browser binary through
/// `pkexec`, which asks for the password in a desktop dialog. Blocks until
/// that is answered, so call it off the UI thread. File capabilities apply
/// when a binary starts: the running process keeps lacking them until the
/// browser is restarted.
pub fn grant_rights() -> Result<(), String> {
    let exe =
        std::env::current_exe().map_err(|e| format!("Could not locate the browser binary: {e}"))?;
    if on_nosuid_mount(&exe) {
        return Err(format!(
            "{} is on a file system mounted nosuid, where Linux ignores file capabilities. \
             Install the browser elsewhere (e.g. under your home directory).",
            exe.display()
        ));
    }
    // The caller's PATH often lacks the sbin directories.
    let setcap = ["/usr/sbin/setcap", "/sbin/setcap", "/usr/bin/setcap"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
        .unwrap_or("setcap");
    let out = std::process::Command::new("pkexec")
        .args([setcap, CAPTURE_CAPS])
        .arg(&exe)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| {
            format!("Could not run pkexec ({e}). Copy the command and run it in a terminal.")
        })?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    match out.status.code() {
        Some(0) => Ok(()),
        Some(126) => Err("The authorization dialog was dismissed.".to_owned()),
        Some(127) => Err(format!(
            "Not authorized ({}). Copy the command and run it in a terminal.",
            stderr.trim()
        )),
        _ => Err(format!("setcap failed: {}", stderr.trim())),
    }
}

/// Whether `path` lies on a mount with the `nosuid` option, which makes the
/// kernel ignore file capabilities. `false` when it can't be told.
fn on_nosuid_mount(path: &std::path::Path) -> bool {
    let Ok(info) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return false;
    };
    let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    mount_options_of(&info, &path).is_some_and(|opts| opts.split(',').any(|o| o == "nosuid"))
}

/// The per-mount options of the deepest mount point containing `path`, from
/// `/proc/self/mountinfo` text (field 5 is the mount point, 6 the options).
fn mount_options_of<'a>(mountinfo: &'a str, path: &std::path::Path) -> Option<&'a str> {
    mountinfo
        .lines()
        .filter_map(|l| {
            let mut f = l.split(' ');
            let point = f.nth(4)?.replace("\\040", " ");
            let opts = f.next()?;
            path.starts_with(&point).then_some((point.len(), opts))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, opts)| opts)
}

/// Capture devices; needs no rights.
pub fn interfaces() -> Result<Vec<Interface>, String> {
    library()?.interfaces()
}

/// Validates a BPF expression (Ethernet link type), without rights.
pub fn check_filter(filter: &str) -> Result<(), String> {
    if filter.trim().is_empty() {
        return Ok(());
    }
    library()?.check_filter(Linktype::ETHERNET.0, SNAPLEN, filter)
}

/// Comma/space separated ports.
pub fn parse_ports(text: &str) -> Result<Vec<u16>, String> {
    text.split([',', ' ', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse::<u16>()
                .map_err(|_| format!("“{s}” is not a port number"))
        })
        .collect()
}

/// The capture filter from the toolbar fields:
/// `tcp and (host A and host B) and (port p or …)`. Empty fields drop out.
pub fn build_filter(host_a: &str, host_b: &str, ports: &str) -> Result<String, String> {
    let host = |s: &str| -> Result<Option<IpAddr>, String> {
        let s = s.trim();
        if s.is_empty() {
            return Ok(None);
        }
        s.parse()
            .map(Some)
            .map_err(|_| format!("“{s}” is not an IP address"))
    };
    let mut parts = vec!["tcp".to_owned()];
    match (host(host_a)?, host(host_b)?) {
        (Some(a), Some(b)) => parts.push(format!("(host {a} and host {b})")),
        (Some(h), None) | (None, Some(h)) => parts.push(format!("host {h}")),
        (None, None) => {}
    }
    let ports = parse_ports(ports)?;
    if !ports.is_empty() {
        let list: Vec<String> = ports.iter().map(|p| format!("port {p}")).collect();
        parts.push(format!("({})", list.join(" or ")));
    }
    Ok(parts.join(" and "))
}

/// Turns a failed activation into something the user can act on, with the
/// raw libpcap text kept.
fn describe_open_error(e: &ffi::ActivateError, device: &str) -> String {
    let what = match e.code {
        ffi::PCAP_ERROR_PERM_DENIED | ffi::PCAP_ERROR_PROMISC_PERM_DENIED => rights_hint(),
        ffi::PCAP_ERROR_NO_SUCH_DEVICE => {
            format!("The interface {device} no longer exists. Refresh the interface list.")
        }
        ffi::PCAP_ERROR_IFACE_NOT_UP => format!("The interface {device} is down."),
        _ if cfg!(windows) && e.text.to_lowercase().contains("access") => rights_hint(),
        _ => format!("Could not start capturing on {device}."),
    };
    format!("{what}\n\nlibpcap: {}", e.text)
}

#[derive(Debug, Clone)]
pub struct LiveConfig {
    /// `pcap_create` device name.
    pub interface: String,
    /// BPF expression; empty captures everything.
    pub filter: String,
}

/// A running live capture: a capture thread reading libpcap into a bounded
/// channel. Every packet that doesn't fit is counted (D1), as are the
/// kernel's and the interface's drops.
pub struct LiveSource {
    rx: Receiver<RawPacket>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    dropped_here: Arc<AtomicU64>,
    dropped_kernel: Arc<AtomicU64>,
    error: Arc<Mutex<Option<String>>>,
    linktype: Linktype,
}

impl LiveSource {
    /// Opens and activates the interface on the capture thread (which then
    /// owns the handle) and starts reading. Returns libpcap's warnings.
    pub fn open(cfg: &LiveConfig) -> Result<(LiveSource, Vec<String>), String> {
        let lib = library()?;
        let opts = ffi::OpenOptions {
            device: cfg.interface.clone(),
            snaplen: SNAPLEN,
            promisc: true,
            timeout_ms: READ_TIMEOUT.as_millis() as i32,
            buffer_size: BUFFER_SIZE,
            immediate: true,
            filter: cfg.filter.clone(),
        };
        let (tx, rx) = mpsc::sync_channel(CHANNEL_CAPACITY);
        let (ready_tx, ready_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let dropped_here = Arc::new(AtomicU64::new(0));
        let dropped_kernel = Arc::new(AtomicU64::new(0));
        let error = Arc::new(Mutex::new(None));
        let device = cfg.interface.clone();
        let thread = {
            let (stop, here, kernel, error) = (
                stop.clone(),
                dropped_here.clone(),
                dropped_kernel.clone(),
                error.clone(),
            );
            std::thread::Builder::new()
                .name("dicom-trace-capture".into())
                .spawn(move || {
                    let handle = match lib.open(&opts) {
                        Ok((handle, warnings)) => {
                            let _ = ready_tx.send(Ok((handle.linktype(), warnings)));
                            handle
                        }
                        Err(e) => {
                            let _ = ready_tx.send(Err(describe_open_error(&e, &device)));
                            return;
                        }
                    };
                    capture_loop(handle, tx, &stop, &here, &kernel, &error);
                })
                .map_err(|e| e.to_string())?
        };
        match ready_rx.recv() {
            Ok(Ok((linktype, warnings))) => Ok((
                LiveSource {
                    rx,
                    stop,
                    thread: Some(thread),
                    dropped_here,
                    dropped_kernel,
                    error,
                    linktype,
                },
                warnings,
            )),
            Ok(Err(message)) => {
                let _ = thread.join();
                Err(message)
            }
            Err(_) => {
                let _ = thread.join();
                Err("the capture thread ended unexpectedly".to_owned())
            }
        }
    }

    pub fn linktype(&self) -> Linktype {
        self.linktype
    }
}

fn capture_loop(
    mut handle: ffi::PcapHandle,
    tx: SyncSender<RawPacket>,
    stop: &AtomicBool,
    dropped_here: &AtomicU64,
    dropped_kernel: &AtomicU64,
    error: &Mutex<Option<String>>,
) {
    let mut last_stats = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        match handle.next_packet(READ_TIMEOUT) {
            Ok(Some(packet)) => match tx.try_send(packet) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(_)) => {
                    dropped_here.fetch_add(1, Ordering::Relaxed);
                }
                Err(mpsc::TrySendError::Disconnected(_)) => break,
            },
            Ok(None) => {}
            Err(e) => {
                log::warn!("trace: live capture failed: {e}");
                *error.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
                break;
            }
        }
        if last_stats.elapsed() >= Duration::from_secs(1) {
            last_stats = Instant::now();
            if let Some(s) = handle.stats() {
                let lost = u64::from(s.dropped) + u64::from(s.if_dropped);
                dropped_kernel.store(lost, Ordering::Relaxed);
            }
        }
    }
    if let Some(s) = handle.stats() {
        dropped_kernel.store(
            u64::from(s.dropped) + u64::from(s.if_dropped),
            Ordering::Relaxed,
        );
    }
}

impl PacketSource for LiveSource {
    fn next(&mut self) -> Result<Next, SourceError> {
        match self.rx.recv_timeout(READ_TIMEOUT) {
            Ok(packet) => Ok(Next::Packet(packet)),
            Err(RecvTimeoutError::Timeout) => Ok(Next::Idle),
            Err(RecvTimeoutError::Disconnected) => {
                match self.error.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    Some(e) => Err(SourceError::Live(e)),
                    None => Ok(Next::End),
                }
            }
        }
    }

    fn dropped(&self) -> u64 {
        self.dropped_here.load(Ordering::Relaxed) + self.dropped_kernel.load(Ordering::Relaxed)
    }
}

impl Drop for LiveSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_builder() {
        assert_eq!(build_filter("", "", "").unwrap(), "tcp");
        assert_eq!(
            build_filter("10.0.0.1", "10.0.0.2", "104, 11112").unwrap(),
            "tcp and (host 10.0.0.1 and host 10.0.0.2) and (port 104 or port 11112)"
        );
        assert_eq!(
            build_filter("", " fe80::1 ", "4242").unwrap(),
            "tcp and host fe80::1 and (port 4242)"
        );
        assert!(
            build_filter("pacs.local", "", "")
                .unwrap_err()
                .contains("not an IP")
        );
        assert!(build_filter("", "", "104 x").unwrap_err().contains("“x”"));
        assert_eq!(
            parse_ports("104;11112 4242").unwrap(),
            vec![104, 11112, 4242]
        );
    }

    #[test]
    fn open_errors_are_actionable() {
        let e = ffi::ActivateError {
            code: ffi::PCAP_ERROR_NO_SUCH_DEVICE,
            text: "No such device exists".into(),
        };
        let msg = describe_open_error(&e, "eth9");
        assert!(
            msg.contains("eth9")
                && msg.contains("Refresh")
                && msg.contains("No such device exists")
        );
        let e = ffi::ActivateError {
            code: ffi::PCAP_ERROR_PERM_DENIED,
            text: "socket: Operation not permitted".into(),
        };
        let msg = describe_open_error(&e, "eth0");
        if cfg!(target_os = "linux") {
            assert!(msg.contains("setcap cap_net_raw,cap_net_admin+eip"));
        }
        if cfg!(target_os = "macos") {
            assert!(msg.contains("ChmodBPF") && !msg.contains("setcap"));
        }
    }

    #[test]
    fn rights_texts_per_platform() {
        let exe = "/opt/dicom browser/dicom_browser";
        let mac = rights_hint_for(Platform::MacOs, exe);
        assert!(mac.contains("ChmodBPF") && mac.contains("/dev/bpf*"));
        assert!(!mac.contains("setcap") && !mac.contains(exe));
        assert_eq!(rights_command_for(Platform::MacOs, exe), None);

        // Linux and Windows: the texts from before plan-66.
        assert_eq!(
            rights_command_for(Platform::Linux, exe).as_deref(),
            Some("sudo setcap cap_net_raw,cap_net_admin+eip '/opt/dicom browser/dicom_browser'")
        );
        assert_eq!(
            rights_hint_for(Platform::Linux, exe),
            "Live capture needs the capture capabilities on the browser binary. Run once:\n\n\
             sudo setcap cap_net_raw,cap_net_admin+eip '/opt/dicom browser/dicom_browser'\n\n\
             A rebuild or update of the binary removes them again. Don't run the browser as root."
        );
        assert_eq!(rights_command_for(Platform::Windows, exe), None);
        assert_eq!(
            rights_hint_for(Platform::Windows, exe),
            "Npcap refused access. If it was installed with “Restrict Npcap driver's access to \
             Administrators only”, reinstall it without that option, or start the browser as \
             administrator."
        );
    }

    #[test]
    fn not_installed_texts_per_platform() {
        let mac = not_installed_for(Platform::MacOs);
        assert!(mac.contains("part of macOS") && !mac.contains("package"));
        assert!(not_installed_for(Platform::Linux).contains("libpcap0.8"));
        assert!(not_installed_for(Platform::Windows).contains("npcap.com"));
    }

    #[test]
    fn deepest_mount_wins() {
        let info = "\
22 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw
40 22 8:2 / /mnt/data rw,nosuid,nodev shared:2 - ext4 /dev/sda2 rw
41 22 8:3 / /mnt/my\\040disk rw,nosuid shared:3 - ext4 /dev/sda3 rw";
        let opts = |p: &str| mount_options_of(info, std::path::Path::new(p));
        assert_eq!(opts("/home/u/app/dicom_browser"), Some("rw,relatime"));
        assert_eq!(opts("/mnt/data/dev/x"), Some("rw,nosuid,nodev"));
        assert_eq!(opts("/mnt/database/x"), Some("rw,relatime"));
        assert_eq!(opts("/mnt/my disk/x"), Some("rw,nosuid"));
    }

    #[test]
    fn probe_never_panics() {
        let a = probe();
        eprintln!("{a:?}");
        if let LiveAvailability::NeedsRights { hint, .. } = a {
            if cfg!(target_os = "linux") {
                assert!(hint.contains("setcap"));
            }
            if cfg!(target_os = "macos") {
                assert!(hint.contains("ChmodBPF"));
            }
        }
    }
}
