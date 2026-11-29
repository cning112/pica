//! The winit/wgpu application: window lifecycle, input, decode orchestration,
//! GPU uploads and the egui overlay.

use std::collections::VecDeque;
use std::future::Future;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use egui::{Align2, Color32, Id, Layout, Margin, Pos2, Rect, RichText, Vec2};
use egui_wgpu::{Renderer as EguiRenderer, RendererOptions, ScreenDescriptor};
use pica_core::cache::ByteLru;
use pica_core::decode::{DecodeEvent, DecodeLevel, DecodeService, DecodeTask};
use pica_core::formats::DecodedFrame;
use pica_core::{
    DecodeTarget, DecoderRegistry, EditSession, EditStack, FitSpec, LibraryItem, Photo,
};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::keyboard::ModifiersState;
use winit::window::{CursorIcon, Fullscreen, ResizeDirection, Window, WindowId};

use crate::chrome::Chrome;
use crate::commands::{command_for, Command};
use crate::edges;
use crate::exports::Exports;
use crate::failures::Failures;
use crate::files;
use crate::folders::{Answer, Folders, ScanJob};
use crate::gallery::{Gallery, Request};
use crate::gpu::{Gpu, ImageRenderer, TextureCache, Trouble};
use crate::platform;
use crate::prefetch::{self, CachedCopy};
use crate::scan::Scan;
use crate::view::{self, ViewState};
use crate::watch::FolderWatch;

/// What to show when Pica starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Initial {
    Nothing,
    Path(PathBuf),
    /// The system photo library.
    Library,
}

#[derive(Debug, Clone, Copy)]
enum Choice {
    Folder,
    Photo,
}

/// Slider changes settle for this long before touching the disk.
const SIDECAR_DEBOUNCE: Duration = Duration::from_millis(300);
const STATUS_TTL: Duration = Duration::from_secs(6);
/// Attempts to rebuild lost graphics before giving up.
const GRAPHICS_ATTEMPTS: u32 = 5;
const GRAPHICS_RETRY: Duration = Duration::from_secs(1);
/// Rescan this long after the folder last changed.
const FOLDER_SETTLE: Duration = Duration::from_millis(400);
/// Re-plan prefetch this long after the last resize event.
const RESIZE_SETTLE: Duration = Duration::from_millis(150);
/// Pause before each scripted smoke command, long enough for a decode.
const SMOKE_STEP: Duration = Duration::from_millis(350);
/// Files dropped this close together were dropped together.
const SAME_DROP: Duration = Duration::from_millis(300);
const DOUBLE_CLICK: Duration = Duration::from_millis(350);
/// Pointer travel, in logical pixels, that turns a press into a drag.
const DRAG_THRESHOLD: f32 = 4.0;
/// Size of a new window, in logical pixels.
const DEFAULT_WINDOW: LogicalSize<f64> = LogicalSize::new(1280.0, 860.0);

const ACCENT: Color32 = Color32::from_rgb(242, 185, 92);
const MUTED: Color32 = Color32::from_rgb(150, 150, 160);
const PANEL_BG: Color32 = Color32::from_rgba_premultiplied(14, 14, 18, 235);

#[derive(Debug, Clone)]
pub enum UserEvent {
    DecodeReady,
    /// A sidecar write failed on the writer thread.
    SaveFailed,
    /// An export thread has a result to collect.
    ExportFinished,
    /// The open dialog closed, with a choice unless it was cancelled.
    Chosen(Option<PathBuf>),
    /// The system asks Pica to show this.
    Open(PathBuf),
    /// The photo library's pictures arrived, or why they could not.
    LibraryListed(Result<Vec<LibraryItem>, String>),
    /// A folder scan finished; `id` says which folder it was for.
    Scanned {
        id: u64,
        result: Result<Scan, String>,
    },
    /// Something changed in the folder with this identifier.
    FolderChanged(u64),
    /// The graphics device of this generation was lost.
    GraphicsLost(u64),
    /// A graphics operation failed.
    GraphicsError(String),
    /// The graphics device of this generation ran out of memory.
    GraphicsFull(u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FrameKey {
    file_id: u64,
    level: DecodeLevel,
}

#[derive(Clone, Copy)]
struct DisplayState {
    file_id: u64,
    /// Logical (full-resolution, oriented, uncropped) dimensions.
    width: u32,
    height: u32,
    level: DecodeLevel,
    /// Actual texture long edge, used to detect a same-level upgrade.
    decoded_long_edge: u32,
}

impl DisplayState {
    fn cached_copy(&self) -> CachedCopy {
        CachedCopy {
            level: self.level,
            long_edge: self.decoded_long_edge,
            source: (self.width, self.height),
        }
    }
}

struct Status {
    text: String,
    created: Instant,
    error: bool,
}

pub struct PicaApp {
    proxy: EventLoopProxy<UserEvent>,
    window: Option<Arc<Window>>,
    gpu: Option<Gpu>,
    renderer: Option<ImageRenderer>,
    egui_ctx: egui::Context,
    egui_state: Option<egui_winit::State>,
    egui_renderer: Option<EguiRenderer>,

    registry: Arc<DecoderRegistry>,
    decode: Option<DecodeService>,
    gallery: Gallery,

    frames: ByteLru<FrameKey>,
    textures: TextureCache,
    display: Option<DisplayState>,
    view: ViewState,

    edit_session: EditSession,
    /// Where the edits of library pictures are saved.
    library_edits: PathBuf,

    cursor: Option<Pos2>,
    /// The window edge under the pointer, whose cursor is showing.
    edge: Option<ResizeDirection>,
    /// The last press on the title strip, to notice a double-click.
    title_click: Option<Instant>,
    /// Where the title strip was pressed, until the pointer moves enough to
    /// mean a drag.
    title_press: Option<Pos2>,
    modifiers: ModifiersState,
    /// The command running now comes from a key being held down.
    key_repeating: bool,
    last_click: Option<(Instant, Pos2)>,
    status: Option<Status>,
    last_decode_ms: Option<f32>,
    quit: bool,
    fullscreen: bool,
    smoke_deadline: Option<Instant>,
    reported_first_frame: bool,
    started: Instant,
    screenshot_path: Option<PathBuf>,
    screenshot_taken: bool,
    frames_rendered: u32,
    retry_render_at: Option<Instant>,
    /// When egui wants to draw again, for tooltips and the like.
    ui_repaint_at: Option<Instant>,
    /// Counts graphics devices, so reports about a replaced one are ignored.
    graphics_generation: u64,
    /// When to try rebuilding graphics again, and how often it has failed.
    graphics_retry: Option<(Instant, u32)>,
    /// Why the window never opened, or could not be kept.
    start_failure: Option<anyhow::Error>,
    resize_settle_at: Option<Instant>,
    /// The current image's fit specification as of the last prefetch plan, so an
    /// edit re-plans only when it changes how many pixels the view needs.
    planned_fit: Option<(u64, FitSpec)>,
    /// Physical size assumed for the window until the surface exists.
    expected_viewport: (u32, u32),
    exports: Exports,
    failures: Failures,
    /// The folder on screen and any on its way.
    folders: Folders<Option<FolderWatch>>,
    /// When the folder will have settled enough to scan again.
    rescan_at: Option<Instant>,
    /// Why nothing is open, shown until something is.
    empty_notice: Option<String>,
    dialog_open: bool,
    /// When files were last dropped on the window.
    dropped: Option<Instant>,
    /// A thread is listing the photo library.
    listing_library: bool,
    /// The library is still what was last asked for.
    library_wanted: bool,
    /// The stack as it was when a slider drag began, until the drag changes it.
    drag_from: Option<EditStack>,
    /// Open the library as soon as there is a window.
    open_library_at_start: bool,
    /// Commands still to run in a smoke test, and when the next is due.
    script: VecDeque<Command>,
    script_due: Instant,
    chrome: Chrome,
    /// Whether the last frame drew the controls.
    chrome_drawn: bool,
    /// Show decode time and cache figures.
    debug: bool,
}

impl PicaApp {
    pub fn new(proxy: EventLoopProxy<UserEvent>, initial: Initial) -> Self {
        let egui_ctx = egui::Context::default();
        configure_egui(&egui_ctx);

        let registry = Arc::new(platform::sources());
        let open_library_at_start = match &initial {
            Initial::Library => true,
            Initial::Path(path) => is_system_library(path),
            Initial::Nothing => false,
        };

        let save_failed = proxy.clone();
        let edit_session = EditSession::with_waker(
            SIDECAR_DEBOUNCE,
            Arc::new(move || {
                let _ = save_failed.send_event(UserEvent::SaveFailed);
            }),
        );

        let mut app = Self {
            proxy,
            window: None,
            gpu: None,
            renderer: None,
            egui_ctx,
            egui_state: None,
            egui_renderer: None,
            registry,
            decode: None,
            gallery: Gallery::empty(),
            frames: ByteLru::with_default_budget(),
            textures: TextureCache::with_default_budget(),
            display: None,
            view: ViewState::default(),
            edit_session,
            library_edits: platform::library_edits_dir(),
            cursor: None,
            edge: None,
            title_click: None,
            title_press: None,
            modifiers: ModifiersState::empty(),
            key_repeating: false,
            last_click: None,
            status: None,
            last_decode_ms: None,
            quit: false,
            fullscreen: false,
            smoke_deadline: std::env::var("PICA_SMOKE_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms)),
            reported_first_frame: false,
            started: Instant::now(),
            screenshot_path: std::env::var_os("PICA_SCREENSHOT").map(PathBuf::from),
            screenshot_taken: false,
            frames_rendered: 0,
            retry_render_at: None,
            ui_repaint_at: None,
            graphics_generation: 0,
            graphics_retry: None,
            start_failure: None,
            resize_settle_at: None,
            planned_fit: None,
            expected_viewport: (1, 1),
            exports: Exports::default(),
            failures: Failures::default(),
            folders: Folders::default(),
            rescan_at: None,
            empty_notice: None,
            dialog_open: false,
            dropped: None,
            listing_library: false,
            library_wanted: false,
            drag_from: None,
            open_library_at_start,
            script: smoke_script(),
            script_due: Instant::now() + SMOKE_STEP,
            chrome: Chrome::new(Instant::now()),
            chrome_drawn: false,
            debug: std::env::var_os("PICA_DEBUG").is_some(),
        };
        if let (Initial::Path(path), false) = (&initial, open_library_at_start) {
            app.set_gallery(path);
        }
        app
    }

    /// Why Pica could not open its window, or keep drawing in it.
    pub fn take_start_failure(&mut self) -> Option<anyhow::Error> {
        self.start_failure.take()
    }

    /// Starts decoding the first image before the window exists, which is the
    /// slow part of launch (ADR-0007).
    fn start_decoding(&mut self, scale_factor: f64) {
        let proxy = self.proxy.clone();
        let wake = Arc::new(move || {
            let _ = proxy.send_event(UserEvent::DecodeReady);
        });
        self.decode = Some(DecodeService::new(self.registry.clone(), None, wake));
        self.expected_viewport = DEFAULT_WINDOW.to_physical::<u32>(scale_factor).into();
        if !self.gallery.is_empty() {
            self.load_edits_for_current();
            self.request_prefetch();
        }
    }

    fn init_gpu(&mut self, window: Arc<Window>) -> Result<()> {
        // Lets a smoke run check how a failed start is reported.
        anyhow::ensure!(
            std::env::var_os("PICA_SMOKE_FAIL_START").is_none(),
            "failure requested by PICA_SMOKE_FAIL_START"
        );
        self.graphics_generation += 1;
        let generation = self.graphics_generation;
        let proxy = self.proxy.clone();
        let gpu = Gpu::new(window.clone(), move |trouble| {
            let event = match trouble {
                Trouble::Lost(message) => {
                    tracing::warn!(message, "graphics device lost");
                    UserEvent::GraphicsLost(generation)
                }
                Trouble::Full => {
                    tracing::error!("out of graphics memory");
                    UserEvent::GraphicsFull(generation)
                }
                Trouble::Error(message) => {
                    tracing::error!(message, "graphics error");
                    UserEvent::GraphicsError(message)
                }
            };
            let _ = proxy.send_event(event);
        })?;
        let renderer = ImageRenderer::new(&gpu.device, gpu.format);
        let egui_renderer = EguiRenderer::new(&gpu.device, gpu.format, RendererOptions::default());
        let egui_state = egui_winit::State::new(
            self.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            window.as_ref(),
            Some(window.scale_factor() as f32),
            None,
            None,
        );

        if self.smoke_deadline.is_some() {
            // Headless verification still needs a visible drawable; make the
            // throwaway smoke window unmissable and focused.
            window.set_window_level(winit::window::WindowLevel::AlwaysOnTop);
            window.focus_window();
        }
        self.window = Some(window.clone());
        self.gpu = Some(gpu);
        self.renderer = Some(renderer);
        self.egui_state = Some(egui_state);
        self.egui_renderer = Some(egui_renderer);

        if !self.gallery.is_empty() {
            self.ensure_display();
            // The surface may differ from the size the first plan assumed.
            self.request_prefetch();
        }
        if std::mem::take(&mut self.open_library_at_start) {
            self.open_library();
        }
        window.request_redraw();
        Ok(())
    }

    /// Discards everything made from the lost device and makes it again from
    /// what is held in memory (ADR-0024). `failures` counts attempts so far.
    fn rebuild_graphics(&mut self, event_loop: &ActiveEventLoop, failures: u32) {
        let Some(window) = self.window.clone() else {
            return;
        };
        self.textures.clear();
        self.display = None;
        // The surface goes first: a window can have only one.
        self.gpu = None;
        self.renderer = None;
        self.egui_renderer = None;
        self.egui_state = None;
        // A new context sends its fonts to the new renderer.
        self.egui_ctx = egui::Context::default();
        configure_egui(&self.egui_ctx);
        self.frames_rendered = 0;

        match self.init_gpu(window) {
            Ok(()) => {
                tracing::info!("graphics rebuilt");
                self.graphics_retry = None;
                self.set_status("The graphics system restarted.");
            }
            Err(error) if failures + 1 < GRAPHICS_ATTEMPTS => {
                tracing::warn!(%error, "could not rebuild graphics yet");
                self.graphics_retry = Some((Instant::now() + GRAPHICS_RETRY, failures + 1));
            }
            Err(error) => {
                self.start_failure = Some(error.context("graphics were lost for good"));
                self.persist_edits_now();
                event_loop.exit();
            }
        }
    }

    /// Drops every texture and gives up on the size of the current photo that
    /// did not fit, so that a smaller one is shown instead.
    fn free_graphics_memory(&mut self) {
        let shown = self.display.map(|display| display.level);
        self.textures.clear();
        self.display = None;
        let reason = "there is not enough graphics memory";
        if let Some(id) = self.gallery.current_id() {
            let level = match shown {
                Some(DecodeLevel::FullRes) => DecodeLevel::FullRes,
                _ => DecodeLevel::ScreenFit,
            };
            self.failures.record(id, level, reason.to_string());
            self.frames.remove(&FrameKey { file_id: id, level });
            if level == DecodeLevel::FullRes {
                self.show_error(format!("Cannot show this photo at full size: {reason}"));
            }
        }
        self.ensure_display();
        self.request_prefetch();
        self.request_redraw();
    }

    // ------------------------------------------------------------------
    // Navigation and decode orchestration
    // ------------------------------------------------------------------

    fn go_relative(&mut self, delta: isize) {
        let changed = if delta < 0 {
            self.gallery.prev()
        } else {
            self.gallery.next()
        };
        if changed {
            self.after_navigation();
        }
    }

    fn after_navigation(&mut self) {
        self.update_window_title();
        // Opening the new session flushes the previous image first.
        self.load_edits_for_current();
        self.view.reset();
        self.display = None;
        self.ensure_display();
        self.request_prefetch();
        self.request_redraw();
    }

    fn set_gallery(&mut self, path: &Path) {
        if is_system_library(path) {
            self.open_library();
            return;
        }
        let request = match Request::new(path) {
            Ok(request) => request,
            Err(error) => {
                self.report_open_failure(format!("{error:#}"));
                return;
            }
        };
        self.library_wanted = false;
        let watch = self.watch(&request, self.folders.next_id());
        // A file asked for by name is shown before its folder has been read.
        let file = request
            .selected
            .clone()
            .filter(|file| self.registry.supports(file));
        let job = match file {
            Some(file) => {
                self.persist_edits_now();
                self.rescan_at = None;
                self.gallery.open_file(&request.root, file);
                self.show_new_photos(None);
                self.status = None;
                self.folders.show(request, watch)
            }
            None => self.folders.open(request, watch),
        };
        self.scan(job);
        self.request_redraw();
    }

    fn watch(&self, request: &Request, id: u64) -> Option<FolderWatch> {
        let proxy = self.proxy.clone();
        let changed = move || {
            let _ = proxy.send_event(UserEvent::FolderChanged(id));
        };
        let recursive = request.limits.depth > 0;
        match FolderWatch::start(&request.root, recursive, self.registry.clone(), changed) {
            Ok(watch) => Some(watch),
            Err(error) => {
                // Regaining focus still rescans.
                tracing::warn!(%error, folder = %request.root.display(), "cannot watch");
                None
            }
        }
    }

    /// Reads a folder on another thread.
    fn scan(&mut self, job: ScanJob) {
        let registry = self.registry.clone();
        let proxy = self.proxy.clone();
        let id = job.id;
        let scan = thread::Builder::new()
            .name("pica-scan".into())
            .spawn(move || {
                let result = job
                    .request
                    .scan(&registry)
                    .map_err(|error| format!("{error:#}"));
                let _ = proxy.send_event(UserEvent::Scanned { id, result });
            });
        if let Err(error) = scan {
            self.folders.not_scanning(id);
            self.show_error(format!("Could not read the folder: {error}"));
        }
    }

    /// Rescans the folder on screen, now or when the scan under way finishes.
    fn rescan(&mut self) {
        if let Some(job) = self.folders.rescan() {
            self.scan(job);
        }
    }

    fn scanned(&mut self, id: u64, result: Result<Scan, String>) {
        match self.folders.scanned(id) {
            Answer::Stale => return,
            Answer::Opening => self.finish_opening(result),
            Answer::Shown { announce } => match result {
                Ok(found) => {
                    let note = found.skipped.summary();
                    self.refresh_gallery(found);
                    if announce {
                        self.announce_opened(note);
                    }
                }
                Err(message) => {
                    tracing::warn!(message, "rescan failed");
                    let gone = self
                        .folders
                        .shown()
                        .filter(|request| !request.root.exists())
                        .map(Request::name);
                    if let Some(name) = gone {
                        self.refresh_gallery(Scan::default());
                        self.empty_notice = Some(format!("{name} is no longer available."));
                    }
                }
            },
        }
        if let Some(job) = self.folders.owed_scan() {
            self.scan(job);
        }
        self.request_redraw();
    }

    /// Puts the folder that was on its way on screen. If it cannot be shown,
    /// what was there stays, and stays watched.
    fn finish_opening(&mut self, result: Result<Scan, String>) {
        let Some(request) = self.folders.opening().cloned() else {
            return;
        };
        let opened = result.and_then(|found| {
            tracing::info!(photos = found.photos.len(), "folder read");
            self.persist_edits_now();
            self.gallery
                .open(&request, found)
                .map_err(|error| format!("{error:#}"))
        });
        match opened {
            Ok(skipped) => {
                self.folders.arrived();
                self.rescan_at = None;
                self.show_new_photos(skipped.summary());
            }
            Err(message) => {
                self.folders.abandon();
                self.report_open_failure(message);
            }
        }
    }

    fn refresh_gallery(&mut self, found: Scan) {
        let before = self.gallery.current_id();
        if !self.gallery.refresh(found) {
            return;
        }
        tracing::info!(
            photos = self.gallery.len(),
            position = self.gallery.index() + 1,
            "folder changed"
        );
        if self.gallery.is_empty() {
            let name = self.folders.shown().map(Request::name);
            self.empty_notice = name.map(|name| format!("No photos left in {name}."));
        } else {
            self.empty_notice = None;
        }
        if self.gallery.current_id() == before {
            self.request_prefetch();
            self.request_redraw();
        } else {
            self.after_navigation();
        }
    }

    fn announce_opened(&mut self, note: Option<String>) {
        let count = self.gallery.len();
        let mut status = format!("Opened {count} photo{}.", if count == 1 { "" } else { "s" });
        if let Some(note) = note {
            status = format!("{status} {note}");
        }
        self.set_status(status);
    }

    /// Starts over with the photos the gallery now holds.
    fn show_new_photos(&mut self, note: Option<String>) {
        self.empty_notice = None;
        if let Some(decode) = &self.decode {
            decode.cancel_all();
        }
        self.frames.clear();
        self.textures.clear();
        self.failures.clear();
        self.display = None;
        self.view.reset();
        self.load_edits_for_current();
        self.ensure_display();
        self.update_window_title();
        self.request_prefetch();
        self.announce_opened(note);
        self.request_redraw();
    }

    /// Whatever was open stays open.
    fn report_open_failure(&mut self, message: String) {
        if self.gallery.is_empty() {
            self.empty_notice = Some(message);
            self.request_redraw();
        } else {
            self.show_error(message);
        }
    }

    /// Lists the system photo library on another thread: it may take a while,
    /// and the first time it waits for permission.
    fn open_library(&mut self) {
        let Some(library) = self.registry.library().cloned() else {
            self.report_open_failure("Apple Photos can only be opened on macOS.".to_string());
            return;
        };
        // The latest request wins over a folder still on its way.
        self.library_wanted = true;
        self.folders.abandon();
        if self.listing_library {
            return;
        }
        let proxy = self.proxy.clone();
        let listing = thread::Builder::new()
            .name("pica-library".into())
            .spawn(move || {
                let items = library.list().map_err(|error| error.to_string());
                let _ = proxy.send_event(UserEvent::LibraryListed(items));
            });
        match listing {
            Ok(_) => {
                self.listing_library = true;
                self.set_status("Opening Apple Photos…");
                self.request_redraw();
            }
            Err(error) => self.report_open_failure(format!("Could not open Apple Photos: {error}")),
        }
    }

    fn show_library(&mut self, items: Result<Vec<LibraryItem>, String>) {
        self.listing_library = false;
        if !std::mem::take(&mut self.library_wanted) {
            // Something else was opened while the library was being listed.
            return;
        }
        match items {
            Ok(items) if items.is_empty() => {
                self.status = None;
                self.report_open_failure("Your photo library has no pictures.".to_string());
            }
            Ok(items) => {
                if let Err(error) = std::fs::create_dir_all(&self.library_edits) {
                    // Saving will report the same problem if an edit is made.
                    tracing::warn!(%error, "no folder for library edits");
                }
                self.persist_edits_now();
                self.folders.close();
                self.rescan_at = None;
                self.gallery.show_library(items);
                self.show_new_photos(None);
            }
            Err(message) => {
                self.status = None;
                self.report_open_failure(message);
            }
        }
    }

    fn best_cached(&mut self, file_id: u64) -> Option<(DecodeLevel, Arc<DecodedFrame>)> {
        for level in [
            DecodeLevel::FullRes,
            DecodeLevel::ScreenFit,
            DecodeLevel::Preview,
        ] {
            // A size that failed, on the GPU too, is not offered again.
            if self.failures.blocks(file_id, level) {
                continue;
            }
            if let Some(frame) = self.frames.get(&FrameKey { file_id, level }) {
                return Some((level, frame));
            }
        }
        None
    }

    fn ensure_display(&mut self) {
        let Some(file_id) = self.gallery.current_id() else {
            self.display = None;
            return;
        };

        let existing = self.textures.cached_copy(&file_id).and_then(|copy| {
            let (width, height) = self.textures.logical_dimensions(&file_id)?;
            Some(DisplayState {
                file_id,
                width,
                height,
                level: copy.level,
                decoded_long_edge: copy.long_edge,
            })
        });
        let best = self.best_cached(file_id);

        if let Some((level, frame)) = best.filter(|_| self.renderer.is_some()) {
            let existing_copy = existing.map(|display| display.cached_copy());
            if prefetch::is_better(existing_copy, copy_of(level, &frame)) {
                let display = self.upload_texture_for(file_id, level, &frame);
                self.display = Some(display);
                return;
            }
        }
        self.display = existing;
    }

    fn upload_texture_for(
        &mut self,
        file_id: u64,
        level: DecodeLevel,
        frame: &Arc<DecodedFrame>,
    ) -> DisplayState {
        let gpu = self.gpu.as_ref().expect("GPU initialised before upload");
        let renderer = self
            .renderer
            .as_ref()
            .expect("renderer initialised before upload");
        let texture = renderer.upload_frame(&gpu.device, &gpu.queue, frame, level);
        let decoded_long_edge = texture.width.max(texture.height);
        let protect = self.gallery.current_id();
        self.textures.insert(file_id, texture, protect);
        let (width, height) = frame.logical_dimensions();
        DisplayState {
            file_id,
            width,
            height,
            level,
            decoded_long_edge,
        }
    }

    fn request_prefetch(&mut self) {
        let Some(current) = self.gallery.current_id() else {
            return;
        };
        self.planned_fit = Some((current, self.fit_for(current)));
        let window = self.gallery.prefetch_window();
        if let Some(decode) = &self.decode {
            decode.cancel_except(&window);
        }

        let plan = prefetch::plan(
            &prefetch::PrefetchInput {
                current,
                window: &window,
                zoomed: self.view.zoom > 1.001,
                preview_dim: prefetch::PREVIEW_DIM,
            },
            |id| self.fit_for(id),
            |id| self.best_frame_copy(id),
            |id| self.textures.cached_copy(&id),
        );

        let Some(decode) = &self.decode else {
            return;
        };
        for job in plan {
            if self.failures.blocks(job.file_id, job.level) {
                continue;
            }
            if let Some(photo) = self.gallery.photo(job.file_id) {
                decode.submit(DecodeTask::new(
                    job.file_id,
                    photo.clone(),
                    job.level,
                    job.target,
                ));
            }
        }
    }

    /// Best quality already decoded for an image, without changing LRU order.
    fn best_frame_copy(&self, file_id: u64) -> Option<CachedCopy> {
        [
            DecodeLevel::FullRes,
            DecodeLevel::ScreenFit,
            DecodeLevel::Preview,
        ]
        .into_iter()
        .find_map(|level| {
            self.frames
                .peek(&FrameKey { file_id, level })
                .map(|frame| copy_of(level, frame))
        })
    }

    /// What the fit view needs from an image: the viewport plus that image's own
    /// crop and rotation.
    fn fit_for(&self, file_id: u64) -> FitSpec {
        let edits = self
            .gallery
            .photo(file_id)
            .map(|photo| self.edit_session.stack_for(&self.edit_key(photo)))
            .unwrap_or_default();
        let viewport = self.viewport();
        FitSpec::new(viewport.width() as u32, viewport.height() as u32, &edits)
    }

    /// Full resolution is only worth decoding once the user zooms past fit.
    /// The decode service coalesces repeated calls, so wheel ticks are cheap.
    fn maybe_request_full_res(&mut self) {
        let Some(file_id) = self.gallery.current_id() else {
            return;
        };
        let frame = self.best_frame_copy(file_id).map(|copy| copy.level);
        let texture = self.textures.cached_copy(&file_id).map(|copy| copy.level);
        if !prefetch::needs_full_res(self.view.zoom, frame.max(texture))
            || self.failures.blocks(file_id, DecodeLevel::FullRes)
        {
            return;
        }
        let Some(photo) = self.gallery.photo(file_id) else {
            return;
        };
        if let Some(decode) = &self.decode {
            decode.submit(DecodeTask::new(
                file_id,
                photo.clone(),
                DecodeLevel::FullRes,
                DecodeTarget::Full,
            ));
        }
    }

    fn drain_decode_results(&mut self) {
        // Results that arrive while there is no renderer stay queued.
        if self.renderer.is_none() {
            return;
        }
        let events = self
            .decode
            .as_ref()
            .map(DecodeService::drain)
            .unwrap_or_default();
        for event in events {
            self.handle_decode_event(event);
        }
    }

    fn handle_decode_event(&mut self, event: DecodeEvent) {
        if event.is_cancelled() {
            return;
        }
        let file_id = event.task.file_id;
        let level = event.task.level;
        if !self.gallery.prefetch_window().contains(&file_id) {
            return;
        }

        match event.result {
            Ok(frame) => {
                self.last_decode_ms = Some(event.elapsed.as_secs_f32() * 1000.0);
                let frame = Arc::new(frame);
                self.frames
                    .insert(FrameKey { file_id, level }, frame.clone());

                let is_current = self.gallery.current_id() == Some(file_id);
                let candidate = copy_of(level, &frame);
                let should_upload = if is_current {
                    let existing = self.display.map(|display| display.cached_copy());
                    prefetch::is_better(existing, candidate)
                } else {
                    // Neighbours may be warm at screen-fit quality too. Never
                    // upload a neighbour's full-res texture: only the current
                    // image earns that memory.
                    level != DecodeLevel::FullRes
                        && prefetch::is_better(self.textures.cached_copy(&file_id), candidate)
                };

                if should_upload {
                    let display = self.upload_texture_for(file_id, level, &frame);
                    if is_current {
                        self.display = Some(display);
                    }
                }
                self.request_redraw();
            }
            Err(error) => {
                if error.is_cancelled() {
                    return;
                }
                tracing::warn!(%error, ?level, "decode failed");
                let reason = error.reason();
                // A neighbour's failure waits until that photo is on screen.
                if level == DecodeLevel::FullRes && self.gallery.current_id() == Some(file_id) {
                    self.show_error(format!("Cannot show this photo at full size: {reason}"));
                }
                self.failures.record(file_id, level, reason);
                self.request_redraw();
            }
        }
    }

    // ------------------------------------------------------------------
    // Sidecars
    // ------------------------------------------------------------------

    /// Opens the current image's edit session. `EditSession::open` flushes the
    /// *previous* image first, so this is safe after the gallery cursor moved.
    fn load_edits_for_current(&mut self) {
        let key = self.gallery.current().map(|photo| self.edit_key(photo));
        if let Some(warning) = self.edit_session.open(key) {
            self.show_error(warning);
        }
    }

    /// The path whose sidecar holds `photo`'s edits.
    fn edit_key(&self, photo: &Photo) -> PathBuf {
        photo.edit_key(&self.library_edits)
    }

    fn mark_edited(&mut self) {
        self.edit_session.mark_edited();
        // A rotation or crop can need a larger decode than the one on screen.
        let fit = self.gallery.current_id().map(|id| (id, self.fit_for(id)));
        if fit != self.planned_fit {
            self.request_prefetch();
        }
        self.request_redraw();
    }

    fn report_save_failures(&mut self) {
        for failure in self.edit_session.take_failures() {
            // A library picture's edit file is named after its identifier.
            let name = self
                .gallery
                .photos()
                .find(|photo| self.edit_key(photo) == failure.image)
                .map_or_else(|| file_name(&failure.image), Photo::name);
            self.show_error(format!(
                "Edits to {name} were not saved: {}",
                failure.message
            ));
        }
    }

    /// Writes an edited copy of the current image on a background thread.
    fn start_export(&mut self) {
        let Some(photo) = self.gallery.current().cloned() else {
            return;
        };
        let edits = self.edit_session.stack().clone();
        let proxy = self.proxy.clone();
        let wake = move || {
            let _ = proxy.send_event(UserEvent::ExportFinished);
        };
        let status = format!("Exporting {}…", photo.name());
        self.exports.start(
            self.registry.clone(),
            photo,
            edits,
            platform::export_dir(),
            wake,
        );
        self.set_status(status);
    }

    fn report_exports(&mut self) {
        for result in self.exports.finished() {
            match result {
                // A library picture's copy lands somewhere else, so say where.
                Ok(path) => {
                    let folder = path.parent().map(file_name).unwrap_or_default();
                    self.set_status(format!("Exported {} to {folder}", file_name(&path)));
                }
                Err(message) => self.show_error(format!("Export failed: {message}")),
            }
        }
    }

    /// Moves the current file, and its edits, to the system trash.
    fn trash_current(&mut self) {
        let (Some(id), Some(photo)) = (self.gallery.current_id(), self.gallery.current()) else {
            return;
        };
        let Some(path) = photo.file().map(Path::to_path_buf) else {
            self.show_error("Pictures in Apple Photos can only be removed in Photos.");
            return;
        };
        // Pending edits are written first, so that they go along.
        self.edit_session.close();
        match files::move_to_trash(&path, files::system_trash) {
            Ok(warning) => {
                self.gallery.remove(id);
                if self.gallery.is_empty() {
                    let name = self.folders.shown().map(Request::name);
                    self.empty_notice = name.map(|name| format!("No photos left in {name}."));
                }
                self.after_navigation();
                let moved = format!("Moved {} to the Trash.", file_name(&path));
                match warning {
                    Some(warning) => self.show_error(format!("{moved} But {warning}")),
                    None => self.set_status(moved),
                }
            }
            Err(reason) => {
                self.load_edits_for_current();
                self.show_error(format!("Could not move to the Trash: {reason}"));
            }
        }
    }

    fn reveal_current(&mut self) {
        let Some(photo) = self.gallery.current() else {
            return;
        };
        let Some(path) = photo.file() else {
            self.show_error("This picture is in Apple Photos.");
            return;
        };
        if let Err(error) = files::reveal(path) {
            self.show_error(format!("Could not show the file: {error}"));
        }
    }

    fn persist_edits_now(&mut self) {
        self.edit_session.flush_now();
    }

    // ------------------------------------------------------------------
    // Rendering helpers
    // ------------------------------------------------------------------

    fn update_window_title(&self) {
        let Some(window) = &self.window else {
            return;
        };
        let title = self
            .gallery
            .current()
            .map(|photo| format!("Pica — {}", photo.name()))
            .unwrap_or_else(|| "Pica".to_string());
        window.set_title(&title);
    }

    fn request_redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn viewport(&self) -> Rect {
        // Before the surface exists, plan for the window we are about to open.
        let (width, height) = self
            .gpu
            .as_ref()
            .map(Gpu::screen_size)
            .unwrap_or(self.expected_viewport);
        Rect::from_min_size(Pos2::ZERO, Vec2::new(width as f32, height as f32))
    }

    fn display_dimensions(&self) -> Option<Vec2> {
        let display = self.display?;
        Some(view::display_dimensions_size(
            display.width,
            display.height,
            self.edit_session.stack(),
        ))
    }

    fn zoom_percent(&self) -> Option<f32> {
        let dims = self.display_dimensions()?;
        let viewport = self.viewport();
        let fit = view::fit_scale(viewport.size(), dims);
        Some(self.view.zoom * fit * 100.0)
    }

    fn level_label(&self) -> &'static str {
        match self.display.map(|display| display.level) {
            Some(DecodeLevel::FullRes) => "FULL",
            Some(DecodeLevel::ScreenFit) => "SCREEN",
            Some(DecodeLevel::Preview) => "PREVIEW",
            None => "—",
        }
    }

    fn show_error(&mut self, text: impl Into<String>) {
        self.status = Some(Status {
            text: text.into(),
            created: Instant::now(),
            error: true,
        });
        self.request_redraw();
    }

    fn set_status(&mut self, text: impl Into<String>) {
        self.status = Some(Status {
            text: text.into(),
            created: Instant::now(),
            error: false,
        });
    }

    fn acquire_surface(&mut self) -> Option<wgpu::SurfaceTexture> {
        let frame = {
            let gpu = self.gpu.as_ref()?;
            gpu.surface.get_current_texture()
        };
        match frame {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => Some(frame),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                if let Some(gpu) = self.gpu.as_mut() {
                    gpu.reconfigure();
                }
                self.retry_render_at = Some(Instant::now() + Duration::from_millis(16));
                None
            }
            wgpu::CurrentSurfaceTexture::Occluded => {
                // The window is fully hidden (or minimised). Try again shortly so
                // it cannot come back blank when the user returns to it.
                self.retry_render_at = Some(Instant::now() + Duration::from_millis(500));
                None
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                self.retry_render_at = Some(Instant::now() + Duration::from_millis(100));
                None
            }
            wgpu::CurrentSurfaceTexture::Validation => None,
        }
    }

    /// Draws a frame unless the graphics device has gone. A loss can strike
    /// part way through a frame, where the interface renderer panics; that
    /// panic is dropped, because everything it touched is about to be rebuilt.
    fn draw(&mut self) {
        if self.gpu.as_ref().is_some_and(|gpu| gpu.is_lost(false)) {
            return;
        }
        if let Err(panic) = panic::catch_unwind(AssertUnwindSafe(|| self.render())) {
            if !self.gpu.as_ref().is_some_and(|gpu| gpu.is_lost(true)) {
                panic::resume_unwind(panic);
            }
        }
    }

    fn render(&mut self) {
        self.frames_rendered = self.frames_rendered.saturating_add(1);
        tracing::trace!(frame = self.frames_rendered, "render");
        let Some(window) = self.window.clone() else {
            return;
        };
        // Graphics may be waiting to be rebuilt.
        if self.egui_state.is_none() {
            return;
        }

        // Acquire first: an occluded window still builds a UI frame so that
        // egui's sizing pass completes and the next visible frame is correct.
        let surface_frame = self.acquire_surface();

        let raw_input = self
            .egui_state
            .as_mut()
            .expect("egui state initialised")
            .take_egui_input(&window);
        let ctx = self.egui_ctx.clone();
        let mut full_output = ctx.run_pass(raw_input, |ctx| self.draw_ui(ctx));
        let paint_jobs = ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
        // "Never" is a duration too long to add to the clock.
        self.ui_repaint_at = full_output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .and_then(|viewport| Instant::now().checked_add(viewport.repaint_delay));

        let Some(gpu) = self.gpu.as_ref() else {
            full_output.textures_delta.clear();
            return;
        };
        let screen = ScreenDescriptor {
            size_in_pixels: [gpu.config.width, gpu.config.height],
            pixels_per_point: full_output.pixels_per_point,
        };

        let egui_renderer = self
            .egui_renderer
            .as_mut()
            .expect("egui renderer initialised");
        for (id, deltas) in &full_output.textures_delta.set {
            for delta in deltas {
                egui_renderer.update_texture(&gpu.device, &gpu.queue, *id, delta);
            }
        }
        // egui insists the changes are cleared before they are dropped, which
        // a panic further down would do.
        let finished_textures = std::mem::take(&mut full_output.textures_delta.free);
        full_output.textures_delta.clear();
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("pica-frame-encoder"),
            });
        let user_command_buffers = egui_renderer.update_buffers(
            &gpu.device,
            &gpu.queue,
            &mut encoder,
            &paint_jobs,
            &screen,
        );

        // A script runs first, and its last step gets time to show.
        let script_done = self.script.is_empty()
            && !self.listing_library
            && !self.folders.scanning()
            && Instant::now() >= self.script_due;
        let screenshot_ready = script_done
            && (self.display.is_some()
                || self.gallery.is_empty()
                || self.started.elapsed() >= Duration::from_secs(2));
        let wants_screenshot = self.screenshot_path.is_some()
            && !self.screenshot_taken
            && self.frames_rendered >= 3
            && self.started.elapsed() >= Duration::from_millis(400)
            && screenshot_ready;
        let mut capture = None;

        if let Some(surface_frame) = surface_frame {
            let target_view = surface_frame
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());
            encode_scene(
                gpu,
                self.renderer.as_ref().expect("image renderer"),
                &mut self.textures,
                self.display,
                &self.view,
                self.edit_session.stack(),
                egui_renderer,
                &mut encoder,
                &target_view,
                &paint_jobs,
                &screen,
            );

            if wants_screenshot {
                let width = gpu.config.width;
                let height = gpu.config.height;
                let buffer = copy_to_readback(
                    &gpu.device,
                    &mut encoder,
                    &surface_frame.texture,
                    width,
                    height,
                );
                capture = Some((buffer, width, height));
                self.screenshot_taken = true;
            }

            let mut command_buffers = user_command_buffers;
            command_buffers.push(encoder.finish());
            gpu.queue.submit(command_buffers);
            gpu.queue.present(surface_frame);

            if !self.reported_first_frame {
                self.reported_first_frame = true;
                tracing::info!(
                    width = gpu.config.width,
                    height = gpu.config.height,
                    format = ?gpu.format,
                    "first frame presented"
                );
            }
        } else if wants_screenshot {
            // The window is occluded (or headless). Render the exact same scene
            // into an offscreen texture and read that back instead.
            let width = gpu.config.width;
            let height = gpu.config.height;
            let target = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("pica-offscreen-frame"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: gpu.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
            encode_scene(
                gpu,
                self.renderer.as_ref().expect("image renderer"),
                &mut self.textures,
                self.display,
                &self.view,
                self.edit_session.stack(),
                egui_renderer,
                &mut encoder,
                &target_view,
                &paint_jobs,
                &screen,
            );
            let buffer = copy_to_readback(&gpu.device, &mut encoder, &target, width, height);
            let mut command_buffers = user_command_buffers;
            command_buffers.push(encoder.finish());
            gpu.queue.submit(command_buffers);
            capture = Some((buffer, width, height));
            self.screenshot_taken = true;
        } else {
            // Keep egui's buffer uploads consistent even though nothing is
            // presented while the window is occluded.
            let mut command_buffers = user_command_buffers;
            command_buffers.push(encoder.finish());
            gpu.queue.submit(command_buffers);
        }

        if let Some((buffer, width, height)) = capture {
            if let Some(path) = self.screenshot_path.clone() {
                let row_bytes = (width * 4).div_ceil(256) * 256;
                if let Err(error) = save_screenshot(
                    &gpu.device,
                    &buffer,
                    width,
                    height,
                    row_bytes,
                    gpu.format,
                    &path,
                ) {
                    tracing::error!(%error, "could not save screenshot");
                } else {
                    tracing::info!(path = %path.display(), "screenshot saved");
                }
            }
        }

        for id in &finished_textures {
            egui_renderer.free_texture(id);
        }

        self.egui_state
            .as_mut()
            .expect("egui state initialised")
            .handle_platform_output(&window, full_output.platform_output);

        if self.egui_ctx.has_requested_repaint() || self.frames_rendered < 3 {
            window.request_redraw();
        }
    }

    // ------------------------------------------------------------------
    // UI
    // ------------------------------------------------------------------

    fn draw_ui(&mut self, ctx: &egui::Context) {
        let screen = ctx.viewport_rect();
        let mut edited = false;
        let mut rotated = 0;
        let mut export = false;
        let mut open = None;
        let mut action = None;
        let is_file = self
            .gallery
            .current()
            .is_some_and(|photo| photo.file().is_some());
        let mut help = false;
        let empty = self.gallery.is_empty();
        let has_library = self.registry.library().is_some();
        let opening = self
            .folders
            .opening()
            .map(|request| format!("Opening {}…", request.name()));
        let held = empty || ctx.is_pointer_over_egui() || ctx.egui_is_using_pointer();
        let show_chrome = self.chrome.visible(Instant::now(), held);
        self.chrome_drawn = show_chrome;
        let failed = self
            .gallery
            .current_id()
            .is_some_and(|id| self.failures.reason(id).is_some());

        let title = self
            .gallery
            .current_name()
            .unwrap_or_else(|| "No photo".to_string());

        if show_chrome {
            egui::Area::new(area_id("pica-titlebar"))
                .fade_in(false)
                .fixed_pos(Pos2::ZERO)
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(PANEL_BG)
                        .inner_margin(Margin::symmetric(14, 8))
                        .show(ui, |ui| {
                            // Full width, less the frame's side margins.
                            ui.set_min_width((screen.width() - 28.0).max(200.0));
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("PICA").strong().size(15.0).color(ACCENT));
                                ui.add_space(8.0);
                                ui.label(RichText::new(&title).size(13.0));
                                ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.add(bar_button("Close")).clicked() {
                                        self.quit = true;
                                    }
                                    help = ui
                                        .add(bar_button("?"))
                                        .on_hover_text("Keyboard shortcuts")
                                        .clicked();
                                    if !empty {
                                        ui.separator();
                                        ui.label(bar_text(format!(
                                            "{}/{}",
                                            self.gallery.index() + 1,
                                            self.gallery.len()
                                        )));
                                    }
                                    if let Some(zoom) = self.zoom_percent() {
                                        ui.separator();
                                        ui.label(bar_text(format!("{zoom:.0}%")));
                                    }
                                    if self.debug {
                                        self.debug_readout(ui);
                                    }
                                });
                            });
                        });
                });
        }

        if self.gallery.is_empty() {
            egui::Area::new(area_id("pica-empty"))
                .fade_in(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("Pica").size(46.0).strong().color(ACCENT));
                        ui.add_space(10.0);
                        if let Some(opening) = &opening {
                            ui.label(RichText::new(opening).size(14.0).color(MUTED));
                            ui.add_space(10.0);
                        } else if let Some(notice) = &self.empty_notice {
                            ui.set_max_width((screen.width() - 80.0).min(560.0));
                            ui.label(
                                RichText::new(notice)
                                    .size(14.0)
                                    .color(Color32::from_rgb(255, 128, 118)),
                            );
                            ui.add_space(10.0);
                        }
                        ui.horizontal(|ui| {
                            // Centred by hand: a horizontal row starts at the left.
                            let row = if has_library { 343.0 } else { 205.0 };
                            ui.add_space((ui.available_width() - row).max(0.0) / 2.0);
                            if ui.button("Open folder…").clicked() {
                                open = Some(Command::OpenFolder);
                            }
                            if ui.button("Open photo…").clicked() {
                                open = Some(Command::OpenPhoto);
                            }
                            if has_library && ui.button("Open Apple Photos").clicked() {
                                open = Some(Command::OpenLibrary);
                            }
                        });
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("or drop a folder or photo here")
                                .size(13.0)
                                .color(MUTED),
                        );
                    });
                });
        } else if let Some(reason) = self
            .gallery
            .current_id()
            .and_then(|id| self.failures.reason(id))
        {
            egui::Area::new(area_id("pica-failure"))
                .fade_in(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(PANEL_BG)
                        .corner_radius(8.0)
                        .inner_margin(Margin::symmetric(18, 14))
                        .show(ui, |ui| {
                            ui.set_max_width((screen.width() - 80.0).min(520.0));
                            ui.vertical_centered(|ui| {
                                ui.label(RichText::new("This photo can’t be shown").size(17.0));
                                ui.add_space(6.0);
                                ui.label(RichText::new(&title).size(13.0));
                                ui.add_space(4.0);
                                ui.label(RichText::new(reason).size(12.0).color(MUTED));
                            });
                        });
                });
        } else if self.display.is_none() {
            egui::Area::new(area_id("pica-loading"))
                .fade_in(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(RichText::new("Loading…").size(16.0).color(MUTED));
                });
        }

        // Exposure / contrast / rotation controls.
        // The shortcut list covers the same ground in a small window.
        let show_adjust = show_chrome && !empty && !failed && !self.chrome.help;
        let before = self.edit_session.stack().clone();
        let (mut drag_began, mut dragging) = (false, false);
        if show_adjust {
            egui::Area::new(area_id("pica-adjust"))
                .fade_in(false)
                .anchor(Align2::RIGHT_BOTTOM, egui::vec2(-14.0, -14.0))
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(PANEL_BG)
                        .corner_radius(8.0)
                        .inner_margin(Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.set_width(250.0);
                            ui.spacing_mut().slider_width = 130.0;
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Exposure").size(12.0));
                                let slider = ui.add(
                                    egui::Slider::new(
                                        &mut self.edit_session.stack_mut().exposure_ev,
                                        -4.0..=4.0,
                                    )
                                    .fixed_decimals(2),
                                );
                                edited |= slider.changed();
                                drag_began |= slider.drag_started();
                                dragging |= slider.dragged();
                                if ui.small_button("0").on_hover_text("Reset").clicked() {
                                    self.edit_session.stack_mut().exposure_ev = 0.0;
                                    edited = true;
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Contrast").size(12.0));
                                let slider = ui.add(
                                    egui::Slider::new(
                                        &mut self.edit_session.stack_mut().contrast,
                                        0.2..=3.0,
                                    )
                                    .fixed_decimals(2),
                                );
                                edited |= slider.changed();
                                drag_began |= slider.drag_started();
                                dragging |= slider.dragged();
                                if ui.small_button("0").on_hover_text("Reset").clicked() {
                                    self.edit_session.stack_mut().contrast = 1.0;
                                    edited = true;
                                }
                            });
                            ui.horizontal(|ui| {
                                if ui.button("Rot L").on_hover_text("Rotate left").clicked() {
                                    rotated -= 1;
                                }
                                if ui.button("Rot R").on_hover_text("Rotate right").clicked() {
                                    rotated += 1;
                                }
                                if ui.button("Reset all").clicked() {
                                    *self.edit_session.stack_mut() = EditStack::default();
                                    edited = true;
                                }
                                export = ui
                                    .button("Export")
                                    .on_hover_text("Save an edited copy (Cmd/Ctrl+E)")
                                    .clicked();
                            });
                            ui.horizontal(|ui| {
                                if ui.button("Undo").clicked() {
                                    action = Some(Command::Undo);
                                }
                                if ui.button("Redo").clicked() {
                                    action = Some(Command::Redo);
                                }
                                if is_file {
                                    if ui.button("Show file").clicked() {
                                        action = Some(Command::Reveal);
                                    }
                                    if ui
                                        .button("Trash")
                                        .on_hover_text("Move to the Trash")
                                        .clicked()
                                    {
                                        action = Some(Command::Trash);
                                    }
                                }
                            });
                        });
                });
        }
        // One undo step per drag, click or typed value, and none for a drag
        // that changes nothing.
        if drag_began {
            self.drag_from = Some(before.clone());
        }
        if edited {
            if let Some(from) = self.drag_from.take() {
                self.edit_session.remember(from);
            } else if !dragging {
                self.edit_session.remember(before);
            }
        }

        if self.chrome.help {
            egui::Area::new(area_id("pica-help"))
                .fade_in(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(PANEL_BG)
                        .corner_radius(8.0)
                        .inner_margin(Margin::symmetric(22, 18))
                        .show(ui, |ui| {
                            // A small window scrolls the list.
                            egui::ScrollArea::vertical()
                                .max_height((screen.height() - 90.0).max(80.0))
                                .show(ui, |ui| {
                                    egui::Grid::new("pica-shortcuts")
                                        .spacing(Vec2::new(24.0, 6.0))
                                        .show(ui, |ui| {
                                            for (keys, action) in shortcuts(has_library) {
                                                ui.label(
                                                    RichText::new(keys).size(12.0).color(ACCENT),
                                                );
                                                ui.label(RichText::new(action).size(12.0));
                                                ui.end_row();
                                            }
                                        });
                                });
                        });
                });
        }

        if let Some(status) = &self.status {
            let color = if status.error {
                Color32::from_rgb(255, 128, 118)
            } else {
                Color32::from_rgb(210, 210, 220)
            };
            // An area keeps its last width, so each message gets its own.
            egui::Area::new(area_id("pica-status").with(&status.text))
                .fade_in(false)
                .anchor(Align2::CENTER_TOP, egui::vec2(0.0, 52.0))
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(Color32::from_rgba_premultiplied(30, 18, 18, 240))
                        .corner_radius(8.0)
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.label(RichText::new(&status.text).size(12.0).color(color));
                        });
                });
        }

        if edited {
            self.mark_edited();
        }
        if rotated != 0 {
            self.rotate(rotated);
        }
        if export {
            self.start_export();
        }
        if let Some(command) = action {
            self.run(command);
        }
        if let Some(command) = open {
            self.run(command);
        }
        if help {
            self.run(Command::ToggleHelp);
        }
    }

    /// Figures for whoever is working on Pica.
    fn debug_readout(&self, ui: &mut egui::Ui) {
        if let Some(ms) = self.last_decode_ms {
            ui.separator();
            ui.label(bar_text(format!("{ms:.0} ms")));
        }
        ui.separator();
        ui.label(bar_text(self.level_label()))
            .on_hover_text(format!(
                "CPU cache: {:.0} MB / {:.0} MB\nGPU cache: {} textures, {:.0} MB\nImage: {}×{}",
                self.frames.total_bytes() as f64 / (1024.0 * 1024.0),
                self.frames.max_bytes() as f64 / (1024.0 * 1024.0),
                self.textures.len(),
                self.textures.bytes() as f64 / (1024.0 * 1024.0),
                self.display.map(|d| d.width).unwrap_or(0),
                self.display.map(|d| d.height).unwrap_or(0),
            ));
    }

    fn run(&mut self, command: Command) {
        if matches!(
            command,
            Command::RotateRight
                | Command::RotateLeft
                | Command::ExposureUp
                | Command::ExposureDown
                | Command::ContrastUp
                | Command::ContrastDown
                | Command::ResetEdits
                | Command::Undo
                | Command::Redo
        ) {
            // Show the values being changed.
            self.chrome.poke(Instant::now());
        }
        match command {
            Command::Previous => self.go_relative(-1),
            Command::Next => self.go_relative(1),
            Command::First => {
                if self.gallery.first() {
                    self.after_navigation();
                }
            }
            Command::Last => {
                if self.gallery.last() {
                    self.after_navigation();
                }
            }
            Command::Fit => {
                self.view.reset();
                self.request_redraw();
            }
            Command::ActualPixels => {
                if let Some(dims) = self.display_dimensions() {
                    self.view.zoom_actual_pixels(self.viewport(), dims);
                    self.maybe_request_full_res();
                    self.request_redraw();
                }
            }
            Command::ZoomIn => {
                if let Some(dims) = self.display_dimensions() {
                    self.view.zoom_center(self.viewport(), dims, 1.25);
                    self.maybe_request_full_res();
                    self.request_redraw();
                }
            }
            Command::ZoomOut => {
                if let Some(dims) = self.display_dimensions() {
                    self.view.zoom_center(self.viewport(), dims, 0.8);
                    self.request_redraw();
                }
            }
            Command::Undo => self.travel_history(EditSession::undo),
            Command::Redo => self.travel_history(EditSession::redo),
            Command::RotateRight => self.rotate(1),
            Command::RotateLeft => self.rotate(-1),
            Command::ExposureUp => self.adjust(|edits| {
                edits.exposure_ev = (edits.exposure_ev + 0.1).clamp(-4.0, 4.0);
            }),
            Command::ExposureDown => self.adjust(|edits| {
                edits.exposure_ev = (edits.exposure_ev - 0.1).clamp(-4.0, 4.0);
            }),
            Command::ContrastUp => self.adjust(|edits| {
                edits.contrast = (edits.contrast + 0.05).clamp(0.2, 3.0);
            }),
            Command::ContrastDown => self.adjust(|edits| {
                edits.contrast = (edits.contrast - 0.05).clamp(0.2, 3.0);
            }),
            Command::ResetEdits => self.adjust(|edits| *edits = EditStack::default()),
            Command::Export => self.start_export(),
            Command::Trash => self.trash_current(),
            Command::Reveal => self.reveal_current(),
            Command::OpenFolder => self.choose(Choice::Folder),
            Command::OpenPhoto => self.choose(Choice::Photo),
            Command::OpenLibrary => self.open_library(),
            Command::ToggleFullscreen => self.set_fullscreen(!self.fullscreen),
            Command::Minimize => {
                if let Some(window) = &self.window {
                    window.set_minimized(true);
                }
            }
            Command::ToggleHelp => {
                self.chrome.help = !self.chrome.help;
                self.request_redraw();
            }
            // One step back at a time.
            Command::Escape if self.chrome.help => {
                self.chrome.help = false;
                self.request_redraw();
            }
            Command::Escape if self.fullscreen => self.set_fullscreen(false),
            Command::Escape | Command::Quit => self.quit = true,
            Command::FillGraphics => {
                let _ = self
                    .proxy
                    .send_event(UserEvent::GraphicsFull(self.graphics_generation));
            }
            Command::LoseGraphics => {
                if let Some(gpu) = &self.gpu {
                    gpu.device.destroy();
                }
                self.request_redraw();
            }
        }
    }

    /// Shows the system dialog without blocking the event loop; the answer
    /// arrives as [`UserEvent::Chosen`].
    fn choose(&mut self, choice: Choice) {
        let Some(window) = &self.window else {
            return;
        };
        if self.dialog_open {
            return;
        }
        let dialog = rfd::AsyncFileDialog::new().set_parent(window.as_ref());
        // The dialog must be created on this thread; only the wait moves away.
        let chosen: Pin<Box<dyn Future<Output = Option<rfd::FileHandle>> + Send>> = match choice {
            Choice::Folder => Box::pin(dialog.pick_folder()),
            Choice::Photo => Box::pin(
                dialog
                    .add_filter("Photos", &self.registry.supported_extensions())
                    .pick_file(),
            ),
        };
        let proxy = self.proxy.clone();
        let waiting = thread::Builder::new()
            .name("pica-dialog".into())
            .spawn(move || {
                let path = pollster::block_on(chosen).map(|file| file.path().to_path_buf());
                let _ = proxy.send_event(UserEvent::Chosen(path));
            });
        match waiting {
            Ok(_) => self.dialog_open = true,
            Err(error) => self.show_error(format!("Could not open the dialog: {error}")),
        }
    }

    /// Applies an edit to the open photo.
    fn adjust(&mut self, change: impl FnOnce(&mut EditStack)) {
        if self.gallery.is_empty() {
            return;
        }
        let before = self.edit_session.stack().clone();
        change(self.edit_session.stack_mut());
        // A held key is one step, however far it goes.
        if !self.key_repeating {
            self.edit_session.remember(before);
        }
        self.mark_edited();
    }

    fn travel_history(&mut self, travel: fn(&mut EditSession) -> bool) {
        let rotation = self.edit_session.stack().normalized_rotation();
        if !travel(&mut self.edit_session) {
            return;
        }
        if self.edit_session.stack().normalized_rotation() != rotation {
            self.view.reset();
        }
        self.mark_edited();
    }

    fn rotate(&mut self, quarters: i32) {
        self.view.reset();
        self.adjust(|edits| {
            edits.rotation_quarters = (edits.rotation_quarters + quarters).rem_euclid(4);
        });
    }

    /// Shows a resize cursor while the pointer is on a frameless edge.
    fn track_edge(&mut self, window: &Window, position: Pos2) {
        // macOS resizes at the edges by itself, so a press there stays ours.
        if cfg!(target_os = "macos") {
            return;
        }
        let size = window.inner_size();
        let margin = edges::MARGIN * window.scale_factor() as f32;
        let edge = (!self.fullscreen && !window.is_maximized())
            .then(|| {
                let size = (size.width as f32, size.height as f32);
                edges::at((position.x, position.y), size, margin)
            })
            .flatten();
        if edge != self.edge {
            window.set_cursor(edge.map_or(CursorIcon::Default, edges::cursor));
        }
        self.edge = edge;
    }

    /// A press on the title strip may begin a drag of the window; a second one
    /// soon after maximises or restores it.
    fn press_title_strip(&mut self, window: &Window, position: Pos2) {
        let now = Instant::now();
        let double = self
            .title_click
            .is_some_and(|before| now.duration_since(before) < DOUBLE_CLICK);
        if double {
            self.title_click = None;
            window.set_maximized(!window.is_maximized());
            return;
        }
        self.title_click = Some(now);
        // macOS wants the press itself. Elsewhere a system drag takes the
        // pointer, and with it the second click, so wait for movement.
        if cfg!(target_os = "macos") {
            let _ = window.drag_window();
        } else {
            self.title_press = Some(position);
        }
    }

    fn set_fullscreen(&mut self, fullscreen: bool) {
        self.fullscreen = fullscreen;
        if let Some(window) = &self.window {
            window.set_fullscreen(fullscreen.then_some(Fullscreen::Borderless(None)));
        }
    }
}

#[allow(deprecated)]
fn area_id(name: &str) -> Id {
    Id::new(name)
}

fn configure_egui(ctx: &egui::Context) {
    ctx.all_styles_mut(|style| {
        style.visuals = egui::Visuals::dark();
        style.visuals.override_text_color = Some(Color32::from_rgb(225, 225, 230));
        style.visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(24, 24, 30);
        style.visuals.widgets.inactive.bg_fill = Color32::from_rgb(38, 38, 46);
        style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(52, 52, 62);
        style.visuals.widgets.active.bg_fill = ACCENT;
        style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    });
}

impl ApplicationHandler<UserEvent> for PicaApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attributes = Window::default_attributes()
            .with_title("Pica")
            .with_decorations(false)
            .with_resizable(true)
            .with_theme(Some(winit::window::Theme::Dark))
            .with_inner_size(DEFAULT_WINDOW)
            .with_min_inner_size(LogicalSize::new(480.0, 320.0));

        // If no monitor is reported, assume a dense one: asking for too many
        // pixels costs less than decoding twice.
        let scale_factor = event_loop
            .primary_monitor()
            .map_or(2.0, |monitor| monitor.scale_factor());
        self.start_decoding(scale_factor);

        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                self.start_failure =
                    Some(anyhow::Error::new(error).context("could not create the window"));
                event_loop.exit();
                return;
            }
        };

        if let Err(error) = self.init_gpu(window) {
            self.start_failure = Some(error.context("could not set up graphics"));
            event_loop.exit();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::GraphicsLost(generation) => {
                if generation == self.graphics_generation && !self.quit {
                    self.rebuild_graphics(event_loop, 0);
                }
            }
            UserEvent::GraphicsFull(generation) => {
                if generation == self.graphics_generation {
                    self.free_graphics_memory();
                }
            }
            UserEvent::GraphicsError(message) => {
                self.show_error(format!("Graphics problem: {message}"));
            }
            UserEvent::Chosen(path) => {
                self.dialog_open = false;
                if let Some(path) = path {
                    self.set_gallery(&path);
                }
            }
            UserEvent::Open(path) => {
                tracing::info!("asked to open a file");
                self.set_gallery(&path);
            }
            UserEvent::DecodeReady => self.drain_decode_results(),
            UserEvent::LibraryListed(items) => self.show_library(items),
            UserEvent::Scanned { id, result } => self.scanned(id, result),
            UserEvent::FolderChanged(id) => {
                if self.folders.changed(id) {
                    self.rescan_at = Some(Instant::now() + FOLDER_SETTLE);
                }
            }
            UserEvent::SaveFailed => self.report_save_failures(),
            UserEvent::ExportFinished => self.report_exports(),
        }
        self.request_redraw();
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        let Some(window) = self.window.clone() else {
            return;
        };

        let mut consumed = false;
        if let Some(state) = self.egui_state.as_mut() {
            let response = state.on_window_event(&window, &event);
            consumed = response.consumed;
            // egui asks for a repaint in answer to a redraw too; honouring
            // that would draw continuously.
            if response.repaint && !matches!(event, WindowEvent::RedrawRequested) {
                window.request_redraw();
            }
        }

        match event {
            WindowEvent::CloseRequested => {
                self.quit = true;
            }
            WindowEvent::Resized(size) => {
                if let Some(gpu) = self.gpu.as_mut() {
                    gpu.resize(size.width, size.height);
                }
                if let Some(dims) = self.display_dimensions() {
                    self.view.clamp_pan(self.viewport(), dims);
                }
                // Upgrade from a cached larger copy immediately; re-plan the
                // decode targets after the resize settles.
                self.ensure_display();
                self.resize_settle_at = Some(Instant::now() + RESIZE_SETTLE);
                window.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                self.ensure_display();
                self.resize_settle_at = Some(Instant::now() + RESIZE_SETTLE);
                window.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                self.draw();
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = Some(Pos2::new(position.x as f32, position.y as f32));
                self.chrome.poke(Instant::now());
                self.track_edge(&window, Pos2::new(position.x as f32, position.y as f32));
                let moved = DRAG_THRESHOLD * window.scale_factor() as f32;
                if self.title_press.is_some_and(|from| {
                    (Pos2::new(position.x as f32, position.y as f32) - from).length() > moved
                }) {
                    self.title_press = None;
                    self.title_click = None;
                    let _ = window.drag_window();
                }
                if !self.chrome_drawn {
                    window.request_redraw();
                }
                if self.view.is_dragging() {
                    let position = Pos2::new(position.x as f32, position.y as f32);
                    let delta = self.view.drag_to(position);
                    if let Some(dims) = self.display_dimensions() {
                        self.view.pan_by(self.viewport(), dims, delta);
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if button != MouseButton::Left {
                    return;
                }
                match state {
                    ElementState::Pressed => {
                        let Some(position) = self.cursor else {
                            return;
                        };
                        let scale = window.scale_factor() as f32;
                        let top_bar = 46.0 * scale;
                        let width = window.inner_size().width as f32;
                        let over_close_button = self.chrome_drawn
                            && position.x > width - 150.0 * scale
                            && position.y < top_bar;

                        if let Some(edge) = self.edge {
                            let _ = window.drag_resize_window(edge);
                        } else if position.y < top_bar && !over_close_button {
                            self.press_title_strip(&window, position);
                        } else if !consumed {
                            let now = Instant::now();
                            let double_click = self.last_click.is_some_and(|(when, where_)| {
                                now.duration_since(when) < DOUBLE_CLICK
                                    && (where_ - position).length() < 8.0 * scale
                            });
                            self.last_click = Some((now, position));

                            if double_click {
                                self.view.end_drag();
                                if let Some(dims) = self.display_dimensions() {
                                    if self.view.is_zoomed() {
                                        self.view.reset();
                                    } else {
                                        self.view.zoom_at(self.viewport(), dims, position, 2.5);
                                        self.maybe_request_full_res();
                                    }
                                    window.request_redraw();
                                }
                            } else if !consumed {
                                self.view.begin_drag(position);
                            }
                        }
                    }
                    ElementState::Released => {
                        self.title_press = None;
                        self.view.end_drag();
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if consumed {
                    return;
                }
                let Some(dims) = self.display_dimensions() else {
                    return;
                };
                let cursor = self.cursor.unwrap_or_else(|| self.viewport().center());
                let viewport = self.viewport();
                let changed = match delta {
                    MouseScrollDelta::LineDelta(_, y) => {
                        let changed = self.view.zoom_at(viewport, dims, cursor, (y * 0.16).exp());
                        if changed {
                            self.maybe_request_full_res();
                        }
                        changed
                    }
                    MouseScrollDelta::PixelDelta(position) => {
                        self.view.pan_by(
                            viewport,
                            dims,
                            Vec2::new(-position.x as f32, -position.y as f32),
                        );
                        true
                    }
                };
                if changed {
                    window.request_redraw();
                }
            }
            WindowEvent::PinchGesture { delta, .. } => {
                if consumed {
                    return;
                }
                if let Some(dims) = self.display_dimensions() {
                    let cursor = self.cursor.unwrap_or_else(|| self.viewport().center());
                    let factor = (1.0 + delta as f32).clamp(0.5, 2.0);
                    if self.view.zoom_at(self.viewport(), dims, cursor, factor) {
                        self.maybe_request_full_res();
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed {
                    if let Some(command) = command_for(&event.logical_key, self.modifiers) {
                        if !event.repeat || command.repeats() {
                            self.key_repeating = event.repeat;
                            self.run(command);
                            self.key_repeating = false;
                        }
                    }
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            // A dropped selection arrives file by file; the first is shown,
            // in its folder.
            WindowEvent::DroppedFile(path) => {
                let now = Instant::now();
                let another = self
                    .dropped
                    .replace(now)
                    .is_some_and(|before| now.duration_since(before) < SAME_DROP);
                if !another {
                    self.set_gallery(&path);
                }
            }
            WindowEvent::Focused(false) => {
                self.persist_edits_now();
            }
            // Some volumes report no changes; look when the user returns.
            WindowEvent::Focused(true) => self.rescan(),
            _ => {}
        }

        if self.quit {
            self.persist_edits_now();
            event_loop.exit();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(deadline) = self.smoke_deadline {
            if Instant::now() >= deadline {
                tracing::info!("smoke-test window lifetime elapsed; exiting");
                self.quit = true;
            }
        }
        if self.quit {
            self.persist_edits_now();
            event_loop.exit();
            return;
        }

        let now = Instant::now();
        // The earliest moment anything below needs attention again.
        let mut wake: Option<Instant> = None;
        let mut wake_at = |at: Instant| wake = Some(wake.map_or(at, |wake| wake.min(at)));

        if !self.script.is_empty() {
            if self.folders.scanning() && self.gallery.is_empty() || self.listing_library {
                // A script acts on what has finished opening.
                self.script_due = now + SMOKE_STEP;
            } else if now >= self.script_due {
                if let Some(command) = self.script.pop_front() {
                    tracing::info!(?command, "smoke command");
                    self.script_due = now + SMOKE_STEP;
                    self.run(command);
                    self.request_redraw();
                }
            }
            wake_at(self.script_due);
        }

        if let Some(deadline) = self.edit_session.deadline() {
            if now >= deadline {
                self.edit_session.flush_due(now, false);
            } else {
                wake_at(deadline);
            }
        }

        if let Some((deadline, failures)) = self.graphics_retry {
            if now >= deadline {
                self.graphics_retry = None;
                self.rebuild_graphics(event_loop, failures);
            } else {
                wake_at(deadline);
            }
        }

        if let Some(deadline) = self.rescan_at {
            if now >= deadline {
                self.rescan_at = None;
                self.rescan();
            } else {
                wake_at(deadline);
            }
        }

        if let Some(deadline) = self.resize_settle_at {
            if now >= deadline {
                self.resize_settle_at = None;
                self.ensure_display();
                self.request_prefetch();
                self.request_redraw();
            } else {
                wake_at(deadline);
            }
        }

        if let Some(deadline) = self.retry_render_at {
            if now >= deadline {
                self.retry_render_at = None;
                self.request_redraw();
            } else {
                wake_at(deadline);
            }
        }

        if let Some(deadline) = self.ui_repaint_at {
            if now >= deadline {
                self.ui_repaint_at = None;
                self.request_redraw();
            } else {
                wake_at(deadline);
            }
        }

        if let Some(status) = &self.status {
            let expires = status.created + STATUS_TTL;
            if now >= expires {
                self.status = None;
                self.request_redraw();
            } else {
                wake_at(expires);
            }
        }

        if let Some(hide) = self.chrome.hides_at(now) {
            wake_at(hide);
        } else if self.chrome_drawn && !self.chrome.visible(now, self.gallery.is_empty()) {
            // Controls held by the pointer stay; `draw_ui` decides.
            if !self.egui_ctx.is_pointer_over_egui() && !self.egui_ctx.egui_is_using_pointer() {
                self.request_redraw();
            }
        }

        if self.screenshot_path.is_some() && !self.screenshot_taken {
            // Nothing else may ask for the frame that gets captured.
            self.request_redraw();
            wake_at(now + Duration::from_millis(100));
        }

        if let Some(deadline) = self.smoke_deadline {
            wake_at(deadline);
        }

        if self.egui_ctx.has_requested_repaint() {
            self.request_redraw();
        }

        event_loop.set_control_flow(wake.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        // An export cut off half way would leave an empty file behind.
        self.exports.wait();
        self.edit_session.shutdown();
        if let Some(decode) = self.decode.as_mut() {
            decode.shutdown();
        }
    }
}

fn bar_text(text: impl Into<String>) -> RichText {
    RichText::new(text).size(11.0).color(MUTED)
}

fn bar_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).size(12.0)).frame(false)
}

/// A `.photoslibrary` package, which only the system library can show.
fn is_system_library(path: &Path) -> bool {
    cfg!(target_os = "macos")
        && path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("photoslibrary"))
}

/// The shortcut sheet, in the words of this platform.
fn shortcuts(has_library: bool) -> Vec<(String, &'static str)> {
    let command = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };
    let trash = if cfg!(target_os = "macos") {
        "Cmd+Delete"
    } else {
        "Delete"
    };
    let fullscreen = if cfg!(target_os = "macos") {
        "Ctrl+Cmd+F"
    } else {
        "F11"
    };
    let mut list = vec![
        ("Left Right".to_string(), "previous, next photo"),
        ("Home End".to_string(), "first, last photo"),
        ("scroll, pinch, + −".to_string(), "zoom"),
        ("drag".to_string(), "pan"),
        ("F  1".to_string(), "fit to window, actual pixels"),
        ("R  Shift+R".to_string(), "rotate right, left"),
        ("[ ]  , .".to_string(), "exposure, contrast"),
        ("0".to_string(), "reset adjustments"),
        (format!("{command}+Z"), "undo (with Shift: redo)"),
        (
            format!("{command}+O"),
            "open a folder (with Shift: a photo)",
        ),
        (format!("{command}+E"), "export an edited copy"),
        (format!("{command}+R"), "show the file"),
        (trash.to_string(), "move to the Trash"),
        (fullscreen.to_string(), "full screen"),
        ("?".to_string(), "show or hide this list"),
        ("Esc".to_string(), "close, leave full screen, quit"),
    ];
    if has_library {
        list.insert(10, (format!("{command}+L"), "open Apple Photos"));
    }
    list
}

/// Commands listed in `PICA_SMOKE_COMMANDS`, separated by commas.
fn smoke_script() -> VecDeque<Command> {
    let Ok(script) = std::env::var("PICA_SMOKE_COMMANDS") else {
        return VecDeque::new();
    };
    script
        .split(',')
        .filter(|name| !name.trim().is_empty())
        .filter_map(|name| {
            let command = Command::named(name);
            if command.is_none() {
                tracing::warn!(name, "unknown smoke command");
            }
            command
        })
        .collect()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn copy_of(level: DecodeLevel, frame: &DecodedFrame) -> CachedCopy {
    CachedCopy {
        level,
        long_edge: frame.width.max(frame.height),
        source: frame.logical_dimensions(),
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_scene(
    gpu: &Gpu,
    renderer: &ImageRenderer,
    textures: &mut TextureCache,
    display: Option<DisplayState>,
    view: &ViewState,
    edits: &EditStack,
    egui_renderer: &mut EguiRenderer,
    encoder: &mut wgpu::CommandEncoder,
    target_view: &wgpu::TextureView,
    paint_jobs: &[egui::ClippedPrimitive],
    screen: &ScreenDescriptor,
) {
    let viewport = Rect::from_min_size(
        Pos2::ZERO,
        Vec2::new(gpu.config.width as f32, gpu.config.height as f32),
    );
    let mut drew_image = false;
    if let Some(display) = display {
        if let Some(texture) = textures.get(&display.file_id) {
            let dims = view::display_dimensions_size(display.width, display.height, edits);
            let rect = view.image_rect(viewport, dims);
            renderer.render(
                &gpu.queue,
                encoder,
                target_view,
                texture,
                (gpu.config.width as f32, gpu.config.height as f32),
                [rect.min.x, rect.min.y, rect.width(), rect.height()],
                edits.crop,
                edits.normalized_rotation(),
                edits.exposure_ev,
                edits.contrast,
            );
            drew_image = true;
        }
    }
    if !drew_image {
        renderer.clear(encoder, target_view);
    }

    let attachments = [Some(wgpu::RenderPassColorAttachment {
        view: target_view,
        depth_slice: None,
        resolve_target: None,
        ops: wgpu::Operations {
            load: wgpu::LoadOp::Load,
            store: wgpu::StoreOp::Store,
        },
    })];
    let mut pass = encoder
        .begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pica-egui-pass"),
            color_attachments: &attachments,
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
        .forget_lifetime();
    egui_renderer.render(&mut pass, paint_jobs, screen);
}

fn copy_to_readback(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
) -> wgpu::Buffer {
    let row_bytes = (width * 4).div_ceil(256) * 256;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("pica-screenshot"),
        size: u64::from(row_bytes) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row_bytes),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    buffer
}

fn save_screenshot(
    device: &wgpu::Device,
    buffer: &wgpu::Buffer,
    width: u32,
    height: u32,
    row_bytes: u32,
    format: wgpu::TextureFormat,
    path: &Path,
) -> Result<()> {
    use anyhow::{bail, Context};

    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|error| anyhow::anyhow!("device poll failed: {error}"))?;
    rx.recv()
        .context("screenshot channel closed")?
        .context("screenshot buffer mapping failed")?;

    let mapped = slice
        .get_mapped_range()
        .map_err(|error| anyhow::anyhow!("screenshot mapping failed: {error}"))?;
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    let swap_red_blue =
        format == wgpu::TextureFormat::Bgra8Unorm || format == wgpu::TextureFormat::Bgra8UnormSrgb;
    for row in 0..height {
        let start = (row * row_bytes) as usize;
        let end = start + (width * 4) as usize;
        for px in mapped[start..end].as_chunks::<4>().0 {
            if swap_red_blue {
                rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
            } else {
                rgba.extend_from_slice(px);
            }
        }
    }
    drop(mapped);
    buffer.unmap();

    if !matches!(
        format,
        wgpu::TextureFormat::Bgra8Unorm
            | wgpu::TextureFormat::Bgra8UnormSrgb
            | wgpu::TextureFormat::Rgba8Unorm
            | wgpu::TextureFormat::Rgba8UnormSrgb
    ) {
        bail!("screenshot format {format:?} is not supported");
    }

    let image = image::RgbaImage::from_raw(width, height, rgba)
        .context("screenshot dimensions do not match data")?;
    image
        .save_with_format(path, image::ImageFormat::Png)
        .with_context(|| format!("could not write {}", path.display()))?;
    Ok(())
}

impl Drop for PicaApp {
    fn drop(&mut self) {
        self.edit_session.shutdown();
        if let Some(decode) = self.decode.as_mut() {
            decode.shutdown();
        }
    }
}
