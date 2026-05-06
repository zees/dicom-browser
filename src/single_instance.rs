#[cfg(windows)]
use std::ffi::c_void;
#[cfg(windows)]
use std::io::{Read, Write};
#[cfg(windows)]
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::PathBuf;
#[cfg(windows)]
use std::path::Path;
#[cfg(windows)]
use std::sync::mpsc::{self, Receiver};
#[cfg(windows)]
use std::time::Duration;

#[cfg(windows)]
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use uuid::Uuid;

#[cfg(windows)]
use crate::config;

pub enum StartupMode {
    #[cfg(windows)]
    Primary(PrimaryInstance),
    #[cfg(windows)]
    SecondaryHandled,
    SecondaryCanContinue,
}

#[cfg(windows)]
pub struct PrimaryInstance {
    guard: SingleInstanceGuard,
    ipc_rx: Receiver<Vec<PathBuf>>,
}

#[cfg(windows)]
impl PrimaryInstance {
    pub fn into_parts(self) -> (SingleInstanceGuard, Receiver<Vec<PathBuf>>) {
        (self.guard, self.ipc_rx)
    }
}

pub struct SingleInstanceGuard {
    #[cfg(windows)]
    mutex_handle: *mut c_void,
    #[cfg(windows)]
    endpoint_path: PathBuf,
}

#[cfg(windows)]
#[derive(Serialize, Deserialize)]
struct EndpointInfo {
    pid: u32,
    port: u16,
    token: String,
}

#[cfg(windows)]
#[derive(Serialize, Deserialize)]
struct OpenRequest {
    token: String,
    paths: Vec<PathBuf>,
}

pub fn initialize(startup_paths: Option<&[PathBuf]>) -> Result<StartupMode, String> {
    #[cfg(windows)]
    {
        return initialize_windows(startup_paths);
    }

    #[cfg(not(windows))]
    {
        let _ = startup_paths;
        Ok(StartupMode::SecondaryCanContinue)
    }
}

pub fn show_handoff_error(message: &str) {
    let _ = rfd::MessageDialog::new()
        .set_title("DICOM Browser")
        .set_description(message)
        .set_level(rfd::MessageLevel::Error)
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

#[cfg(windows)]
fn initialize_windows(startup_paths: Option<&[PathBuf]>) -> Result<StartupMode, String> {
    let endpoint_path = config::config_dir().join("single_instance.json");
    match try_acquire_mutex(&endpoint_path)? {
        Some(guard) => {
            let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
                .map_err(|e| format!("Could not create local IPC listener: {e}"))?;
            let port = listener
                .local_addr()
                .map_err(|e| format!("Could not query local IPC endpoint: {e}"))?
                .port();
            let token = Uuid::new_v4().to_string();
            write_endpoint_file(
                &endpoint_path,
                &EndpointInfo {
                    pid: std::process::id(),
                    port,
                    token: token.clone(),
                },
            )?;

            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || listener_loop(listener, token, tx));

            Ok(StartupMode::Primary(PrimaryInstance { guard, ipc_rx: rx }))
        }
        None => {
            if let Some(paths) = startup_paths.filter(|paths| !paths.is_empty()) {
                deliver_open_request(&endpoint_path, paths)?;
                Ok(StartupMode::SecondaryHandled)
            } else {
                Ok(StartupMode::SecondaryCanContinue)
            }
        }
    }
}

#[cfg(windows)]
fn listener_loop(listener: TcpListener, token: String, tx: mpsc::Sender<Vec<PathBuf>>) {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else {
            continue;
        };
        let mut payload = Vec::new();
        if stream.read_to_end(&mut payload).is_err() {
            continue;
        }
        let Ok(request) = serde_json::from_slice::<OpenRequest>(&payload) else {
            continue;
        };
        if request.token != token || request.paths.is_empty() {
            continue;
        }
        let _ = tx.send(request.paths);
    }
}

#[cfg(windows)]
fn deliver_open_request(endpoint_path: &Path, paths: &[PathBuf]) -> Result<(), String> {
    let mut last_error = None;
    for _ in 0..20 {
        match try_deliver_open_request(endpoint_path, paths) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last_error = Some(error);
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    Err(last_error.unwrap_or_else(|| {
        "Could not contact the running DICOM Browser instance.".to_owned()
    }))
}

#[cfg(windows)]
fn try_deliver_open_request(endpoint_path: &Path, paths: &[PathBuf]) -> Result<(), String> {
    let endpoint = read_endpoint_file(endpoint_path)?;
    allow_set_foreground_window(endpoint.pid);

    let addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, endpoint.port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(500))
        .map_err(|e| format!("Could not reach the running DICOM Browser instance: {e}"))?;
    let request = OpenRequest {
        token: endpoint.token,
        paths: paths.to_vec(),
    };
    let payload = serde_json::to_vec(&request)
        .map_err(|e| format!("Could not serialize the file-open request: {e}"))?;
    stream
        .write_all(&payload)
        .map_err(|e| format!("Could not send the file-open request: {e}"))?;
    let _ = stream.shutdown(Shutdown::Both);
    Ok(())
}

#[cfg(windows)]
fn write_endpoint_file(path: &Path, endpoint: &EndpointInfo) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create the app data directory: {e}"))?;
    }
    let payload = serde_json::to_vec(endpoint)
        .map_err(|e| format!("Could not serialize IPC endpoint metadata: {e}"))?;
    std::fs::write(path, payload)
        .map_err(|e| format!("Could not write IPC endpoint metadata: {e}"))
}

#[cfg(windows)]
fn read_endpoint_file(path: &Path) -> Result<EndpointInfo, String> {
    let payload = std::fs::read(path)
        .map_err(|e| format!("Could not read IPC endpoint metadata: {e}"))?;
    serde_json::from_slice(&payload)
        .map_err(|e| format!("Could not parse IPC endpoint metadata: {e}"))
}

#[cfg(windows)]
fn try_acquire_mutex(endpoint_path: &Path) -> Result<Option<SingleInstanceGuard>, String> {
    let name = wide_string("Local\\dicom_browser_single_instance");
    let handle = unsafe { CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr()) };
    if handle.is_null() {
        return Err("Could not create the single-instance mutex.".to_owned());
    }

    let last_error = unsafe { GetLastError() };
    if last_error == ERROR_ALREADY_EXISTS {
        unsafe {
            CloseHandle(handle);
        }
        return Ok(None);
    }

    Ok(Some(SingleInstanceGuard {
        mutex_handle: handle,
        endpoint_path: endpoint_path.to_path_buf(),
    }))
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.endpoint_path);
        unsafe {
            let _ = ReleaseMutex(self.mutex_handle);
            let _ = CloseHandle(self.mutex_handle);
        }
    }
}

#[cfg(windows)]
fn wide_string(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn allow_set_foreground_window(pid: u32) {
    unsafe {
        let _ = AllowSetForegroundWindowRaw(pid);
    }
}

#[cfg(windows)]
const ERROR_ALREADY_EXISTS: u32 = 183;

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateMutexW(
        lp_mutex_attributes: *mut c_void,
        b_initial_owner: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
    fn ReleaseMutex(h_mutex: *mut c_void) -> i32;
    fn CloseHandle(h_object: *mut c_void) -> i32;
    fn GetLastError() -> u32;
}

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    #[link_name = "AllowSetForegroundWindow"]
    fn AllowSetForegroundWindowRaw(dw_process_id: u32) -> i32;
}