//! An image pasted into an agent on a machine (decision 0074): its format, read from its own
//! bytes, the limit on its size, and the reading of a bracketed paste that names image files,
//! which is what a terminal pastes when a file is dragged onto it.

use serde::{Deserialize, Serialize};

/// The most bytes one paste carries, all its images together. A larger clipboard is refused
/// with a notice rather than sent: a frame stops at 64 MiB, and an agent shrinks an image long
/// before this.
pub const MAX_PASTE_BYTES: usize = 32 * 1024 * 1024;

/// The formats an agent reads, and so the only ones a paste carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl ImageFormat {
    /// The format `bytes` start with, or `None` for bytes that are none of the four. The bytes
    /// decide, never a file name or a MIME type someone else wrote.
    pub fn sniff(bytes: &[u8]) -> Option<ImageFormat> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(ImageFormat::Png)
        } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            Some(ImageFormat::Jpeg)
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            Some(ImageFormat::Gif)
        } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            Some(ImageFormat::Webp)
        } else {
            None
        }
    }

    /// The file name extension the machine saves it under.
    pub fn extension(self) -> &'static str {
        match self {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpg",
            ImageFormat::Gif => "gif",
            ImageFormat::Webp => "webp",
        }
    }

    /// The MIME type a clipboard names it by.
    pub fn mime(self) -> &'static str {
        match self {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Gif => "image/gif",
            ImageFormat::Webp => "image/webp",
        }
    }

    pub const ALL: [ImageFormat; 4] = [
        ImageFormat::Png,
        ImageFormat::Jpeg,
        ImageFormat::Gif,
        ImageFormat::Webp,
    ];
}

/// One image of a paste.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    pub format: ImageFormat,
    pub bytes: Vec<u8>,
}

impl Image {
    /// `bytes` as an image, when they are one of the four formats.
    pub fn from_bytes(bytes: Vec<u8>) -> Option<Image> {
        ImageFormat::sniff(&bytes).map(|format| Image { format, bytes })
    }
}

/// Whether `name` ends in an image extension, without regard to case. Only a pasted path is
/// read this way: it says which pastes are worth a look at the disk.
fn has_image_extension(name: &str) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    ["png", "jpg", "jpeg", "gif", "webp"]
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
}

/// The files a bracketed paste names, when all of it is one or more absolute paths to image
/// files, which is what a terminal pastes for a file dragged onto it. Paths are split on
/// whitespace, a backslash keeps the character after it, and single or double quotes keep what
/// they hold, which covers how Ghostty, iTerm2 and Terminal escape a dropped path. Anything
/// else is text, and `None`: a word that is not such a path keeps the whole paste as text.
pub fn dropped_paths(text: &str) -> Option<Vec<String>> {
    let mut paths = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = text.trim().chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '\\') => {
                current.push(chars.next()?);
                started = true;
            }
            (None, '\'' | '"') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started {
                    paths.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            (None, c) => {
                current.push(c);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if started {
        paths.push(current);
    }
    let all_images = !paths.is_empty()
        && paths
            .iter()
            .all(|p| p.starts_with('/') && !p.contains('\n') && has_image_extension(p));
    all_images.then_some(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniff_reads_each_format_from_its_bytes() {
        assert_eq!(
            ImageFormat::sniff(b"\x89PNG\r\n\x1a\nrest"),
            Some(ImageFormat::Png)
        );
        assert_eq!(
            ImageFormat::sniff(&[0xff, 0xd8, 0xff, 0xe0]),
            Some(ImageFormat::Jpeg)
        );
        assert_eq!(ImageFormat::sniff(b"GIF89a..."), Some(ImageFormat::Gif));
        assert_eq!(
            ImageFormat::sniff(b"RIFF\0\0\0\0WEBPVP8 "),
            Some(ImageFormat::Webp)
        );
    }

    #[test]
    fn sniff_refuses_bytes_that_are_no_image() {
        assert_eq!(ImageFormat::sniff(b""), None);
        assert_eq!(ImageFormat::sniff(b"hello"), None);
        assert_eq!(ImageFormat::sniff(b"RIFF\0\0\0\0WAVE"), None);
    }

    #[test]
    fn dropped_paths_reads_one_plain_path() {
        assert_eq!(
            dropped_paths("/Users/me/shot.png"),
            Some(vec!["/Users/me/shot.png".to_string()])
        );
    }

    #[test]
    fn dropped_paths_keeps_escaped_and_quoted_spaces() {
        assert_eq!(
            dropped_paths("/Users/me/Screen\\ Shot\\ 1.png '/tmp/a b.JPG' \"/tmp/c d.webp\" "),
            Some(vec![
                "/Users/me/Screen Shot 1.png".to_string(),
                "/tmp/a b.JPG".to_string(),
                "/tmp/c d.webp".to_string(),
            ])
        );
    }

    #[test]
    fn dropped_paths_refuses_a_paste_with_any_word_that_is_not_an_image_path() {
        assert_eq!(dropped_paths(""), None);
        assert_eq!(dropped_paths("look at /tmp/a.png"), None);
        assert_eq!(dropped_paths("/tmp/a.png /tmp/notes.txt"), None);
        assert_eq!(dropped_paths("tmp/a.png"), None);
        assert_eq!(dropped_paths("'/tmp/a.png"), None);
        assert_eq!(dropped_paths("/tmp/a.png\\"), None);
    }
}
