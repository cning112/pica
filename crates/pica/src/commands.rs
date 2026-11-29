//! What the viewer can be asked to do, and which keys ask for it.

use winit::keyboard::{Key, ModifiersState, NamedKey};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Previous,
    Next,
    First,
    Last,
    Fit,
    ActualPixels,
    ZoomIn,
    ZoomOut,
    RotateRight,
    RotateLeft,
    ExposureUp,
    ExposureDown,
    ContrastUp,
    ContrastDown,
    ResetEdits,
    Export,
    OpenFolder,
    OpenPhoto,
    OpenLibrary,
    ToggleFullscreen,
    ToggleHelp,
    Escape,
    Minimize,
    Quit,
}

impl Command {
    /// The command called `name` in a smoke-test script, such as `next` or
    /// `open-folder`.
    pub fn named(name: &str) -> Option<Self> {
        use Command::*;
        const ALL: &[Command] = &[
            Previous,
            Next,
            First,
            Last,
            Fit,
            ActualPixels,
            ZoomIn,
            ZoomOut,
            RotateRight,
            RotateLeft,
            ExposureUp,
            ExposureDown,
            ContrastUp,
            ContrastDown,
            ResetEdits,
            Export,
            OpenFolder,
            OpenPhoto,
            OpenLibrary,
            ToggleFullscreen,
            ToggleHelp,
            Escape,
            Minimize,
            Quit,
        ];
        let wanted = name.trim().replace('-', "");
        ALL.iter()
            .copied()
            .find(|command| format!("{command:?}").eq_ignore_ascii_case(&wanted))
    }

    /// Whether holding the key down should keep doing it.
    pub fn repeats(self) -> bool {
        !matches!(
            self,
            Self::Export
                | Self::OpenFolder
                | Self::OpenPhoto
                | Self::OpenLibrary
                | Self::ToggleFullscreen
                | Self::ToggleHelp
                | Self::Escape
                | Self::Quit
        )
    }
}

pub fn command_for(key: &Key, modifiers: ModifiersState) -> Option<Command> {
    let shift = modifiers.shift_key();
    let chord = modifiers.super_key() || modifiers.control_key();
    match key {
        Key::Named(named) => match named {
            NamedKey::Escape => Some(Command::Escape),
            NamedKey::ArrowLeft | NamedKey::Backspace => Some(Command::Previous),
            NamedKey::ArrowRight | NamedKey::Space => Some(Command::Next),
            NamedKey::Home => Some(Command::First),
            NamedKey::End => Some(Command::Last),
            NamedKey::F11 => Some(Command::ToggleFullscreen),
            _ => None,
        },
        Key::Character(text) => {
            let text = text.to_lowercase();
            if modifiers.super_key() && modifiers.control_key() && text == "f" {
                return Some(Command::ToggleFullscreen);
            }
            if chord {
                return match text.as_str() {
                    "q" | "w" => Some(Command::Quit),
                    "m" => Some(Command::Minimize),
                    "e" => Some(Command::Export),
                    "o" if shift => Some(Command::OpenPhoto),
                    "o" => Some(Command::OpenFolder),
                    "l" => Some(Command::OpenLibrary),
                    _ => None,
                };
            }
            match text.as_str() {
                "f" => Some(Command::Fit),
                "1" => Some(Command::ActualPixels),
                "+" | "=" => Some(Command::ZoomIn),
                "-" => Some(Command::ZoomOut),
                "r" if shift => Some(Command::RotateLeft),
                "r" => Some(Command::RotateRight),
                "]" => Some(Command::ExposureUp),
                "[" => Some(Command::ExposureDown),
                "." => Some(Command::ContrastUp),
                "," => Some(Command::ContrastDown),
                "0" => Some(Command::ResetEdits),
                "?" => Some(Command::ToggleHelp),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn character(text: &str, modifiers: ModifiersState) -> Option<Command> {
        command_for(&Key::Character(text.into()), modifiers)
    }

    #[test]
    fn a_chord_never_edits_the_photo() {
        for text in ["r", "0", "[", "]", ",", ".", "f", "1"] {
            assert_eq!(character(text, ModifiersState::SUPER), None, "{text}");
            assert_eq!(character(text, ModifiersState::CONTROL), None, "{text}");
        }
        assert_eq!(character("e", ModifiersState::SUPER), Some(Command::Export));
        assert_eq!(character("e", ModifiersState::empty()), None);
    }

    #[test]
    fn open_asks_for_a_folder_and_shift_open_for_a_photo() {
        assert_eq!(
            character("o", ModifiersState::SUPER),
            Some(Command::OpenFolder)
        );
        assert_eq!(
            character("O", ModifiersState::CONTROL | ModifiersState::SHIFT),
            Some(Command::OpenPhoto)
        );
    }

    #[test]
    fn smoke_scripts_name_commands() {
        assert_eq!(Command::named("next"), Some(Command::Next));
        assert_eq!(Command::named(" open-folder "), Some(Command::OpenFolder));
        assert_eq!(Command::named("fly"), None);
    }

    #[test]
    fn the_mac_fullscreen_chord_and_help_key_work() {
        assert_eq!(
            character("f", ModifiersState::SUPER | ModifiersState::CONTROL),
            Some(Command::ToggleFullscreen)
        );
        assert_eq!(
            character("?", ModifiersState::SHIFT),
            Some(Command::ToggleHelp)
        );
    }

    #[test]
    fn shift_reverses_rotation() {
        assert_eq!(
            character("R", ModifiersState::SHIFT),
            Some(Command::RotateLeft)
        );
        assert_eq!(
            character("r", ModifiersState::empty()),
            Some(Command::RotateRight)
        );
    }

    #[test]
    fn one_off_commands_do_not_repeat() {
        assert!(Command::Next.repeats());
        assert!(!Command::Export.repeats());
        assert!(!Command::Escape.repeats());
    }
}
