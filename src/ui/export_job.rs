//! What a DICOM export job (phantom export, MetaImage conversion) tells the
//! app and hears back: where it goes, and how it is getting on.

use std::path::PathBuf;

/// Where an export goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportDestination {
    Folder(PathBuf),
    Zip(PathBuf),
    /// The active browser tab's connection: a folder store, C-STORE or
    /// STOW-RS, whatever it is.
    ActiveConnection,
}

/// Progress of an export, sent by the worker.
pub enum ExportEvent {
    Progress {
        label: String,
        fraction: f32,
    },
    Done {
        written: usize,
        failed: usize,
        location: String,
    },
    /// Something the user should know that did not stop the job (a file
    /// skipped, a lossy conversion).
    Notice(String),
    Failed(String),
}

/// The destinations a form offers, before a path is picked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DestinationKind {
    #[default]
    Folder,
    Zip,
    ActiveConnection,
}

impl DestinationKind {
    pub const ALL: [Self; 3] = [Self::Folder, Self::Zip, Self::ActiveConnection];

    pub fn label(self) -> &'static str {
        match self {
            Self::Folder => "Folder",
            Self::Zip => "Zip file",
            Self::ActiveConnection => "Active connection",
        }
    }

    /// Ask for the path (a native dialog) and return the destination;
    /// `None` when the dialog was cancelled.
    pub fn pick(self, title: &str, zip_name: &str) -> Option<ExportDestination> {
        match self {
            Self::Folder => rfd::FileDialog::new()
                .set_title(title)
                .pick_folder()
                .map(ExportDestination::Folder),
            Self::Zip => rfd::FileDialog::new()
                .set_title(title)
                .set_file_name(zip_name)
                .add_filter("Zip archive", &["zip"])
                .save_file()
                .map(ExportDestination::Zip),
            Self::ActiveConnection => Some(ExportDestination::ActiveConnection),
        }
    }
}
