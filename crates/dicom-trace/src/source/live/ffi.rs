//! Runtime-loaded libpcap / Npcap (plan-65 §6.1.3, decision D). The only
//! module of the crate with `unsafe`; everything it exports is safe.
//!
//! Invariants:
//! - **Copy out.** Strings, packet data and address lists returned by libpcap
//!   are copied into owned values before the next libpcap call; no pointer
//!   into libpcap memory outlives the call that produced it.
//! - **Free with the same library.** `pcap_freealldevs`, `pcap_freecode` and
//!   `pcap_close` release what libpcap allocated, on every path (RAII).
//! - **One thread per handle.** A [`PcapHandle`] is `Send` but not `Sync`:
//!   only the thread that owns it calls into its `pcap_t`.
//! - **Never unloaded.** A [`PcapLib`] is cached process-wide (`OnceLock`), so
//!   the library outlives every handle and function pointer taken from it.
//! - `pcap_compile` was not thread-safe before libpcap 1.8: it runs under
//!   [`COMPILE_LOCK`].

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use crate::source::{Linktype, RawPacket};

const PCAP_ERRBUF_SIZE: usize = 256;
const PCAP_CHAR_ENC_UTF_8: c_uint = 1;
const PCAP_NETMASK_UNKNOWN: u32 = 0xFFFF_FFFF;
const PCAP_IF_LOOPBACK: u32 = 0x1;
const PCAP_IF_UP: u32 = 0x2;
const PCAP_IF_RUNNING: u32 = 0x4;

pub(crate) const PCAP_ERROR_NO_SUCH_DEVICE: c_int = -5;
pub(crate) const PCAP_ERROR_PERM_DENIED: c_int = -8;
pub(crate) const PCAP_ERROR_IFACE_NOT_UP: c_int = -9;
pub(crate) const PCAP_ERROR_PROMISC_PERM_DENIED: c_int = -11;
pub(crate) const PCAP_WARNING_PROMISC_NOTSUP: c_int = 2;

const AF_INET: u16 = 2;
/// `sizeof(struct sockaddr_in)`.
const SOCKADDR_IN_LEN: usize = 16;
/// `sizeof(struct sockaddr_in6)`: the most of a `sockaddr` ever read.
const SOCKADDR_IN6_LEN: usize = 28;

/// How a `struct sockaddr` begins on a platform (plan-66 M2). A value, not a
/// struct definition, so every layout is tested on every host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "only NATIVE is built outside tests")
)]
pub(crate) enum SockaddrLayout {
    /// `sa_family: u16`; `AF_INET6` = 10.
    Linux,
    /// `sa_family: u16`; `AF_INET6` = 23.
    Windows,
    /// `sa_len: u8, sa_family: u8`; `AF_INET6` = 30 (macOS; other BSDs share
    /// the header but not that value).
    Bsd,
}

impl SockaddrLayout {
    #[cfg(windows)]
    pub(crate) const NATIVE: SockaddrLayout = SockaddrLayout::Windows;
    #[cfg(target_os = "macos")]
    pub(crate) const NATIVE: SockaddrLayout = SockaddrLayout::Bsd;
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) const NATIVE: SockaddrLayout = SockaddrLayout::Linux;

    fn af_inet6(self) -> u16 {
        match self {
            SockaddrLayout::Linux => 10,
            SockaddrLayout::Windows => 23,
            SockaddrLayout::Bsd => 30,
        }
    }

    /// The address family from the first two bytes of a `sockaddr`.
    fn family(self, header: [u8; 2]) -> u16 {
        match self {
            SockaddrLayout::Bsd => u16::from(header[1]),
            SockaddrLayout::Linux | SockaddrLayout::Windows => u16::from_ne_bytes(header),
        }
    }

    /// How many bytes of the `sockaddr` starting with `header` may be read.
    /// BSD: `sa_len`, clamped to 2..=28 (the header itself up to a
    /// `sockaddr_in6`). Others: 28 for `AF_INET6`, else 16.
    pub(crate) fn sockaddr_len(self, header: [u8; 2]) -> usize {
        match self {
            SockaddrLayout::Bsd => usize::from(header[0]).clamp(2, SOCKADDR_IN6_LEN),
            SockaddrLayout::Linux | SockaddrLayout::Windows => {
                if self.family(header) == self.af_inet6() {
                    SOCKADDR_IN6_LEN
                } else {
                    SOCKADDR_IN_LEN
                }
            }
        }
    }
}

static COMPILE_LOCK: Mutex<()> = Mutex::new(());

#[repr(C)]
struct PcapT {
    _opaque: [u8; 0],
}

/// `struct timeval`: `long` members, so 2×i64 on 64-bit unix, 2×i32 on Windows.
#[cfg(unix)]
type Timeval = libc::timeval;
#[cfg(windows)]
#[repr(C)]
#[derive(Clone, Copy)]
struct Timeval {
    tv_sec: i32,
    tv_usec: i32,
}

#[repr(C)]
struct PcapPkthdr {
    ts: Timeval,
    caplen: u32,
    len: u32,
}

/// Npcap's header adds three counters under `_WIN32`; allocate them so a
/// library writing the long layout can't overrun the buffer.
#[repr(C)]
#[derive(Default)]
struct PcapStat {
    ps_recv: c_uint,
    ps_drop: c_uint,
    ps_ifdrop: c_uint,
    #[cfg(windows)]
    ps_capt: c_uint,
    #[cfg(windows)]
    ps_sent: c_uint,
    #[cfg(windows)]
    ps_netdrop: c_uint,
}

#[repr(C)]
struct PcapIf {
    next: *mut PcapIf,
    name: *mut c_char,
    description: *mut c_char,
    addresses: *mut PcapAddr,
    flags: u32,
}

#[repr(C)]
struct PcapAddr {
    next: *mut PcapAddr,
    addr: *mut SockaddrOpaque,
    netmask: *mut SockaddrOpaque,
    broadaddr: *mut SockaddrOpaque,
    dstaddr: *mut SockaddrOpaque,
}

/// A `struct sockaddr`, read as bytes through [`SockaddrLayout`]: no Rust
/// struct claims a layout that is wrong on some target.
#[repr(C)]
struct SockaddrOpaque {
    _opaque: [u8; 0],
}

/// Opaque to us; zero-initialised, filled by `pcap_compile`.
#[repr(C)]
struct BpfProgram {
    bf_len: c_uint,
    bf_insns: *mut c_void,
}

type FnLibVersion = unsafe extern "C" fn() -> *const c_char;
type FnFindAllDevs = unsafe extern "C" fn(*mut *mut PcapIf, *mut c_char) -> c_int;
type FnFreeAllDevs = unsafe extern "C" fn(*mut PcapIf);
type FnCreate = unsafe extern "C" fn(*const c_char, *mut c_char) -> *mut PcapT;
type FnSetInt = unsafe extern "C" fn(*mut PcapT, c_int) -> c_int;
type FnActivate = unsafe extern "C" fn(*mut PcapT) -> c_int;
type FnGetErr = unsafe extern "C" fn(*mut PcapT) -> *mut c_char;
type FnDatalink = unsafe extern "C" fn(*mut PcapT) -> c_int;
type FnCompile =
    unsafe extern "C" fn(*mut PcapT, *mut BpfProgram, *const c_char, c_int, u32) -> c_int;
type FnSetFilter = unsafe extern "C" fn(*mut PcapT, *mut BpfProgram) -> c_int;
type FnFreeCode = unsafe extern "C" fn(*mut BpfProgram);
type FnNextEx = unsafe extern "C" fn(*mut PcapT, *mut *mut PcapPkthdr, *mut *const u8) -> c_int;
type FnStats = unsafe extern "C" fn(*mut PcapT, *mut PcapStat) -> c_int;
type FnSetNonBlock = unsafe extern "C" fn(*mut PcapT, c_int, *mut c_char) -> c_int;
type FnClose = unsafe extern "C" fn(*mut PcapT);
type FnOpenDead = unsafe extern "C" fn(c_int, c_int) -> *mut PcapT;
type FnInit = unsafe extern "C" fn(c_uint, *mut c_char) -> c_int;
#[cfg(unix)]
type FnSelectableFd = unsafe extern "C" fn(*mut PcapT) -> c_int;

struct Api {
    lib_version: FnLibVersion,
    findalldevs: FnFindAllDevs,
    freealldevs: FnFreeAllDevs,
    create: FnCreate,
    set_snaplen: FnSetInt,
    set_promisc: FnSetInt,
    set_timeout: FnSetInt,
    activate: FnActivate,
    geterr: FnGetErr,
    datalink: FnDatalink,
    compile: FnCompile,
    setfilter: FnSetFilter,
    freecode: FnFreeCode,
    next_ex: FnNextEx,
    stats: FnStats,
    #[cfg_attr(windows, allow(dead_code))]
    setnonblock: FnSetNonBlock,
    close: FnClose,
    open_dead: FnOpenDead,
    // Optional: degrade gracefully when the library is older.
    set_immediate_mode: Option<FnSetInt>,
    set_buffer_size: Option<FnSetInt>,
    #[cfg(unix)]
    get_selectable_fd: Option<FnSelectableFd>,
}

/// A loaded libpcap/Npcap.
pub struct PcapLib {
    api: Api,
    version: String,
    // Last field: dropped after nothing can call into it any more.
    _lib: libloading::Library,
}

/// Owned copy of one `pcap_if_t`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interface {
    /// What `pcap_create` takes (`eth0`, `\Device\NPF_{…}`).
    pub name: String,
    pub description: Option<String>,
    pub addresses: Vec<IpAddr>,
    pub loopback: bool,
    pub up: bool,
    pub running: bool,
}

pub(crate) struct OpenOptions {
    pub device: String,
    pub snaplen: c_int,
    pub promisc: bool,
    pub timeout_ms: c_int,
    pub buffer_size: c_int,
    pub immediate: bool,
    pub filter: String,
}

/// `pcap_activate` (or a later setup step) failed.
#[derive(Debug)]
pub(crate) struct ActivateError {
    /// The `PCAP_ERROR_*` code, or -1 for other failures.
    pub code: c_int,
    pub text: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Stats {
    pub received: u32,
    pub dropped: u32,
    pub if_dropped: u32,
}

/// Library file names, most specific first. Absolute paths only on Windows:
/// a bare `wpcap.dll` would be searched next to the exe first (DLL planting).
/// macOS: absolute paths, the system library first (a hardened-runtime build
/// can only load that one). From macOS 11 it lives only in the dyld shared
/// cache, so it isn't checked on disk: `dlopen` decides (plan-66 M1).
fn candidates() -> Vec<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    {
        [
            "/usr/lib/libpcap.A.dylib",
            "/usr/lib/libpcap.dylib",
            "/opt/homebrew/opt/libpcap/lib/libpcap.dylib",
            "/usr/local/opt/libpcap/lib/libpcap.dylib",
        ]
        .iter()
        .map(std::path::PathBuf::from)
        .collect()
    }
    #[cfg(windows)]
    {
        let mut buf = [0u16; 260];
        // SAFETY: the buffer and its length match; the call writes at most
        // `len` UTF-16 units and returns how many it wrote (0 on failure).
        let n = unsafe {
            windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(
                buf.as_mut_ptr(),
                buf.len() as u32,
            )
        } as usize;
        if n == 0 || n >= buf.len() {
            return Vec::new();
        }
        let system = std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n]));
        vec![
            system.join("Npcap").join("wpcap.dll"),
            system.join("wpcap.dll"),
        ]
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        ["libpcap.so.1", "libpcap.so.0.8", "libpcap.so"]
            .iter()
            .map(std::path::PathBuf::from)
            .collect()
    }
}

fn open_library(path: &std::path::Path) -> Result<libloading::Library, libloading::Error> {
    #[cfg(windows)]
    {
        use libloading::os::windows::{
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, Library,
        };
        // SAFETY: wpcap.dll's initialisation routines have no preconditions;
        // the flags make its dependency Packet.dll resolve from its own folder.
        unsafe {
            Library::load_with_flags(
                path,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        }
        .map(Into::into)
    }
    #[cfg(not(windows))]
    {
        // SAFETY: libpcap's initialisers have no preconditions.
        unsafe { libloading::Library::new(path) }
    }
}

/// # Safety
/// `T` must be the exact function-pointer type of the C symbol `name`.
unsafe fn required<T: Copy>(lib: &libloading::Library, name: &str) -> Result<T, String> {
    let cname = format!("{name}\0");
    // SAFETY: forwarded to the caller.
    unsafe { lib.get::<T>(cname.as_bytes()) }
        .map(|s| *s)
        .map_err(|e| format!("symbol {name} missing: {e}"))
}

/// # Safety
/// As [`required`].
unsafe fn optional<T: Copy>(lib: &libloading::Library, name: &str) -> Option<T> {
    // SAFETY: forwarded to the caller.
    unsafe { required(lib, name) }.ok()
}

fn c_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: libpcap returns NUL-terminated strings; copied out at once.
    Some(
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned(),
    )
}

fn errbuf_text(buf: &[c_char; PCAP_ERRBUF_SIZE]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Decodes an `AF_INET`/`AF_INET6` address from the bytes of a `sockaddr`
/// laid out as `layout` (a u16 family in native byte order, or BSD's
/// `sa_len` + u8 family; addresses in network byte order). BSD: a record
/// whose `sa_len` is shorter than its family's struct yields `None`.
pub(crate) fn decode_sockaddr(bytes: &[u8], layout: SockaddrLayout) -> Option<IpAddr> {
    let header = [*bytes.first()?, *bytes.get(1)?];
    let family = layout.family(header);
    let bytes = match layout {
        SockaddrLayout::Bsd => {
            let need = match family {
                AF_INET => SOCKADDR_IN_LEN,
                f if f == layout.af_inet6() => SOCKADDR_IN6_LEN,
                _ => return None,
            };
            if usize::from(header[0]) < need {
                return None;
            }
            bytes.get(..need)?
        }
        SockaddrLayout::Linux | SockaddrLayout::Windows => bytes,
    };
    if family == AF_INET {
        let a: [u8; 4] = bytes.get(4..8)?.try_into().ok()?;
        Some(IpAddr::V4(Ipv4Addr::from(a)))
    } else if family == layout.af_inet6() {
        let a: [u8; 16] = bytes.get(8..24)?.try_into().ok()?;
        Some(IpAddr::V6(Ipv6Addr::from(a)))
    } else {
        None
    }
}

/// macOS: whether this process lacks read/write access to `/dev/bpf0`
/// (plan-66 M3). A permission check only: the device isn't opened, so a busy
/// `bpf0` doesn't matter. `false` when the device is missing (*Start* then
/// reports).
#[cfg(target_os = "macos")]
pub(crate) fn lacks_bpf_access() -> bool {
    const BPF0: &CStr = c"/dev/bpf0";
    // SAFETY: a NUL-terminated path that outlives the call; access() only
    // reads it.
    if unsafe { libc::access(BPF0.as_ptr(), libc::R_OK | libc::W_OK) } == 0 {
        return false;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT)
}

impl PcapLib {
    /// Loads the first candidate library that has every required symbol.
    pub fn load() -> Result<PcapLib, String> {
        let mut errors = Vec::new();
        for path in candidates() {
            let lib = match open_library(&path) {
                Ok(lib) => lib,
                Err(e) => {
                    errors.push(format!("{}: {e}", path.display()));
                    continue;
                }
            };
            match Self::bind(lib) {
                Ok(pcap) => return Ok(pcap),
                Err(e) => errors.push(format!("{}: {e}", path.display())),
            }
        }
        Err(errors.join("; "))
    }

    fn bind(lib: libloading::Library) -> Result<PcapLib, String> {
        // SAFETY: each type matches the libpcap ≥ 1.0 prototype of its symbol.
        let api = unsafe {
            Api {
                lib_version: required(&lib, "pcap_lib_version")?,
                findalldevs: required(&lib, "pcap_findalldevs")?,
                freealldevs: required(&lib, "pcap_freealldevs")?,
                create: required(&lib, "pcap_create")?,
                set_snaplen: required(&lib, "pcap_set_snaplen")?,
                set_promisc: required(&lib, "pcap_set_promisc")?,
                set_timeout: required(&lib, "pcap_set_timeout")?,
                activate: required(&lib, "pcap_activate")?,
                geterr: required(&lib, "pcap_geterr")?,
                datalink: required(&lib, "pcap_datalink")?,
                compile: required(&lib, "pcap_compile")?,
                setfilter: required(&lib, "pcap_setfilter")?,
                freecode: required(&lib, "pcap_freecode")?,
                next_ex: required(&lib, "pcap_next_ex")?,
                stats: required(&lib, "pcap_stats")?,
                setnonblock: required(&lib, "pcap_setnonblock")?,
                close: required(&lib, "pcap_close")?,
                open_dead: required(&lib, "pcap_open_dead")?,
                set_immediate_mode: optional(&lib, "pcap_set_immediate_mode"),
                set_buffer_size: optional(&lib, "pcap_set_buffer_size"),
                #[cfg(unix)]
                get_selectable_fd: optional(&lib, "pcap_get_selectable_fd"),
            }
        };
        // SAFETY: as above; called once, before any other libpcap call.
        if let Some(init) = unsafe { optional::<FnInit>(&lib, "pcap_init") } {
            let mut errbuf = [0 as c_char; PCAP_ERRBUF_SIZE];
            // SAFETY: errbuf has PCAP_ERRBUF_SIZE bytes as required.
            if unsafe { init(PCAP_CHAR_ENC_UTF_8, errbuf.as_mut_ptr()) } != 0 {
                log::debug!("trace: pcap_init: {}", errbuf_text(&errbuf));
            }
        }
        // SAFETY: returns a static NUL-terminated string.
        let version = c_string(unsafe { (api.lib_version)() }).unwrap_or_default();
        Ok(PcapLib {
            api,
            version,
            _lib: lib,
        })
    }

    /// `pcap_lib_version()`, e.g. "libpcap version 1.10.4" or "Npcap version 1.79, …".
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Capture devices with their addresses. Needs no capture rights.
    pub fn interfaces(&self) -> Result<Vec<Interface>, String> {
        let mut head: *mut PcapIf = std::ptr::null_mut();
        let mut errbuf = [0 as c_char; PCAP_ERRBUF_SIZE];
        // SAFETY: out-pointer and errbuf as the prototype requires.
        if unsafe { (self.api.findalldevs)(&mut head, errbuf.as_mut_ptr()) } != 0 {
            return Err(errbuf_text(&errbuf));
        }
        let mut out = Vec::new();
        let mut cur = head;
        while !cur.is_null() {
            // SAFETY: a node of the list findalldevs returned, alive until
            // freealldevs below; every field is copied out.
            let dev = unsafe { &*cur };
            let mut addresses = Vec::new();
            let mut a = dev.addresses;
            while !a.is_null() {
                // SAFETY: as above.
                let addr = unsafe { &*a };
                if !addr.addr.is_null() {
                    let layout = SockaddrLayout::NATIVE;
                    // SAFETY: a non-null sockaddr from libpcap, alive until
                    // freealldevs; every layout's header (u16 family, or
                    // sa_len + family) is 2 bytes. Byte-aligned read.
                    let header = unsafe { std::ptr::read(addr.addr as *const [u8; 2]) };
                    let len = layout.sockaddr_len(header);
                    // SAFETY: `len` bytes of that sockaddr. BSD: at most its
                    // own sa_len (or the 2 header bytes already read), never
                    // more than 28. Linux/Windows: the size its family
                    // implies (sockaddr_in6 = 28, other families ≥ 16).
                    let bytes = unsafe { std::slice::from_raw_parts(addr.addr as *const u8, len) };
                    addresses.extend(decode_sockaddr(bytes, layout));
                }
                a = addr.next;
            }
            out.push(Interface {
                name: c_string(dev.name).unwrap_or_default(),
                description: c_string(dev.description),
                addresses,
                loopback: dev.flags & PCAP_IF_LOOPBACK != 0,
                up: dev.flags & PCAP_IF_UP != 0,
                running: dev.flags & PCAP_IF_RUNNING != 0,
            });
            cur = dev.next;
        }
        // SAFETY: the list from findalldevs, freed exactly once.
        unsafe { (self.api.freealldevs)(head) };
        Ok(out)
    }

    /// Compiles `filter` against a dead handle: validates it without capture
    /// rights or an interface.
    pub fn check_filter(&self, linktype: u32, snaplen: i32, filter: &str) -> Result<(), String> {
        // SAFETY: returns a handle owned by the guard below, or null.
        let p = unsafe { (self.api.open_dead)(linktype as c_int, snaplen) };
        if p.is_null() {
            return Err("pcap_open_dead failed".to_owned());
        }
        let dead = Closer { lib: self, p };
        compile(self, dead.p, filter).map(drop)
    }

    /// Creates, configures and activates a live handle. Warnings (e.g.
    /// promiscuous mode not supported) come back with the handle.
    pub(crate) fn open(
        self: &Arc<Self>,
        opts: &OpenOptions,
    ) -> Result<(PcapHandle, Vec<String>), ActivateError> {
        let err = |text: String| ActivateError { code: -1, text };
        let device = CString::new(opts.device.as_str()).map_err(|e| err(e.to_string()))?;
        let mut errbuf = [0 as c_char; PCAP_ERRBUF_SIZE];
        // SAFETY: NUL-terminated device name and an errbuf of the right size.
        let p = unsafe { (self.api.create)(device.as_ptr(), errbuf.as_mut_ptr()) };
        if p.is_null() {
            return Err(err(errbuf_text(&errbuf)));
        }
        let mut handle = PcapHandle {
            lib: Arc::clone(self),
            p,
            linktype: Linktype(0),
            #[cfg(unix)]
            poll_fd: None,
        };
        let a = &self.api;
        // SAFETY: `p` is a created, not yet activated handle owned by `handle`.
        unsafe {
            (a.set_snaplen)(p, opts.snaplen);
            (a.set_promisc)(p, c_int::from(opts.promisc));
            (a.set_timeout)(p, opts.timeout_ms);
            if let Some(f) = a.set_buffer_size {
                f(p, opts.buffer_size);
            }
            if opts.immediate
                && let Some(f) = a.set_immediate_mode
            {
                f(p, 1);
            }
        }
        // SAFETY: as above.
        let rc = unsafe { (a.activate)(p) };
        let mut warnings = Vec::new();
        if rc < 0 {
            return Err(ActivateError {
                code: rc,
                text: handle.last_error(),
            });
        }
        if rc > 0 {
            warnings.push(if rc == PCAP_WARNING_PROMISC_NOTSUP {
                "Promiscuous mode is not supported on this interface: traffic between \
                 other hosts may not be visible."
                    .to_owned()
            } else {
                format!("libpcap warning {rc}: {}", handle.last_error())
            });
        }
        // SAFETY: activated handle.
        handle.linktype = Linktype(unsafe { (a.datalink)(p) } as u32);
        if !opts.filter.trim().is_empty() {
            let mut prog = compile(self, p, &opts.filter).map_err(err)?;
            // SAFETY: a program compiled for this handle.
            if unsafe { (a.setfilter)(p, &mut prog.0) } != 0 {
                return Err(err(handle.last_error()));
            }
        }
        #[cfg(unix)]
        if let Some(fd_fn) = a.get_selectable_fd {
            // SAFETY: activated handle; errbuf of the right size.
            let fd = unsafe { fd_fn(p) };
            if fd >= 0 && unsafe { (a.setnonblock)(p, 1, errbuf.as_mut_ptr()) } == 0 {
                handle.poll_fd = Some(fd);
            }
        }
        Ok((handle, warnings))
    }
}

/// Closes a handle on drop (for the dead handle of `check_filter`).
struct Closer<'a> {
    lib: &'a PcapLib,
    p: *mut PcapT,
}

/// A compiled filter, freed on drop.
struct Program<'a>(BpfProgram, &'a PcapLib);

impl Drop for Program<'_> {
    fn drop(&mut self) {
        // SAFETY: filled by a successful pcap_compile, freed once.
        unsafe { (self.1.api.freecode)(&mut self.0) };
    }
}

/// Compiles `filter` for the (live or dead) handle `p`.
fn compile<'a>(lib: &'a PcapLib, p: *mut PcapT, filter: &str) -> Result<Program<'a>, String> {
    let text = CString::new(filter).map_err(|e| e.to_string())?;
    let mut prog = BpfProgram {
        bf_len: 0,
        bf_insns: std::ptr::null_mut(),
    };
    let _guard = COMPILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // SAFETY: valid handle, zeroed program, NUL-terminated expression.
    let rc = unsafe { (lib.api.compile)(p, &mut prog, text.as_ptr(), 1, PCAP_NETMASK_UNKNOWN) };
    if rc != 0 {
        // SAFETY: valid handle; the message is copied out at once.
        return Err(c_string(unsafe { (lib.api.geterr)(p) }).unwrap_or_default());
    }
    Ok(Program(prog, lib))
}

impl Drop for Closer<'_> {
    fn drop(&mut self) {
        // SAFETY: a handle from open_dead, closed once.
        unsafe { (self.lib.api.close)(self.p) };
    }
}

/// An activated live capture handle. Owned by one thread at a time.
pub struct PcapHandle {
    lib: Arc<PcapLib>,
    p: *mut PcapT,
    linktype: Linktype,
    /// Non-blocking mode with a selectable fd: wait with `poll()`.
    #[cfg(unix)]
    poll_fd: Option<c_int>,
}

// SAFETY: the pcap_t is used by whichever single thread owns the handle;
// libpcap handles carry no thread affinity. Not `Sync`: never shared.
unsafe impl Send for PcapHandle {}

impl PcapHandle {
    pub fn linktype(&self) -> Linktype {
        self.linktype
    }

    fn last_error(&self) -> String {
        // SAFETY: valid handle; copied out at once.
        c_string(unsafe { (self.lib.api.geterr)(self.p) }).unwrap_or_default()
    }

    /// The next packet, waiting at most about `wait` for one.
    pub(crate) fn next_packet(&mut self, wait: Duration) -> Result<Option<RawPacket>, String> {
        if let Some(p) = self.read_one()? {
            return Ok(Some(p));
        }
        #[cfg(unix)]
        if let Some(fd) = self.poll_fd {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd.
            let rc = unsafe { libc::poll(&mut pfd, 1, wait.as_millis() as c_int) };
            if rc < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    return Err(format!("poll: {e}"));
                }
            }
            return self.read_one();
        }
        // Blocking mode: pcap_next_ex already waited for the read timeout.
        let _ = wait;
        Ok(None)
    }

    fn read_one(&mut self) -> Result<Option<RawPacket>, String> {
        let mut hdr: *mut PcapPkthdr = std::ptr::null_mut();
        let mut data: *const u8 = std::ptr::null();
        // SAFETY: valid handle and out-pointers.
        match unsafe { (self.lib.api.next_ex)(self.p, &mut hdr, &mut data) } {
            1 => {
                // SAFETY: on 1 both pointers are valid until the next call;
                // the header and `caplen` bytes are copied out here.
                let (ts, caplen, len) = unsafe { ((*hdr).ts, (*hdr).caplen, (*hdr).len) };
                let bytes = unsafe { std::slice::from_raw_parts(data, caplen as usize) }.to_vec();
                let secs = Duration::from_secs(ts.tv_sec.max(0) as u64);
                let micros = Duration::from_micros(ts.tv_usec.max(0) as u64);
                Ok(Some(RawPacket {
                    ts: UNIX_EPOCH + secs + micros,
                    linktype: self.linktype,
                    data: bytes,
                    orig_len: len,
                }))
            }
            0 => Ok(None),
            -2 => Err("capture ended".to_owned()),
            _ => Err(self.last_error()),
        }
    }

    /// Kernel/driver counters since activation.
    pub(crate) fn stats(&mut self) -> Option<Stats> {
        let mut s = PcapStat::default();
        // SAFETY: valid handle; `s` has (at least) the platform's layout.
        if unsafe { (self.lib.api.stats)(self.p, &mut s) } != 0 {
            return None;
        }
        Some(Stats {
            received: s.ps_recv,
            dropped: s.ps_drop,
            if_dropped: s.ps_ifdrop,
        })
    }
}

impl Drop for PcapHandle {
    fn drop(&mut self) {
        // SAFETY: the handle's pcap_t, closed exactly once.
        unsafe { (self.lib.api.close)(self.p) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn struct_layouts_match_the_c_headers() {
        #[cfg(all(unix, target_pointer_width = "64"))]
        {
            assert_eq!(size_of::<PcapPkthdr>(), 24);
            assert_eq!(offset_of!(PcapPkthdr, caplen), 16);
            assert_eq!(size_of::<PcapStat>(), 12);
        }
        #[cfg(windows)]
        {
            assert_eq!(size_of::<PcapPkthdr>(), 16);
            assert_eq!(offset_of!(PcapPkthdr, caplen), 8);
            assert_eq!(size_of::<PcapStat>(), 24);
        }
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(offset_of!(PcapIf, flags), 32);
            assert_eq!(size_of::<PcapAddr>(), 40);
            assert_eq!(size_of::<BpfProgram>(), 16);
        }
        assert_eq!(
            offset_of!(PcapPkthdr, len),
            offset_of!(PcapPkthdr, caplen) + 4
        );
    }

    #[test]
    fn sockaddr_decoding() {
        let v6_addr = "fe80::1".parse::<Ipv6Addr>().unwrap().octets();
        // Linux and Windows: u16 family, AF_INET6 = 10 / 23.
        for (layout, af_inet6) in [
            (SockaddrLayout::Linux, 10u16),
            (SockaddrLayout::Windows, 23),
        ] {
            let mut v4 = [0u8; 16];
            v4[..2].copy_from_slice(&AF_INET.to_ne_bytes());
            v4[4..8].copy_from_slice(&[192, 168, 1, 7]);
            assert_eq!(
                decode_sockaddr(&v4, layout),
                Some("192.168.1.7".parse().unwrap())
            );
            assert_eq!(layout.sockaddr_len([v4[0], v4[1]]), 16);
            let mut v6 = [0u8; 28];
            v6[..2].copy_from_slice(&af_inet6.to_ne_bytes());
            v6[8..24].copy_from_slice(&v6_addr);
            assert_eq!(
                decode_sockaddr(&v6, layout),
                Some("fe80::1".parse().unwrap())
            );
            assert_eq!(layout.sockaddr_len([v6[0], v6[1]]), 28);
            let mut other = [0u8; 16];
            other[..2].copy_from_slice(&17u16.to_ne_bytes()); // AF_PACKET
            assert_eq!(decode_sockaddr(&other, layout), None);
            assert_eq!(decode_sockaddr(&[2], layout), None);
            // A BSD record is not an address here.
            assert_eq!(decode_sockaddr(&[16, 2, 0, 0, 1, 2, 3, 4], layout), None);
        }

        // BSD (macOS): sa_len, u8 family, AF_INET6 = 30.
        let bsd = SockaddrLayout::Bsd;
        let mut v4 = [0u8; 16];
        v4[..8].copy_from_slice(&[16, 2, 0x2b, 0x67, 10, 0, 0, 5]);
        assert_eq!(decode_sockaddr(&v4, bsd), Some("10.0.0.5".parse().unwrap()));
        assert_eq!(bsd.sockaddr_len([v4[0], v4[1]]), 16);
        let mut v6 = [0u8; 28];
        v6[..2].copy_from_slice(&[28, 30]);
        v6[8..24].copy_from_slice(&v6_addr);
        assert_eq!(decode_sockaddr(&v6, bsd), Some("fe80::1".parse().unwrap()));
        assert_eq!(bsd.sockaddr_len([v6[0], v6[1]]), 28);
        // AF_LINK (sockaddr_dl, sa_len 20): not an IP address.
        let mut link = [0u8; 20];
        link[..2].copy_from_slice(&[20, 18]);
        assert_eq!(decode_sockaddr(&link, bsd), None);
        assert_eq!(bsd.sockaddr_len([20, 18]), 20);
        // Truncated: sa_len 8 with AF_INET is shorter than a sockaddr_in.
        let truncated = [8, 2, 0, 0, 192, 168, 1, 7];
        assert_eq!(decode_sockaddr(&truncated, bsd), None);
        assert_eq!(bsd.sockaddr_len([8, 2]), 8);
        // Truncated AF_INET6 (sa_len 24 < 28), even with the bytes present.
        let mut short6 = v6;
        short6[0] = 24;
        assert_eq!(decode_sockaddr(&short6, bsd), None);
        // A Linux AF_INET6 header read as BSD: family 0, not an address.
        assert_eq!(decode_sockaddr(&[10, 0, 0, 0], bsd), None);
        // sa_len is clamped to 2..=28 for the read.
        assert_eq!(bsd.sockaddr_len([0, 2]), 2);
        assert_eq!(bsd.sockaddr_len([1, 2]), 2);
        assert_eq!(bsd.sockaddr_len([255, 18]), 28);
        assert_eq!(decode_sockaddr(&[0, 2], bsd), None);
        assert_eq!(decode_sockaddr(&[16], bsd), None);
        // sa_len claims 16 but fewer bytes were read: no out-of-range access.
        assert_eq!(decode_sockaddr(&v4[..8], bsd), None);
    }

    #[test]
    fn native_sockaddr_layout() {
        let expected = if cfg!(windows) {
            SockaddrLayout::Windows
        } else if cfg!(target_os = "macos") {
            SockaddrLayout::Bsd
        } else {
            SockaddrLayout::Linux
        };
        assert_eq!(SockaddrLayout::NATIVE, expected);
    }

    /// Exercises the real library where one is installed; no-op otherwise.
    #[test]
    fn load_list_and_compile_if_installed() {
        let Ok(lib) = PcapLib::load() else {
            eprintln!("libpcap not installed: skipped");
            return;
        };
        assert!(!lib.version().is_empty());
        let ifaces = lib.interfaces().expect("findalldevs needs no rights");
        eprintln!("{} — {} interfaces", lib.version(), ifaces.len());
        assert!(
            lib.check_filter(1, 262_144, "tcp and (port 104 or port 11112)")
                .is_ok()
        );
        let err = lib
            .check_filter(1, 262_144, "tcp and prot 104")
            .unwrap_err();
        assert!(!err.is_empty());
    }
}
