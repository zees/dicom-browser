//! macOS: files opened from Finder (double-click, "Open With", a drop on the
//! Dock icon) reach the app as an open-documents Apple Event (`odoc`), not as
//! argv.
//!
//! LaunchServices sends that event to the copy that is already running instead
//! of starting a second one, so macOS needs no single-instance guard of ours:
//! only this handler. It feeds the same channel the Windows hand-off uses
//! (`TaskResult::ExternalOpenPaths`).
//!
//! How: winit owns the application delegate (replacing it panics), so instead
//! we install an `odoc` handler with `NSAppleEventManager`. Apple's rule is to
//! install it in `applicationWillFinishLaunching`, after NSApplication's own
//! default handlers and before a launch-time `odoc` is dispatched. We get that
//! moment from `NSApplicationWillFinishLaunchingNotification`, observed from
//! `main` before the event loop starts.

use std::path::PathBuf;
use std::sync::mpsc::Sender;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::NSApplicationWillFinishLaunchingNotification;
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager, NSInteger, NSNotification, NSNotificationCenter,
    NSObject,
};

const K_CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
const K_AE_OPEN_DOCUMENTS: u32 = u32::from_be_bytes(*b"odoc");
const KEY_DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

struct Ivars {
    tx: Sender<Vec<PathBuf>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "DicomBrowserOpenDocuments"]
    #[ivars = Ivars]
    struct OpenDocuments;

    impl OpenDocuments {
        #[unsafe(method(willFinishLaunching:))]
        fn will_finish_launching(&self, _notification: &NSNotification) {
            let manager: Retained<NSAppleEventManager> =
                // SAFETY: class method with no arguments, returns the shared manager.
                unsafe { msg_send![NSAppleEventManager::class(), sharedAppleEventManager] };
            // SAFETY: `self` lives for the process (leaked in `install`) and
            // implements the selector with the signature the manager calls:
            // (NSAppleEventDescriptor *event, NSAppleEventDescriptor *reply).
            // The class and ID are FourCharCodes (UInt32).
            unsafe {
                let _: () = msg_send![
                    &*manager,
                    setEventHandler: self as &AnyObject,
                    andSelector: sel!(handleOpenDocuments:withReplyEvent:),
                    forEventClass: K_CORE_EVENT_CLASS,
                    andEventID: K_AE_OPEN_DOCUMENTS
                ];
            }
            log::debug!("[APP] macOS open-documents handler installed");
        }

        #[unsafe(method(handleOpenDocuments:withReplyEvent:))]
        fn handle_open_documents(
            &self,
            event: &NSAppleEventDescriptor,
            _reply: &NSAppleEventDescriptor,
        ) {
            let paths = file_paths(event);
            log::info!("[APP] macOS open-documents event: {} file(s)", paths.len());
            if !paths.is_empty() {
                let _ = self.ivars().tx.send(paths);
            }
        }
    }
);

/// The file paths in an `odoc` event's direct object: a list of file
/// references (AE lists are 1-based), or a single one.
fn file_paths(event: &NSAppleEventDescriptor) -> Vec<PathBuf> {
    // SAFETY: AEKeyword is a FourCharCode (UInt32); returns nil when absent.
    let direct: Option<Retained<NSAppleEventDescriptor>> =
        unsafe { msg_send![event, paramDescriptorForKeyword: KEY_DIRECT_OBJECT] };
    let Some(direct) = direct else {
        return Vec::new();
    };
    // SAFETY: `numberOfItems` takes no arguments; 0 for a non-list.
    let count: NSInteger = unsafe { msg_send![&*direct, numberOfItems] };
    let items: Vec<Retained<NSAppleEventDescriptor>> = if count == 0 {
        vec![direct]
    } else {
        (1..=count)
            // SAFETY: 1 <= index <= numberOfItems; returns nil on failure.
            .filter_map(|index| unsafe { msg_send![&*direct, descriptorAtIndex: index] })
            .collect()
    };
    // `fileURLValue` coerces any file reference (furl, alias, bookmark).
    items
        .iter()
        .filter_map(|item| item.fileURLValue())
        .filter_map(|url| url.to_file_path())
        .collect()
}

impl OpenDocuments {
    fn new(mtm: MainThreadMarker, tx: Sender<Vec<PathBuf>>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars { tx });
        // SAFETY: NSObject's designated initialiser.
        unsafe { msg_send![super(this), init] }
    }
}

/// Arrange for opened files to be sent to `tx`. Call from `main` on the main
/// thread, before the event loop starts. Returns false (and does nothing)
/// off the main thread.
pub fn install(tx: Sender<Vec<PathBuf>>) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        log::warn!("[APP] macOS open-documents handler not installed: not on the main thread");
        return false;
    };
    let observer = OpenDocuments::new(mtm, tx);
    let center = NSNotificationCenter::defaultCenter();
    // SAFETY: the observer outlives the registration (leaked below) and
    // implements `willFinishLaunching:` taking one NSNotification.
    unsafe {
        center.addObserver_selector_name_object(
            &observer,
            sel!(willFinishLaunching:),
            Some(NSApplicationWillFinishLaunchingNotification),
            None,
        );
    }
    // Neither the notification centre nor the Apple Event manager retains it;
    // it lives for the process.
    std::mem::forget(observer);
    true
}
