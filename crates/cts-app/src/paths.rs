//! The one place that asks the system for folders. Everything else receives `PathBuf`s.

// Public API is used by later tasks (A5, A6, A9); until then not everything has a caller.
#![allow(dead_code)]

use std::path::PathBuf;

use gtk::glib::{self, UserDirectory};

/// The user's home folder.
pub fn home_dir() -> PathBuf {
    glib::home_dir()
}

/// An XDG user folder, or `~/<fallback>` if none is configured. xdg-user-dirs marks a disabled folder by
/// pointing it at the home folder itself; that counts as "none configured" too.
fn user_dir(kind: UserDirectory, fallback: &str) -> PathBuf {
    let home = home_dir();
    glib::user_special_dir(kind)
        .filter(|dir| *dir != home)
        .unwrap_or_else(|| home.join(fallback))
}

/// The XDG Videos folder, or `~/Videos` if the user has none configured.
pub fn videos_dir() -> PathBuf {
    user_dir(UserDirectory::Videos, "Videos")
}

/// Where projects live: `<Videos>/CutThisShitOut`.
pub fn projects_dir() -> PathBuf {
    videos_dir().join("CutThisShitOut")
}

/// Per-user state (session file, logs): `$XDG_STATE_HOME/cutthisshitout`.
pub fn state_dir() -> PathBuf {
    glib::user_state_dir().join("cutthisshitout")
}

/// The XDG Pictures folder, falling back to `~/Pictures`.
pub fn pictures_dir() -> PathBuf {
    user_dir(UserDirectory::Pictures, "Pictures")
}

/// The XDG Music folder, falling back to `~/Music`.
pub fn music_dir() -> PathBuf {
    user_dir(UserDirectory::Music, "Music")
}

/// The XDG Downloads folder, falling back to `~/Downloads`.
pub fn downloads_dir() -> PathBuf {
    user_dir(UserDirectory::Downloads, "Downloads")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_dir_is_inside_videos() {
        assert!(projects_dir().starts_with(videos_dir()));
        assert!(projects_dir().ends_with("CutThisShitOut"));
    }

    #[test]
    fn state_dir_is_app_specific() {
        assert!(state_dir().ends_with("cutthisshitout"));
    }
}
