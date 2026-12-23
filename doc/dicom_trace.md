# DICOM Trace

DICOM Trace is a passive connection debugger. It decodes the DICOM traffic in a network capture — **DIMSE** associations and **DICOMweb** over plain HTTP — and shows what the two sides actually said to each other: which association was accepted or rejected and why, which presentation contexts were negotiated, every operation with its status, and every instance that went over the wire.

It works for traffic between *any* two systems (modality → PACS, TPS → archive, a gateway and its clients, …), not only the browser's own connections. It only listens; it never sends anything to the systems it observes.

There are two ways to get traffic into it:

| Source | Menu | Needs |
|---|---|---|
| A capture file (`.pcap` / `.pcapng`) recorded elsewhere — tcpdump, Wireshark, a customer site | **Tools → DICOM Trace → Open Capture File…** | nothing: no privileges, no extra software, every platform |
| Live capture on a network interface of this computer | **Tools → DICOM Trace → Live Capture…** | libpcap (Linux, built into macOS) or Npcap (Windows) plus capture rights — see [Requirements for live capture](#requirements-for-live-capture) |

> **Captures contain patient data.** Every C-STORE, WADO-RS retrieve and query response carries the identifying attributes of the objects, and an association request may carry a user name or password. Handle capture files and exports like any other identifiable DICOM data.

---

## Why not use Wireshark

[Wireshark](https://www.wireshark.org/) has many more features than the built-in network anaylzer. And although Wireshark can extract DICOM messages and store them, the built-in analyzer has the following advantages:

- format DICOM messages for viewing
- relate response messages to requests
- directly store instances to an archive
- extract DICOMWeb from http communication
- view attribute contents (e.g. render pixel data)

---

## What It Decodes

**DIMSE**

- Association setup: A-ASSOCIATE-RQ / -AC / -RJ, release and abort, with reject and abort source and reason in words.
- The negotiation: per presentation context the abstract syntax, the proposed transfer syntaxes, the result (accepted, user rejection, abstract syntax not supported, transfer syntaxes not supported, …) and the accepted transfer syntax. Max PDU size each way, implementation class UID and version name, asynchronous operations window, SCP/SCU role selection, user identity type, extended negotiation.
- Every DIMSE message — C-ECHO, C-STORE, C-FIND, C-MOVE, C-GET, C-CANCEL, N-EVENT-REPORT, N-GET, N-SET, N-ACTION, N-CREATE, N-DELETE — with its command set and dataset. Requests are paired with their responses; statuses are decoded (Success / Pending / Warning / Failure, with the standard meaning of the code), including Error Comment and Offending Element, and the round-trip time is measured.
- C-MOVE / C-GET sub-operation counters, and the separate store **sub-association** a C-MOVE triggers, which is linked to the C-MOVE that caused it.

**DICOMweb (plain HTTP/1.1)**

- Requests and responses, classified as **QIDO-RS** (per level), **WADO-RS** (instances, metadata, rendered, thumbnail, frames, bulk data), **STOW-RS** and **WADO-URI**; anything else is shown as plain HTTP.
- HTTP status with its DICOMweb meaning, `Warning` headers, round-trip time and transferred bytes.
- Bodies: DICOM JSON is parsed into datasets, `multipart/related` responses are split into their parts, DICOM XML and other text is shown as text, `gzip` / `deflate` content coding is undone. Each `application/dicom` part is kept as an instance you can open.
- The STOW-RS outcome per instance (Referenced / Failed SOP Sequence with the Failure Reason).

**Not decoded**

- **TLS** — neither DICOM TLS (port 2762) nor **HTTPS**. Encrypted streams are recognised, skipped and counted in the status line (*N TLS streams (not decoded)*). To debug a TLS connection, capture a plain-text configuration of the same exchange.
- HTTP/2 and other non-DICOM protocols.

DICOM is recognised by **content**, not by port: an A-ASSOCIATE-RQ or an HTTP request or status line on any TCP port is found. Ports only matter for two things: the live capture filter (what gets captured at all) and joining a connection that was already running when the capture started (then the stream is recognised by being on a DICOM or HTTP port, and decoding resynchronises on the next PDU or HTTP message).

Default ports are **104, 11112, 4242** for DIMSE and **80, 8080, 8042** for HTTP, plus the ports of the DIMSE connections (including their move port) and plain-HTTP DICOMweb connections configured in the [Connection Settings dialog](main_window.md#connection-settings-dialog).

---

## Opening a Capture File

Choose **Tools → DICOM Trace → Open Capture File…** and pick a `.pcapng`, `.pcap` or `.cap` file. A capture file also opens through **File → Open File…**, by dragging it onto the window, from **Open Recent…** and on the command line — the browser recognises it by its content and opens a trace tab instead of trying to read it as DICOM.

Decoding runs in the background; the tab fills while it runs (*decoding…* in the status line). The trace tab is filed under the **Misc.** patient tab, because a capture usually spans several patients. Opening the same file again switches to its existing tab.

Analysing a file needs no libpcap, no Npcap and no administrator rights. It is the way to go for:

- traffic recorded on another machine — a modality, a PACS server, a customer site;
- Linux or macOS machines where you don't want to grant capture rights.

### Recording a capture elsewhere

Any tool that writes pcap or pcapng works. Capture the whole packets (no truncation) and, if possible, start before the association or HTTP connection opens, so the negotiation is in the file.

| Tool | Example |
|---|---|
| tcpdump (Linux, macOS) | `sudo tcpdump -i any -s 0 -w dicom.pcap 'tcp port 104 or tcp port 11112'` (on macOS use the interface name, e.g. `-i en0`, or `-i lo0` for local traffic) |
| Wireshark / dumpcap (any OS) | Capture on the interface with a capture filter such as `tcp port 104`, then *File → Save As* `.pcapng` |
| Windows built-in `pktmon` | `pktmon start --capture --pkt-size 0`, reproduce, `pktmon stop`, then `pktmon etl2pcap PktMon.etl -o dicom.pcapng` |

---

## Live Capture

Choose **Tools → DICOM Trace → Live Capture…**. The menu item tells you whether live capture can work on this machine:

| Menu item | Meaning |
|---|---|
| disabled, *Checking for libpcap / Npcap…* | The browser is still checking at startup. |
| disabled, hover text says what to install | No libpcap / Npcap was found. Install it (see below; on macOS libpcap is built in, so the text says it could not be loaded and shows why); the menu checks again the next time you open **Tools** (at most every 5 seconds), so no restart is needed. |
| enabled, *Capture rights are missing; the tab explains how to grant them* | libpcap is there, but the browser may not capture. Linux: the tab shows the exact command to fix it. macOS: the tab explains how to install ChmodBPF (no command). |
| enabled, *Capture DICOM traffic on a network interface (libpcap version …)* | Ready. |

The live trace tab has a setup bar above the usual trace view:

- **Interface** — the capture device, shown with its description and addresses (*[down]* when it is not up). On Linux the default is **any** (all interfaces at once); otherwise the first interface that is up and not loopback. On macOS the wired or Wi-Fi interface is usually `en0`; the list also shows many virtual interfaces (`utun…`, `awdl0`, `llw0`, `anpi…`, `bridge0`). Choose the loopback interface (`lo` on Linux, `lo0` on macOS, *Npcap Loopback Adapter* on Windows) to see traffic between programs on this computer. **⟳** refreshes the list.
- **Settings…** — the *Capture settings* window:
  - **Hosts** — up to two IP addresses (`A ↔ B`). Empty means any host. Names are not accepted, only IP addresses.
  - **Ports** — comma- or space-separated; **Defaults** restores the default list (see above). Empty captures all TCP ports.
  - **Filter** — the capture filter generated from the fields, e.g. `tcp and (host 10.0.0.1 and host 10.0.0.2) and (port 104 or port 11112)`. Tick **Edit** to write your own [BPF expression](https://www.tcpdump.org/manpages/pcap-filter.7.html) instead; empty captures everything. The filter is checked as you type; an invalid one is shown in red and blocks *Start*.
- **▶ Start capture** — starts capturing. While running, the bar shows *● Capturing on &lt;interface&gt;* with the filter and a **⏹ Stop** button. Stopping takes effect within about a tenth of a second; connections still in flight are decoded up to that point.
- **▶ Start new capture** (after a stop) — clears the tab and starts again with a fresh session.

The interface, hosts, ports and filter are remembered for the next live capture. While a capture runs, the event table keeps scrolling to the newest row.

Hosts and ports only limit what is captured. A narrow filter keeps the capture small and the load low on a busy network; DICOM inside the captured traffic is still recognised by content.

### Seeing traffic between other systems

The computer running the browser can only capture packets that reach its network interface:

- Traffic **to or from this computer** (the browser's own connections, or a DICOM node running on it) is always visible.
- Traffic **between two other systems** is normally *not* visible on a switched network. Either capture on one of the two systems and open the file here, or have the network team mirror the switch port of one system to this computer (port mirroring / SPAN). The browser puts the interface in promiscuous mode, so mirrored traffic is captured.
- Wi-Fi interfaces usually see only this computer's own traffic.

---

## Requirements for Live Capture

The browser does **not** need libpcap or Npcap to install, start or work. The capture library is looked up at runtime, only for live capture. Without it every other feature — including opening capture files — works as usual.

### Linux

**1. libpcap** — the runtime library, not the development package:

| Distribution | Package |
|---|---|
| Debian, Ubuntu, Mint | `libpcap0.8` (`sudo apt install libpcap0.8`) |
| Fedora, RHEL, Rocky, Alma | `libpcap` (`sudo dnf install libpcap`) |
| Arch, Manjaro | `libpcap` (`sudo pacman -S libpcap`) |
| openSUSE | `libpcap1` (`sudo zypper install libpcap1`) |

It is installed on most desktops already (Wireshark, tcpdump and many other tools depend on it). The browser looks for `libpcap.so.1`, `libpcap.so.0.8` and `libpcap.so`, in that order.

**2. Capture rights** — capturing needs the `CAP_NET_RAW` and `CAP_NET_ADMIN` capabilities. Grant them to the browser binary once:

```sh
sudo setcap cap_net_raw,cap_net_admin+eip /path/to/dicom_browser
```

When the rights are missing, the live trace tab shows this command with the actual path of the running binary and offers two ways to apply it:

- **Grant rights…** runs the command for you: your desktop asks for your password (polkit/`pkexec`), and once it succeeds the tab offers **Restart now**. The browser closes (asking first if attribute edits are unsaved) and starts again with the same arguments.
- **Copy command** copies it to the clipboard, to run it in a terminal yourself; then restart the browser.

The rights apply only from the next start of the binary: a running browser never gains them, so **Check again** still reports them missing until you restart.

Notes:

- **Every update or rebuild of the binary removes the capabilities.** Run the command again after installing a new version.
- `setcap` comes with the `libcap2-bin` package (Debian/Ubuntu) or `libcap` (Fedora, Arch).
- The binary must be on a file system that supports file capabilities (a local ext4, btrfs or xfs disk; not a FAT/exFAT drive, and often not a network share or a `nosuid` mount).
- **Do not run the browser as root** to get around this. If you don't want to give the binary capture rights, record the traffic with `sudo tcpdump … -w file.pcap` and open the file instead.
- Inside a container, the container must be allowed to use these capabilities and see the host's network (`--cap-add NET_RAW --cap-add NET_ADMIN --network host` for Docker).

### Windows

**1. Npcap** — download and install it from [npcap.com](https://npcap.com). Installing Wireshark installs Npcap too, so if Wireshark captures on this computer, so can the browser.

Installer options that matter:

| Option | Recommendation |
|---|---|
| *Restrict Npcap driver's access to Administrators only* | **Leave unticked.** If it is ticked, live capture fails at *Start* with an "access denied" message, unless the browser runs as administrator. Reinstall Npcap without this option to capture as a normal user. |
| *Support loopback traffic* ("Npcap Loopback Adapter") | **Tick it** to capture connections between programs on this computer (e.g. the browser talking to a local Orthanc). |
| *Install Npcap in WinPcap API-compatible Mode* | Either way works. |

Notes:

- No restart of the browser is needed after installing Npcap: open the **Tools** menu again (or click **Check again** in the tab).
- The browser only loads the capture library from the Windows system directory (`System32\Npcap\wpcap.dll`, then `System32\wpcap.dll`), never from the program folder.
- Legacy **WinPcap** is still accepted but shows a warning: it is unmaintained and unreliable on Windows 10/11. Uninstall it and install Npcap.
- No firewall rule is needed: capturing is passive and opens no port.

### macOS

> Live capture on macOS is new and not yet verified end to end on a Mac (plan-66 phase B). Opening capture files works regardless.

**1. libpcap** — built into macOS; nothing to install. The browser loads `/usr/lib/libpcap.A.dylib` (then `/usr/lib/libpcap.dylib`, then a Homebrew `libpcap` under `/opt/homebrew` or `/usr/local`). If none loads, the menu says so with the loader's error.

**2. Capture rights** — capturing needs read and write access to the packet-capture devices `/dev/bpf*`, which macOS gives only to root. Install **ChmodBPF**, which ships with [Wireshark](https://www.wireshark.org) (*Install ChmodBPF.pkg* in the Wireshark disk image): it puts the devices in the group `access_bpf` at every boot and adds you to that group. Then **log out and back in**, so the new group membership applies, and click **Check again**.

Notes:

- The tab offers no command to copy: a one-off `sudo chmod o+rw /dev/bpf*` would give every local user capture access and is lost at the next reboot.
- **Do not run the browser with sudo** to get around this. If you don't want to install ChmodBPF, record the traffic with the built-in `tcpdump` (`sudo tcpdump -i en0 -s 0 -w dicom.pcap 'tcp port 104'`, or `-i lo0` for local connections) and open the file with **Tools → DICOM Trace → Open Capture File…**.

---

## The Trace Tab

### Status line and toolbar

The top line names the file (or *Live capture*) and counts packets, connections and events. It also shows, when they apply:

- *N failed*, *N warnings* — operations whose final status was a failure or warning.
- **⚠ N capture gaps (… bytes missing), N packets dropped** — the capture is incomplete. Packets were lost by the network interface, the kernel or the browser, or were never in the file. Affected connections are marked and the place of each gap is shown in the event table; decoding resumes after it. Treat a trace with gaps with care: a "missing" response may simply not have been captured.
- *N TLS streams (not decoded)* — encrypted connections that were skipped.
- the disk space used by captured instances and (live) by the recorded packets.
- **⚠ Event limit reached** — the session stopped at its limit of 200 000 events or 1 GiB of captured instances and packets. Use a narrower capture filter or split the capture.

Below it:

- **Filter** — narrows the event table to events matching an AE title, IP address, SOP class name or UID, command, URL or status text. **✕** clears it.
- **Failures only** — shows only the problems: failure and warning statuses, rejected associations and presentation contexts, aborts, capture gaps and decoding errors.
- **Events | Statistics** — switches the centre between the event table and the statistics.
- **Export** — see [Export](#export).

### Connection list (left)

**DIMSE associations** are listed one per line as `CALLING → CALLED`, with addresses, start time and counts of operations and failures. The colour shows the outcome: released normally, still open, rejected, aborted, closed without release, or *Capture started mid-association* (no negotiation seen). An association whose acceptor matches a configured connection carries its name in brackets, e.g. `[PACS]`; the browser's own move SCP is tagged `<name>: move SCP`. The store sub-associations of a C-MOVE are nested under the association that sent the C-MOVE.

**DICOMweb** traffic is listed in its own section, grouped by **HTTP by Study | Connection**:

- **Study** (default) — one entry per study, labelled with patient name, ID and modalities as far as the bodies tell, with the number of requests, failures and connections. HTTP clients spread one study's requests over several pooled connections and reuse one connection for many studies, so this is usually the view you want. Requests that name no study (searches, other HTTP) are collected under *Searches and other requests*.
- **Connection** — one entry per TCP connection (`#n HTTP host`), for transport problems: resets, gaps, keep-alive behaviour.

**All connections** shows every event. Selecting an entry limits the event table, the statistics and the exports to it.

### Event table (centre)

One row per decoded event: **#**, **Time** (seconds since the first event), **Δt** to the previous row, direction, **Connection** (for a study, which connection carried it), **Operation**, **Msg ID** (for a response, `↩ n` names the request it answers), **Status** (decoded and coloured), **SOP class**, **Instance / details** and **RTT** (round-trip time, on responses).

### Detail pane (right)

Shows the selected event:

- **A-ASSOCIATE-RQ / -AC** — the **negotiation table**: one row per presentation context with ID, abstract syntax, proposed transfer syntaxes, result and accepted transfer syntax; rejected contexts are highlighted. Below it the *Association parameters* of requestor and acceptor side by side. User identity values (user name, password, token) are hidden unless you tick **Reveal user identity values**.
- **A-ASSOCIATE-RJ / A-ABORT** — source and reason in words.
- **DIMSE messages** — a *Summary* with the decoded status, Error Comment and Offending Element, a link from a response to its request and from a request to its responses, sub-operation counters, and for a C-MOVE its store sub-associations (*Sub-operation of C-MOVE #n* on the other side). **Command set** and **Dataset** show the raw command and data set in the attribute viewer.
- **HTTP requests and responses** — request line, status with its DICOMweb meaning, headers, the body summary, multipart parts and the STOW-RS outcome. `Authorization` and `Cookie` values are masked unless you tick **Reveal credential values**. **Body** shows DICOM JSON datasets and instances in the attribute viewer (◀ ▶ step through several) and text bodies as text.
- **Capture gaps and decoding errors** — how many bytes are missing and where decoding resumed.

For every captured instance — a C-STORE data set, or an `application/dicom` part of a WADO-RS or STOW-RS body:

- **Open in browser** — opens it like any other DICOM file: attributes, diff, viewers.
- **Save as…** — writes it as a `.dcm` file.
- **Send to** — sends it to one of the configured connections.

### Statistics

**Statistics** in the toolbar replaces the event table with:

- **Operations** — per operation type: requests, answered, failed, warnings, data bytes, and round-trip time min / median / max.
- **Final statuses** — how often each final status occurred, per operation.
- **Connections** — per association or HTTP connection: duration, operations, bytes each way and throughput. Click a row to show that connection's events.

---

## Export

**Export** in the toolbar always works on the current selection in the connection list — an association (together with its C-MOVE sub-associations), an HTTP connection, a study, or everything when *All connections* is selected:

| Item | Writes |
|---|---|
| **Packets (pcapng)…** | The captured packets of these connections, to open in Wireshark or attach to a ticket. For a study: every packet of the connections that carried it (they may carry other studies too). |
| **Event table (CSV)…** | The rows the table shows, with the filter applied. |
| **Query matches (CSV)…** | One row per C-FIND or QIDO-RS match, one column per returned attribute. |
| **N captured instances to folder…** | Every captured instance as `<SOP Instance UID>.dcm`. |
| **Send N instances to** | Sends the captured instances to a configured connection. |
| **Report…** / **Copy report** | A text report of the selected connection or study — negotiation and every operation with its status — to save or paste into a ticket. Needs a selection. |

Reports and CSV files never contain user identity or credential values. Packet exports and instances do contain patient data.

---

## Privacy and Temporary Files

- Nothing leaves the computer unless you export or send it.
- Captured instances and, for a live capture, the recorded packets are kept in a private temporary folder of the trace session, and deleted when the trace tab is closed. An instance opened with *Open in browser* stays readable in its attribute tab, but its file goes away with the trace tab — use *Save as…* to keep it.
- User identity values in association requests and `Authorization` / `Cookie` header values are hidden in the detail pane until you reveal them, and never written to reports or CSV files.

---

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| *Live Capture…* is disabled: "Live capture needs libpcap …" / "… needs Npcap" | Install the capture library ([Linux](#linux), [Windows](#windows)). On [macOS](#macos) libpcap is built in; the text shows why it could not be loaded. |
| The tab asks for ChmodBPF instead of showing the interface list | macOS capture rights are missing: install ChmodBPF (it ships with Wireshark), log out and back in, then **Check again**. |
| The tab shows the `setcap` command instead of the interface list | Linux capture rights are missing. Click **Grant rights…** and then **Restart now**, or run the command yourself (**Copy command**) and restart the browser. Needed again after every update of the binary. |
| *Start* fails with "Npcap refused access …" / "access denied" | Npcap was installed for administrators only. Reinstall without *Restrict Npcap driver's access to Administrators only*. |
| *Start* fails: "The interface … no longer exists" / "is down" | The adapter went away (VPN, docking station, Wi-Fi). Click **⟳** and pick another interface. |
| Capture runs but nothing appears | Wrong interface (local traffic is only on the loopback interface; on Windows only with Npcap's loopback support), a too-narrow host/port filter, traffic between two other systems that never reaches this computer, or the connection uses TLS (see *TLS streams* in the status line). |
| Associations marked *Capture started mid-association* | The capture began after the association was negotiated; operations are decoded, the negotiation is not. Start capturing before the connection opens. |
| ⚠ capture gaps / packets dropped | Packets were lost while capturing. Use a narrower filter, capture on a less busy interface, or record with tcpdump/Wireshark and open the file. |
| A DICOMweb server shows only *TLS streams* | The server uses HTTPS, which cannot be decoded. Point the client at a plain-HTTP endpoint for the test. |
