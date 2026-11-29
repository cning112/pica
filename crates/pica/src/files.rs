//! Removing photos and showing them in the file manager (ADR-0021).

use std::io;
use std::path::Path;
use std::process::Command;
use std::thread;

use pica_core::protect::photo_library_of;
use pica_core::sidecar::sidecar_path;

/// Moves `photo` and its sidecar with `trash`. `Ok` carries a warning if the
/// sidecar stayed behind.
pub fn move_to_trash(
    photo: &Path,
    trash: impl Fn(&Path) -> Result<(), String>,
) -> Result<Option<String>, String> {
    if let Some(library) = photo_library_of(photo) {
        let library = library.file_name().unwrap_or(library.as_os_str());
        return Err(format!(
            "Pica does not remove anything inside {}",
            library.to_string_lossy()
        ));
    }
    let sidecar = sidecar_path(photo);
    trash(photo)?;
    if !sidecar.exists() {
        return Ok(None);
    }
    Ok(trash(&sidecar)
        .err()
        .map(|reason| format!("its saved edits stayed behind: {reason}")))
}

/// Moves one file to the system's trash.
pub fn system_trash(path: &Path) -> Result<(), String> {
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut context = trash::TrashContext::new();
    // The default asks Finder, which needs permission to control it.
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        context.set_delete_method(DeleteMethod::NsFileManager);
    }
    context.delete(path).map_err(|error| error.to_string())
}

/// Shows `photo` selected in the file manager, or at least its folder.
pub fn reveal(photo: &Path) -> io::Result<()> {
    let mut command = reveal_command(std::env::consts::OS, photo);
    let mut child = command.spawn()?;
    // Nothing waits for the answer, but the process must be collected.
    thread::spawn(move || child.wait());
    Ok(())
}

fn reveal_command(os: &str, photo: &Path) -> Command {
    match os {
        "macos" => {
            let mut command = Command::new("/usr/bin/open");
            command.arg("-R").arg(photo);
            command
        }
        "windows" => {
            let mut select = std::ffi::OsString::from("/select,");
            select.push(photo);
            let mut command = Command::new("explorer");
            command.arg(select);
            command
        }
        _ => {
            let mut command = Command::new("xdg-open");
            command.arg(photo.parent().unwrap_or(photo));
            command
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs;
    use std::path::PathBuf;

    fn remove(path: &Path) -> Result<(), String> {
        fs::remove_file(path).map_err(|error| error.to_string())
    }

    #[test]
    fn the_sidecar_goes_with_its_photo() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("a.jpg");
        fs::write(&photo, b"x").unwrap();
        fs::write(sidecar_path(&photo), b"{}").unwrap();
        let moved = RefCell::new(Vec::<PathBuf>::new());

        let warning = move_to_trash(&photo, |path| {
            moved.borrow_mut().push(path.to_path_buf());
            remove(path)
        });

        assert_eq!(warning, Ok(None));
        assert_eq!(*moved.borrow(), [photo.clone(), sidecar_path(&photo)]);
    }

    #[test]
    fn a_photo_that_cannot_move_keeps_its_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("a.jpg");
        fs::write(sidecar_path(&photo), b"{}").unwrap();

        let result = move_to_trash(&photo, remove);

        assert!(result.is_err());
        assert!(sidecar_path(&photo).exists());
    }

    #[test]
    fn nothing_in_a_photo_library_is_removed() {
        let photo = Path::new("/p/Mine.photoslibrary/originals/a.jpg");
        let result = move_to_trash(photo, |_| panic!("must not be called"));
        assert!(result.unwrap_err().contains("Mine.photoslibrary"));
    }

    #[test]
    fn each_platform_reveals_in_its_own_way() {
        let photo = Path::new("/photos/a b.jpg");
        let command = reveal_command("macos", photo);
        let arguments: Vec<_> = command.get_args().collect();
        assert_eq!(arguments, ["-R", "/photos/a b.jpg"]);
        let command = reveal_command("linux", photo);
        assert_eq!(command.get_args().next().unwrap(), "/photos");
    }
}
