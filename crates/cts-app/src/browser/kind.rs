//! Which files the browser offers, judged by file name only (no file is opened).

use std::path::Path;

/// What kind of media a file is, judged by its extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    Video,
    Image,
    Audio,
}

/// Returns the media kind for a path from its extension (case-insensitive), or None if unsupported
/// or the path has no extension.
pub fn file_kind(path: &Path) -> Option<FileKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "mov" | "mkv" | "webm" | "m4v" => Some(FileKind::Video),
        "gif" | "webp" | "png" | "jpg" | "jpeg" | "apng" => Some(FileKind::Image),
        "mp3" | "wav" | "m4a" | "aac" | "flac" | "ogg" | "opus" => Some(FileKind::Audio),
        _ => None,
    }
}

/// True for names starting with '.' (hidden on Linux).
pub fn is_hidden(name: &str) -> bool {
    name.starts_with('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind_of(name: &str) -> Option<FileKind> {
        file_kind(Path::new(name))
    }

    #[test]
    fn kind_video_extensions() {
        for ext in ["mp4", "mov", "mkv", "webm", "m4v"] {
            assert_eq!(
                kind_of(&format!("clip.{ext}")),
                Some(FileKind::Video),
                "{ext}"
            );
        }
    }

    #[test]
    fn kind_image_extensions() {
        for ext in ["gif", "webp", "png", "jpg", "jpeg", "apng"] {
            assert_eq!(
                kind_of(&format!("pic.{ext}")),
                Some(FileKind::Image),
                "{ext}"
            );
        }
    }

    #[test]
    fn kind_audio_extensions() {
        for ext in ["mp3", "wav", "m4a", "aac", "flac", "ogg", "opus"] {
            assert_eq!(
                kind_of(&format!("song.{ext}")),
                Some(FileKind::Audio),
                "{ext}"
            );
        }
    }

    #[test]
    fn kind_ignores_case() {
        assert_eq!(kind_of("CLIP.MP4"), Some(FileKind::Video));
        assert_eq!(kind_of("a.JpEg"), Some(FileKind::Image));
        assert_eq!(kind_of("Track.FLAC"), Some(FileKind::Audio));
    }

    #[test]
    fn kind_without_extension_is_none() {
        assert_eq!(kind_of("README"), None);
        assert_eq!(kind_of(""), None);
        assert_eq!(kind_of("mp4"), None);
    }

    #[test]
    fn kind_dotfile_is_none() {
        // Path::extension treats ".mp4" as a file name without extension.
        assert_eq!(kind_of(".mp4"), None);
        assert_eq!(kind_of("/videos/.mp4"), None);
    }

    #[test]
    fn kind_uses_only_the_last_extension() {
        assert_eq!(kind_of("x.tar.gz"), None);
        assert_eq!(kind_of("movie.backup.mp4"), Some(FileKind::Video));
        assert_eq!(kind_of("clip.mp4.txt"), None);
    }

    #[test]
    fn kind_unknown_extension_is_none() {
        assert_eq!(kind_of("a.txt"), None);
        assert_eq!(kind_of("a.mp5"), None);
        assert_eq!(kind_of("a.mp4x"), None);
    }

    #[test]
    fn kind_works_with_directories_in_the_path() {
        assert_eq!(kind_of("/home/me/Videos/clip.mov"), Some(FileKind::Video));
        assert_eq!(kind_of("folder.mp4/clip"), None);
    }

    #[test]
    fn kind_directory_like_path_is_none() {
        assert_eq!(kind_of("folder/"), None);
        assert_eq!(kind_of("/"), None);
    }

    #[test]
    fn kind_trailing_dot_is_none() {
        assert_eq!(kind_of("clip."), None);
    }

    #[test]
    fn kind_non_utf8_name_is_none() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let name = OsStr::from_bytes(b"clip.mp\xff");
        assert_eq!(file_kind(Path::new(name)), None);
    }

    #[test]
    fn kind_hidden_names() {
        assert!(is_hidden(".config"));
        assert!(is_hidden(".mp4"));
        assert!(is_hidden("."));
        assert!(!is_hidden("a.b"));
        assert!(!is_hidden("clip.mp4"));
        assert!(!is_hidden(""));
    }
}
