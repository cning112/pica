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
mod exports;
mod failures;
mod gallery;
mod gpu;
mod prefetch;
mod scan;
mod selftest;
mod view;

use std::path::PathBuf;

use anyhow::{bail, Result};
use app::{PicaApp, UserEvent};
use winit::event_loop::{ControlFlow, EventLoop};

struct Args {
    path: Option<PathBuf>,
    selftest: Option<PathBuf>,
    out: PathBuf,
}

impl Args {
    fn parse() -> Result<Self> {
        let mut path = None;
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
                other if other.starts_with("--") => {
                    bail!("unknown option {other}; try --help");
                }
                _ => {
                    if path.is_some() {
                        bail!("only one path can be opened at a time");
                    }
                    path = Some(PathBuf::from(arg));
                }
            }
        }

        Ok(Self {
            path,
            selftest,
            out,
        })
    }
}

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

fn print_help() {
    println!(
        "Pica — fast, colour-managed photo viewer\n\n\
         USAGE:\n  \
         pica [PATH]\n  \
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
         Cmd/Ctrl+O              open a folder (add Shift: a photo)\n  \
         Cmd/Ctrl+E              export an edited copy\n  \
         Ctrl+Cmd+F or F11       full screen\n  \
         ?                       show shortcuts\n  \
         Esc                     close shortcuts, leave full screen, quit\n\n\
         Drop a folder or an image anywhere on the window to open it.\n"
    );
}

fn main() -> Result<()> {
    let args = Args::parse()?;
    init_tracing();

    if let Some(image) = args.selftest {
        return selftest::run(&image, &args.out);
    }

    let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let mut app = PicaApp::new(proxy, args.path);
    event_loop.run_app(&mut app)?;
    Ok(())
}
