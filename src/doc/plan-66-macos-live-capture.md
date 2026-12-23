# Plan 66 — DICOM Trace: live capture on macOS

Status: **phase A implemented** (M1, M2, M3, M6, M7, `trace_dump --list`); phases B and C open. Extends plan-65 (`plan-65-dicom-trace.md`), whose §6.1.3
scoped macOS out ("the BSD `sa_len` layout is out of scope because macOS isn't a
target"). This plan makes `crates/dicom-trace` live capture work on macOS
(Apple Silicon and Intel). It also marks which steps can be done and tested on the
Linux development machine, and which need a Mac.

Scope: **the `dicom-trace` crate and the trace tab only.** The full app on macOS
(wgpu/Metal, bundling, signing, `config_dir()` conventions) is a separate topic
(§7).

---

## 1. Current state

Opening a capture file already works on macOS. `PcapFileSource`, reassembly, the
DIMSE/HTTP dissectors, the store and the pcapng export are pure Rust and don't
depend on the platform. Captures recorded with `tcpdump -i lo0` / `-i en0` decode
today, because DLT_NULL (`lo0`, `utun*`) and Ethernet are already handled in
`reassembly.rs` (`slice_tcp`).

Live capture fails, in this order:

| # | Where | What goes wrong on macOS | Severity |
|---|---|---|---|
| G1 | `source/live/ffi.rs` `candidates()` | Only tries `libpcap.so.*`. Nothing loads, so `probe()` returns `Unavailable` with Linux package names. | blocker |
| G2 | `ffi.rs` `Sockaddr`, `decode_sockaddr`, `interfaces()` | BSD `sockaddr` is `{ sa_len: u8, sa_family: u8, … }`, not `sa_family: u16`. `AF_INET6` is 30. Read as a u16, AF_INET becomes `0x0210`, so every interface shows **no addresses**. The read length is hard-coded (28 / 16) instead of using `sa_len`. BSD allows a `sa_len` below 16, so this is the one possible over-read. | blocker (unsafe) |
| G3 | `live/mod.rs` `lacks_capture_rights()` | Always `false` off Linux, so a missing `/dev/bpf*` permission only shows up at *Start*. | major |
| G4 | `live/mod.rs` `rights_hint()` / `setcap_command()`; `ui/trace_view/live.rs` "Copy command" | Tells a Mac user to run `setcap`, which doesn't exist there. The same text shows when `pcap_activate` returns `PERM_DENIED`. | major |
| G5 | `live/mod.rs` `NOT_INSTALLED` | Names Linux packages. libpcap is part of macOS, so a load failure there means something else (§3.1). | minor |
| G6 | interface list / default choice (`ui/trace_view/live.rs`) | macOS lists many virtual interfaces (`utun0…n`, `awdl0`, `llw0`, `anpi*`, `ap1`, `bridge0`, `gif0`, `stf0`). "First up, not loopback" may pick `utun0` or `awdl0` instead of `en0`. | minor (UX) |
| G7 | `slice_tcp` | DLT_PKTAP (258, Apple's all-interfaces pseudo-device `pktap`) would fall into the "unknown link type, guessing" branch and not decode. | optional |

Probably fine as is, but must be confirmed on a Mac (§5):

- `pcap_pkthdr`: `libc::timeval` on macOS is `i64 + i32 + pad` = 16 bytes, so the
  header is 24 bytes and `caplen` sits at offset 16. That matches the existing
  `all(unix, 64-bit)` layout test. Headers are only read through libpcap's
  pointer, never allocated by us, so an Apple-only trailing field wouldn't matter.
- `pcap_stat`: three `u_int`s, the same as Linux.
- `pcap_init`, `pcap_set_immediate_mode`, `pcap_set_buffer_size`: all optional
  symbols, so an older Apple libpcap degrades instead of failing.
- `BUFFER_SIZE` = 64 MiB: on BSD, `BIOCSBLEN` is clamped to
  `debug.bpf_maxbufsize`. The result is a smaller buffer and maybe more drops
  under load, not an error.
- Non-blocking mode plus `poll()` on `pcap_get_selectable_fd`: works on BPF since
  10.7, and immediate mode is on, so *Stop* latency stays at about
  `READ_TIMEOUT`.

---

## 2. Approach

Keep plan-65's decision D: runtime `dlopen` through `libloading`, nothing linked,
all `unsafe` in `ffi.rs`. macOS is a third `cfg` branch next to Linux and
Windows. There are no new dependencies (`libc` is already a `cfg(unix)`
dependency of the crate).

Design rule for testability: **every layout or text decision that differs by
platform is a pure function that takes the platform as a parameter.** The
`cfg` only picks which value is used at runtime. That way the Linux test suite
exercises the macOS byte layouts and texts, and the Mac is only needed to
confirm that the real library and kernel behave as assumed.

---

## 3. Steps

Legend: **[here]** = implement and test on the Linux machine;
**[Mac]** = needs a Mac to verify; **[here → Mac]** = implement here, confirm
on a Mac.

### 3.1 M1 — Library candidates [here → Mac]

`candidates()` gets a `#[cfg(target_os = "macos")]` branch with absolute paths
only, most specific first:

1. `/usr/lib/libpcap.A.dylib`: the system library. From macOS 11 on it exists
   only in the dyld shared cache, not on disk; `dlopen` of the absolute path
   still succeeds.
2. `/usr/lib/libpcap.dylib`
3. `/opt/homebrew/opt/libpcap/lib/libpcap.dylib` (Homebrew, Apple Silicon)
4. `/usr/local/opt/libpcap/lib/libpcap.dylib` (Homebrew, Intel)

The system library comes first. A build signed with hardened runtime and library
validation can only load it, and it is always there. Don't check the files with
`Path::exists()` before loading (1 would fail that check); let `dlopen` decide,
as today.

`NOT_INSTALLED` (G5) gets a macOS text: "libpcap is part of macOS but could not
be loaded", followed by the raw `dlopen` errors that `library()` already
appends. It must not tell the user to install a package.

Tests [here]: none beyond compiling. `load_list_and_compile_if_installed` turns
from a skip into a real test on the Mac.

### 3.2 M2 — BSD `sockaddr` [here → Mac]

- Split the layout into a value instead of a struct definition:
  `enum SockaddrLayout { Linux, Windows, Bsd }` with a `const NATIVE:
  SockaddrLayout` chosen by `cfg`, plus the `AF_INET6` value per layout
  (10 / 23 / 30).
- `decode_sockaddr(bytes, layout)`:
  - `Bsd`: family = `bytes[1]`; length = `bytes[0]`.
  - Others: family = `u16::from_ne_bytes(bytes[0..2])`.
- `interfaces()` reads the header bytes, then uses
  `layout.sockaddr_len(header)` to decide how many bytes to read:
  - `Bsd`: `sa_len`, clamped to at most 28 and to at least 2. If it is shorter
    than the family needs, the address is skipped.
  - Others: the current 28 / 16 rule.
- The FFI-side `Sockaddr` struct is used only to read the first 2 bytes. Replace
  it with a `[u8; 2]` header read, so that no struct claims a layout that is
  wrong on some target.
- The `#![deny(unsafe_code)]` boundary is unchanged; all of this stays in
  `ffi.rs`.

Tests [here]: extend `sockaddr_decoding` to cover all three layouts on every
host:
- BSD `sockaddr_in` (`[16, 2, port, port, a, b, c, d, 0…]`)
- BSD `sockaddr_in6` (`sa_len` 28, family 30)
- a BSD `AF_LINK` (18), which must yield `None`
- a truncated BSD record (`sa_len` 8 with family 2), which must yield `None`

Mac check: §5 item 3 (interfaces list their real IPv4/IPv6 addresses).

### 3.3 M3 — Capture rights on macOS [here → Mac]

On macOS, capture needs read/write access to `/dev/bpf*`. That is
`root:wheel 0600` unless Wireshark's **ChmodBPF** launch daemon is installed. It
ships with Wireshark ("Install ChmodBPF.pkg"), puts the devices in group
`access_bpf` and adds the user to that group.

- `lacks_capture_rights()` for `target_os = "macos"`: `libc::access("/dev/bpf0",
  R_OK | W_OK) != 0`. That is a permission check only; it doesn't open the
  device, so a busy `bpf0` doesn't matter. If `/dev/bpf0` is missing (it
  shouldn't be), return `false` and let *Start* report.
- Make the rights text testable: `rights_hint_for(Platform, exe: &str)` and
  `rights_command_for(Platform, exe) -> Option<String>`. `Platform` is `Linux |
  Windows | MacOs`; `rights_hint()` / `rights_command()` pass `NATIVE`.
  - Linux: unchanged (the setcap text and command).
  - Windows: unchanged (no command).
  - macOS: "Live capture needs access to the packet-capture devices
    (`/dev/bpf*`). Install ChmodBPF, which ships with Wireshark, then log out and
    back in (group membership). Don't run the browser with sudo." **No
    command.** A one-off `sudo chmod o+rw /dev/bpf*` gives every local user
    capture access and is lost at reboot, so it is not offered.
- `setcap_command()` → `rights_command() -> Option<String>`. The UI shows
  "Copy command" only for `Some` (G4). `probe_never_panics` asserts on the
  Linux text only on Linux (today it asserts "setcap" on any `NeedsRights`).
- `describe_open_error`: `PERM_DENIED` already routes to `rights_hint()`, so it
  picks up the macOS text automatically. libpcap's BPF message
  ("(cannot open BPF device) /dev/bpf0: Permission denied") stays in the
  appended raw text.

Tests [here]: `rights_hint_for(MacOs, …)` mentions ChmodBPF and not setcap;
`rights_command_for(MacOs, …)` is `None`; the Linux and Windows texts are
unchanged.

### 3.4 M4 — Interface order and default [here → Mac]

Display-only, the same pattern as elsewhere in the app: keep the
`Vec<Interface>` as returned and sort only the shown order.

- A pure `interface_rank(&Interface) -> (u8, …)`. Ranking order:
  1. up + running + has an address
  2. up
  3. down
  4. on macOS, names matching the virtual prefixes (`utun`, `awdl`, `llw`,
     `anpi`, `ap`, `gif`, `stf`, `bridge`) go last unless they have an IPv4
     address. A VPN `utun` with an address is a valid choice.
- The default (`ui/trace_view/live.rs`) becomes "first by rank that is not
  loopback". On macOS that gives `en0` on a normal machine. The Linux default
  (`any`) is unchanged.
- No interfaces are hidden: a user debugging a modality on a USB Ethernet
  adapter (`en7`) must still see it.

Tests [here]: rank a synthetic macOS interface list
(`lo0, utun0, awdl0, en0 (addr), en7 (addr), anpi0`) and check that `en0` is
the default.

### 3.5 M5 — PKTAP / all interfaces (optional, last) [here → Mac]

Apple's libpcap opens `pktap` (or `pktap,en0,en7`) with DLT_PKTAP (258). Each
frame starts with a `pktap_header`. Its `pth_length` (u32, host order, first
field) is the header size, and `pth_dlt` (u32, offset 8) is the inner link type.
Support it:

- add `Linktype::PKTAP = 258`;
- in `slice_tcp`, skip `pth_length` bytes and recurse with `pth_dlt` (DLT_NULL /
  Ethernet / RAW inside);
- offer `pktap` as an "all interfaces" entry on macOS, like `any` on Linux.

Caveats:
- Opening `pktap` may need root even with ChmodBPF. If so, the entry is shown
  but its error text says so; that is decided on the Mac.
- The pcapng export would write link type 258. Wireshark reads it, but
  `PcapFileSource` must then handle it too (the same `slice_tcp` path, so it
  does).

Tests [here]: synthetic pktap frames (header + Ethernet, header + NULL) in
`reassembly.rs` tests. The exact header bytes must be confirmed against a real
capture (§5 item 8). If the confirmation is not possible, skip M5: `en0` and
`lo0` cover the common cases.

### 3.6 M6 — Cross-check for the macOS target [here]

```
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo check  -p dicom-trace --all-targets --target aarch64-apple-darwin
cargo clippy -p dicom-trace --all-targets --target aarch64-apple-darwin
cargo check  -p dicom-trace --all-targets --target x86_64-apple-darwin
```

`check` and `clippy` don't link, so no Apple SDK is needed for this crate, as
long as no dependency runs a C build script for the target (none should;
re-check if one fails). This catches `cfg` typos and unused-code warnings on the
macOS branch, which the Linux build never compiles.

`cargo check` of the **whole app** for the Mac target probably fails here (C
dependencies such as a bundled SQLite need the macOS SDK). That's out of scope
(§7).

### 3.7 M7 — Docs [here]

- `doc/dicom_trace.md`:
  - add a *macOS* subsection under *Requirements for live capture*: libpcap is
    built in; capture rights via ChmodBPF; log out and back in.
  - update the menu-state table rows for "needs rights" and "what to install".
  - interface naming: `en0` / `lo0`, and `pktap` if M5 lands.
- `plan-65` §6.1.3 and §6.2: replace "macOS isn't a target" with a pointer to
  this plan.
- `CLAUDE.md`: in the dicom-trace bullet, "libpcap/Npcap" →
  "libpcap (Linux, macOS)/Npcap".

---

## 4. Order and phasing

| Phase | Steps | Done when |
|---|---|---|
| A [here] | M1, M2, M3, M6, M7 (docs of A) | Linux suite green (`cargo test --workspace`, `clippy --workspace --all-targets`), plus `check`/`clippy -p dicom-trace` for both Apple targets |
| B [Mac] | §5 items 1–7 | items pass on at least one Apple Silicon Mac (Intel if one is available) |
| C [here → Mac] | M4, then optionally M5 | ordering confirmed on a real interface list; PKTAP only if §5 item 8 confirms the header |

Phase A is about 300 lines in `ffi.rs`, `live/mod.rs`, `live.rs`, plus tests.
Nothing in phase A changes Linux or Windows behaviour. The layout refactor (M2)
is the only change to shared code paths, and its tests cover both existing
layouts too.

---

## 5. What needs a Mac

The Mac checks need **no app build**. The crate's tests and the
`trace_dump` example cover them:

```
cargo test -p dicom-trace
cargo run  -p dicom-trace --example trace_dump -- --live en0 30 'tcp port 11112'
```

(Consider adding `trace_dump --list`, which prints `probe()` and `interfaces()`
with ranks. It's cheap and makes items 2–4 one command. Implement it in phase
A.)

| # | Check | Validates |
|---|---|---|
| 1 | `cargo test -p dicom-trace` on Apple Silicon: `struct_layouts_match_the_c_headers` passes; `load_list_and_compile_if_installed` **runs** (prints a version, no "skipped") | G1, header layouts on the real target |
| 2 | `trace_dump --list` without ChmodBPF reports `NeedsRights` with the ChmodBPF text; with ChmodBPF installed and after a re-login it reports `Available` | M3 |
| 3 | The interface list shows the real IPv4 **and** IPv6 addresses of `en0` and `lo0` (`127.0.0.1`, `::1`); no junk, no crash | M2 (the unsafe over-read case) |
| 4 | The ranked default is `en0` (or the active Wi-Fi/Ethernet), not `utun*`/`awdl0` | M4 |
| 5 | `lo0` live: `storescp 11112` + `echoscu`/`storescu localhost 11112` from dcmtk (Homebrew) → associations, C-ECHO/C-STORE decoded, timestamps plausible | DLT_NULL live, `pcap_pkthdr` timestamps |
| 6 | `en0` live against a remote SCP (or another machine's storescp): a bulk C-STORE of a few hundred MB, then *Stop*. Stop is prompt (< ~0.5 s), the drop counter is plausible, and the stats are non-zero | poll/immediate mode, buffer clamp, `pcap_stat` |
| 7 | BPF filter errors: an invalid filter (`tcp and prot 104`) gives libpcap's message; a valid one compiles | `check_filter` against Apple libpcap |
| 8 | (M5) `sudo tcpdump -i pktap -w p.pcapng` + a DICOM exchange; dump the first frame's header bytes; confirm `pth_length`/`pth_dlt` offsets; check whether `pktap` opens without root | M5 header layout and rights |
| 9 | (optional) an Intel Mac or Rosetta-less `x86_64` build: item 1 | x86_64 layouts |

The GUI parts (the "Copy command" button hidden on macOS, the rights text in the
tab, the default interface in the picker) need the full app on a Mac, which is
§7. Until then, items 2–4 check the same functions the UI calls.

---

## 6. Risks

| # | Risk | Mitigation |
|---|---|---|
| R1 | `dlopen` of `/usr/lib/libpcap.A.dylib` behaves differently under a sandboxed or hardened-runtime build | System library first; library validation allows Apple-signed libraries. Re-check when the app is bundled (§7) |
| R2 | Apple's libpcap fork differs from upstream in a struct we read (`pcap_if`, `pcap_addr`) | Layout test on the real target (§5 item 1); addresses visible (item 3) |
| R3 | `/dev/bpf0` access check is a false negative/positive (e.g. a different permission on higher bpf devices) | A false "needs rights" still lets the user press *Start*, as on Linux; the real error is shown |
| R4 | No Mac available for phase B | Phase A is safe to merge without it: the macOS branch is compiled (M6) and unit-tested, Linux/Windows are unaffected. Mark the feature "untested on macOS" in `doc/dicom_trace.md` until B passes |

---

## 7. Out of scope: the app on macOS

Not evaluated here, listed so it isn't forgotten:

- building and linking the full app for the Apple targets (wgpu/Metal, the C
  dependencies, file dialogs);
- the `.app` bundle, code signing, notarisation, hardened-runtime entitlements;
- `config_dir()` / `cache_dir()`: the `unix` branch yields `~/.config` /
  `~/.cache` on macOS, which works but isn't the platform convention
  (`~/Library/Application Support`, `~/Library/Caches`);
- the single-instance guard and `reveal.rs` (the latter already has a macOS
  branch).
