//! Files opened from Finder (ADR-0025).

use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, AllocAnyThread, DefinedClass};
use objc2_app_kit::NSApplicationWillFinishLaunchingNotification;
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager, NSNotification, NSNotificationCenter, NSObject,
};

// Four-character codes from the Apple event headers.
const CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
const OPEN_DOCUMENTS: u32 = u32::from_be_bytes(*b"odoc");
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

type Open = Box<dyn Fn(Vec<PathBuf>)>;

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and nothing here
    // implements Drop.
    #[unsafe(super(NSObject))]
    #[name = "PicaOpenDocuments"]
    #[ivars = Open]
    struct Handler;

    impl Handler {
        // AppKit installs its own handler while launching; one set now
        // replaces it, before the event that launched the app arrives.
        #[unsafe(method(willFinishLaunching:))]
        fn will_finish_launching(&self, _notification: &NSNotification) {
            let manager = NSAppleEventManager::sharedAppleEventManager();
            let handler: &AnyObject = self.as_ref();
            // SAFETY: the selector below takes the two descriptors this
            // method sends, and the handler is kept for the app's lifetime.
            unsafe {
                let _: () = msg_send![
                    &*manager,
                    setEventHandler: handler,
                    andSelector: sel!(openDocuments:reply:),
                    forEventClass: CORE_EVENT_CLASS,
                    andEventID: OPEN_DOCUMENTS,
                ];
            }
        }

        #[unsafe(method(openDocuments:reply:))]
        fn open_documents(&self, event: &NSAppleEventDescriptor, _reply: &NSAppleEventDescriptor) {
            // SAFETY: returns the descriptor for a keyword, or nil.
            let files: Option<Retained<NSAppleEventDescriptor>> =
                unsafe { msg_send![event, paramDescriptorForKeyword: DIRECT_OBJECT] };
            let Some(files) = files else {
                return;
            };
            let path = |file: &NSAppleEventDescriptor| {
                let path = file.fileURLValue()?.path()?;
                Some(PathBuf::from(path.to_string()))
            };
            // A list, counted from one, or a single file by itself.
            let paths: Vec<PathBuf> = match files.numberOfItems() {
                0 => path(&files).into_iter().collect(),
                count => (1..=count)
                    .filter_map(|index| path(&*files.descriptorAtIndex(index)?))
                    .collect(),
            };
            if !paths.is_empty() {
                (self.ivars())(paths);
            }
        }
    }
);

/// Listens for as long as it is kept.
pub struct OpenDocuments {
    _handler: Retained<Handler>,
}

/// Calls `open`, on the main thread, with the files Finder asks the app to open.
/// Call this before the event loop first runs, and keep what it returns for as
/// long as the app runs: macOS does not keep the listener alive.
pub fn on_open_documents(open: impl Fn(Vec<PathBuf>) + 'static) -> OpenDocuments {
    let handler = Handler::alloc().set_ivars(Box::new(open) as Open);
    // SAFETY: NSObject's designated initialiser.
    let handler: Retained<Handler> = unsafe { msg_send![super(handler), init] };
    // SAFETY: the selector takes the notification, and the observer is the
    // handler returned to the caller, who keeps it.
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &handler,
            sel!(willFinishLaunching:),
            Some(NSApplicationWillFinishLaunchingNotification),
            None,
        );
    }
    OpenDocuments { _handler: handler }
}
