#![forbid(unsafe_code)]

//! Pica — a clean-room, high-speed desktop photo viewer.
//!
//! Usage:
//!   pica [path]                 open an image or the first image in a folder
//!   pica --selftest <image>     render headlessly and write a PNG
//!   pica --selftest <image> --out <file.png>

mod app;
mod chrome;
mod commands;
mod diagnostics;
mod edges;
mod exports;
mod failures;
mod files;
mod folder_library;
mod folders;
mod gallery;
mod gpu;
mod platform;
mod prefetch;
mod scan;
mod selftest;
mod view;
mod watch;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{bail, Result};
use app::{Initial, PicaApp, UserEvent};
use winit::event_loop::{ControlFlow, EventLoop};

struct Args {
    initial: Initial,
    selftest: Option<PathBuf>,
    out: PathBuf,
}

impl Args {
    fn parse() -> Result<Self> {
        let mut initial = Initial::Nothing;
        let mut selftest = None;
        let mut out = std::env::temp_dir().join("pica-selftest.png");

        let mut args = std::env::args_os().skip(1);
        while let Some(arg) = args.next() {
            let text = arg.to_string_lossy().into_owned();
            match text.as_str() {
                "-h" | "--help" => {
                    print_help();
                    std::process::exit(0);
                }
                "-V" | "--version" => {
                    println!("pica {}", env!("CARGO_PKG_VERSION"));
                    std::process::exit(0);
                }
                // Old Finders pass a process serial number.
                other if other.starts_with("-psn_") => {}
                "--selftest" => {
                    let Some(value) = args.next() else {
                        bail!("--selftest needs an image path");
                    };
                    selftest = Some(PathBuf::from(value));
                }
                "--out" => {
                    let Some(value) = args.next() else {
                        bail!("--out needs a path");
                    };
                    out = PathBuf::from(value);
                }
                "--photos" => {
                    if initial != Initial::Nothing {
                        bail!("--photos takes no path");
                    }
                    initial = Initial::Library;
                }
                other if other.starts_with("--") => {
                    bail!("unknown option {other}; try --help");
                }
                _ => {
                    if initial != Initial::Nothing {
                        bail!("only one path can be opened at a time");
                    }
                    initial = Initial::Path(PathBuf::from(arg));
                }
            }
        }

        Ok(Self {
            initial,
            selftest,
            out,
        })
    }
}

fn print_help() {
    println!(
        "Pica — fast, colour-managed photo viewer\n\n\
         USAGE:\n  \
         pica [PATH]\n  \
         pica --photos                 open Apple Photos (macOS, from Pica.app)\n  \
         pica --selftest <IMAGE> [--out <PNG>]\n\n\
         KEYBOARD:\n  \
         ←/→ or Backspace/Space  previous / next photo\n  \
         Home/End                first / last photo\n  \
         scroll / pinch, + / -   zoom\n  \
         drag                    pan\n  \
         F / 1                   fit to window / actual pixels\n  \
         R / Shift+R             rotate right / left\n  \
         [ ] and , .             exposure and contrast\n  \
         0                       reset adjustments\n  \
         Cmd/Ctrl+Z              undo (add Shift: redo)\n  \
         Cmd/Ctrl+O              open a folder (add Shift: a photo)\n  \
         Cmd+L                   open Apple Photos\n  \
         Cmd/Ctrl+E              export an edited copy\n  \
         Cmd/Ctrl+R              show the photo in the file manager\n  \
         Cmd+Delete / Delete     move the photo to the Trash\n  \
         Ctrl+Cmd+F or F11       full screen\n  \
         ?                       show shortcuts\n  \
         Esc                     close shortcuts, leave full screen, quit\n\n\
         Drop a folder or an image anywhere on the window to open it.\n"
    );
}

fn main() -> ExitCode {
    let args = match Args::parse() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("pica: {error:#}");
            return ExitCode::FAILURE;
        }
    };
    let log = diagnostics::init();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        "starting"
    );

    if let Some(image) = args.selftest {
        return match selftest::run(&image, &args.out) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                tracing::error!("self-test failed: {error:#}");
                ExitCode::FAILURE
            }
        };
    }

    match view(args.initial) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report_failure(&format!("{error:#}"), log.as_deref());
            ExitCode::FAILURE
        }
    }
}

fn view(initial: Initial) -> Result<()> {
    let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let opens = proxy.clone();
    let _listening = platform::listen_for_opens(move |path| {
        let _ = opens.send_event(UserEvent::Open(path));
    });
    let mut app = PicaApp::new(proxy, initial);
    event_loop.run_app(&mut app)?;
    match app.take_start_failure() {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Someone who started Pica without a terminal only sees a dialog.
fn report_failure(error: &str, log: Option<&Path>) {
    tracing::error!("Pica cannot continue: {error}");
    // A scripted run has nobody to dismiss it.
    if std::env::var_os("PICA_SMOKE_MS").is_some() {
        return;
    }
    let details = match log {
        Some(log) => format!("{error}\n\nDetails are in {}", log.display()),
        None => error.to_string(),
    };
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title("Pica cannot continue")
        .set_description(details)
        .show();
}
