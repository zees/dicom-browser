//! *Help → Check for updates…*: asks the project's GitHub repository for its
//! latest release and compares the tag with this build's version.
//!
//! Only ever started by the user; nothing is checked automatically. The request
//! is a plain anonymous GET (no identifiers beyond the User-Agent), and the
//! result is a link to the release page: the app never downloads or replaces
//! itself.

use std::time::Duration;

use log::{info, warn};
use serde::Deserialize;

use super::spawn::spawn_task;
use super::types::TaskResult;

/// GitHub's "latest release" endpoint: excludes drafts and pre-releases.
const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/zees/dicom-browser/releases/latest";

/// The project's release list, offered when the check fails.
pub(super) const RELEASES_PAGE_URL: &str = "https://github.com/zees/dicom-browser/releases";

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// What the *Check for updates* window shows.
pub(super) enum UpdateCheck {
    Checking,
    UpToDate { latest: String },
    Available { version: String, url: String },
    Failed(String),
}

/// The worker's answer.
pub(super) enum UpdateCheckOutcome {
    UpToDate { latest: String },
    Available { version: String, url: String },
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
}

impl super::DicomBrowserApp {
    /// Start a check, unless one is already running.
    pub(super) fn start_update_check(&mut self) {
        if matches!(self.update_check, Some(UpdateCheck::Checking)) {
            return;
        }
        self.update_check = Some(UpdateCheck::Checking);
        spawn_task("update-check", self.worker(), || {
            TaskResult::UpdateChecked(fetch_latest().map_err(|e| {
                warn!("[update] check failed: {e}");
                e
            }))
        });
    }

    pub(super) fn on_update_checked(&mut self, result: Result<UpdateCheckOutcome, String>) {
        // Closed while checking: the user no longer wants the answer.
        if !matches!(self.update_check, Some(UpdateCheck::Checking)) {
            return;
        }
        self.update_check = Some(match result {
            Ok(UpdateCheckOutcome::UpToDate { latest }) => UpdateCheck::UpToDate { latest },
            Ok(UpdateCheckOutcome::Available { version, url }) => {
                UpdateCheck::Available { version, url }
            }
            Err(e) => UpdateCheck::Failed(e),
        });
    }

    /// The result window; closing it forgets the result.
    pub(super) fn show_update_check_window(&mut self, ctx: &egui::Context) {
        let Some(state) = &self.update_check else {
            return;
        };
        let mut open = true;
        let mut retry = false;
        egui::Window::new("Check for updates")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(format!("Installed version: {CURRENT_VERSION}"));
                ui.add_space(6.0);
                match state {
                    UpdateCheck::Checking => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Checking…");
                        });
                    }
                    UpdateCheck::UpToDate { latest } => {
                        ui.label(format!("You are up to date (latest release: {latest})."));
                    }
                    UpdateCheck::Available { version, url } => {
                        ui.strong(format!("Version {version} is available."));
                        ui.hyperlink_to("Open the release page", url);
                    }
                    UpdateCheck::Failed(e) => {
                        ui.colored_label(
                            ui.visuals().error_fg_color,
                            "Could not check for updates.",
                        );
                        ui.label(e);
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            retry = ui.button("Try again").clicked();
                            ui.hyperlink_to("Open the releases page", RELEASES_PAGE_URL);
                        });
                    }
                }
            });
        if !open {
            self.update_check = None;
        } else if retry {
            self.start_update_check();
        }
    }
}

fn fetch_latest() -> Result<UpdateCheckOutcome, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("dicom-browser/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("HTTP client: {e}"))?;
    let release: Release = client
        .get(LATEST_RELEASE_URL)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Request failed: {e}"))?
        .json()
        .map_err(|e| format!("Unexpected answer from the server: {e}"))?;
    let latest = release.tag_name.trim().trim_start_matches('v').to_owned();
    info!("[update] latest release {latest}, installed {CURRENT_VERSION}");
    Ok(if is_newer(&latest, CURRENT_VERSION) {
        UpdateCheckOutcome::Available {
            version: latest,
            url: release.html_url,
        }
    } else {
        UpdateCheckOutcome::UpToDate { latest }
    })
}

/// `26.10` → `[26, 10]`; `None` for anything that is not dot-separated numbers.
fn parse_version(v: &str) -> Option<Vec<u32>> {
    v.trim()
        .trim_start_matches('v')
        .split('.')
        .map(|p| p.parse().ok())
        .collect()
}

/// Whether `remote` is a later version than `local`. Missing components count
/// as 0 (`26.10` == `26.10.0`). An unparsable tag is never "newer".
fn is_newer(remote: &str, local: &str) -> bool {
    match (parse_version(remote), parse_version(local)) {
        (Some(mut r), Some(mut l)) => {
            let n = r.len().max(l.len());
            r.resize(n, 0);
            l.resize(n, 0);
            r > l
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::is_newer;

    #[test]
    fn later_versions_are_newer() {
        assert!(is_newer("26.12.1", "26.11.0"));
        assert!(is_newer("26.12.1", "26.12.0"));
        assert!(is_newer("27.1", "26.12.1"));
        assert!(is_newer("26.10.1", "26.10"));
    }

    #[test]
    fn same_or_older_is_not_newer() {
        assert!(!is_newer("26.10", "26.10.0"));
        assert!(!is_newer("26.10.0", "26.10"));
        assert!(!is_newer("26.11.0", "26.12.1"));
        assert!(!is_newer("26.12.1", "26.12.1"));
    }

    #[test]
    fn components_compare_numerically() {
        assert!(is_newer("26.10", "26.9"));
    }

    #[test]
    fn a_v_prefix_is_ignored() {
        assert!(is_newer("v26.12.1", "26.12.0"));
        assert!(!is_newer("v26.12.1", "26.12.1"));
    }

    #[test]
    fn an_unparsable_tag_is_never_newer() {
        assert!(!is_newer("nightly", "26.12.1"));
        assert!(!is_newer("26.12.1-rc1", "26.12.0"));
        assert!(!is_newer("", "26.12.1"));
    }
}
