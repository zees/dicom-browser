//! plan-65 §9 optional E2E: live capture of `lo` while dcmtk's `echoscu`
//! talks to `storescp`. `#[ignore]`d, and a no-op without libpcap, capture
//! rights or dcmtk. Without root or `setcap`, run the test binary in a
//! user+network namespace, which grants `CAP_NET_RAW` on a private loopback:
//!
//! `cargo test -p dicom-trace --test live_e2e --no-run` prints the binary, then
//! `unshare -rn sh -c 'ip link set lo up && <binary> --ignored'`

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use dicom_trace::{
    Budget, DimseOp, LiveAvailability, LiveConfig, LiveSource, Operation, TraceConfig,
    TraceSession, TraceStore,
};

const PORT: u16 = 11_197;

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

#[test]
#[ignore = "needs libpcap, capture rights and dcmtk"]
fn live_capture_of_echo_on_loopback() {
    if !matches!(
        dicom_trace::live::probe(),
        LiveAvailability::Available { .. }
    ) {
        eprintln!("no live capture here: skipped");
        return;
    }
    if !have("storescp") || !have("echoscu") {
        eprintln!("dcmtk not installed: skipped");
        return;
    }
    let lo = if cfg!(windows) {
        "\\Device\\NPF_Loopback"
    } else {
        "lo"
    };
    let (source, _) = LiveSource::open(&LiveConfig {
        interface: lo.to_owned(),
        filter: format!("tcp port {PORT}"),
    })
    .expect("open loopback");
    let (mut handle, rx) = TraceSession::start(Box::new(source), TraceConfig::default()).unwrap();

    let out = tempfile::tempdir().unwrap();
    let mut scp = Command::new("storescp")
        .args(["-od", &out.path().to_string_lossy(), &PORT.to_string()])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let echo = Command::new("echoscu")
        .args(["localhost", &PORT.to_string()])
        .status()
        .unwrap();
    let _ = scp.kill();
    let _ = scp.wait();
    assert!(echo.success());

    let mut store = TraceStore::new(Budget::default());
    let stop_at = Instant::now() + Duration::from_secs(1);
    loop {
        if Instant::now() >= stop_at {
            handle.request_stop();
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(batch) => {
                let done = batch.finished;
                store.ingest(batch);
                if done {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
    }
    handle.stop();
    let tx = store
        .transactions()
        .iter()
        .find(|t| t.op == Operation::Dimse(DimseOp::CEchoRq))
        .expect("C-ECHO captured");
    assert_eq!(tx.final_status, Some(0));
    assert_eq!(store.pipeline_stats().dropped_packets, 0);
}
