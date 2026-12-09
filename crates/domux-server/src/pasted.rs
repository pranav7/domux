//! The images a person pasted into a pane of this machine from another machine (decision 0074).
//! Each is saved under `pasted/` in the state directory, readable by this user alone, and its
//! path is what the pane is given. A file is deleted once it is a day old, at the next paste.

use chrono::{DateTime, Local};
use domux_core::image::Image;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// How long a saved image is kept. An agent reads the file when the turn it was pasted into is
/// sent, and a day covers a prompt left half written overnight.
pub const KEEP: chrono::Duration = chrono::Duration::hours(24);

/// Saves `images` in `dir`, each under a name no other file there has, and answers their paths
/// in order. A file is written to `<name>.tmp` and renamed, so a pane is never given the path of
/// half an image.
pub fn save(dir: &Path, images: &[Image], now: DateTime<Local>) -> io::Result<Vec<PathBuf>> {
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    prune(dir, now);
    let stamp = now.timestamp_millis();
    let mut paths = Vec::with_capacity(images.len());
    let mut n = 0u32;
    for image in images {
        let path = loop {
            let path = dir.join(format!("{stamp}-{n}.{}", image.format.extension()));
            n += 1;
            if !path.exists() {
                break path;
            }
        };
        let tmp = path.with_extension(format!("{}.tmp", image.format.extension()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&image.bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, &path)?;
        paths.push(path);
    }
    Ok(paths)
}

/// Deletes every saved image older than `KEEP`. The age is the time in the file's name, which
/// is the paste's, so a file this code did not name is left alone.
fn prune(dir: &Path, now: DateTime<Local>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let oldest = (now - KEEP).timestamp_millis();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let stamp = name
            .to_str()
            .and_then(|name| name.split_once('-'))
            .and_then(|(stamp, _)| stamp.parse::<i64>().ok());
        if stamp.is_some_and(|stamp| stamp < oldest) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The text a pane is given for `paths`: each path with its spaces escaped, the way a terminal
/// pastes a dragged file, separated by spaces.
pub fn paste_text(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| {
            p.to_string_lossy()
                .replace('\\', "\\\\")
                .replace(' ', "\\ ")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use domux_core::image::ImageFormat;

    fn png() -> Image {
        Image {
            format: ImageFormat::Png,
            bytes: b"\x89PNG\r\n\x1a\nred".to_vec(),
        }
    }

    fn at(secs: i64) -> DateTime<Local> {
        Local.timestamp_opt(secs, 0).unwrap()
    }

    #[test]
    fn save_writes_each_image_under_its_own_name_readable_by_the_user_alone() {
        let dir = tempfile::tempdir().unwrap();
        let pasted = dir.path().join("pasted");
        let gif = Image {
            format: ImageFormat::Gif,
            bytes: b"GIF89a".to_vec(),
        };

        let first = save(&pasted, &[png(), gif.clone()], at(1_000)).unwrap();
        let second = save(&pasted, &[png()], at(1_000)).unwrap();

        assert_eq!(first.len(), 2);
        assert_eq!(first[1].extension().unwrap(), "gif");
        assert_eq!(fs::read(&first[1]).unwrap(), gif.bytes);
        assert!(
            !first.contains(&second[0]),
            "a second paste overwrote the first"
        );
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&pasted), 0o700);
        assert_eq!(mode(&first[0]), 0o600);
        let names: Vec<_> = fs::read_dir(&pasted).unwrap().flatten().collect();
        assert_eq!(names.len(), 3, "no .tmp file is left behind");
    }

    #[test]
    fn save_deletes_images_older_than_a_day_and_keeps_other_files() {
        let dir = tempfile::tempdir().unwrap();
        let old = save(dir.path(), &[png()], at(1_000)).unwrap();
        let recent = save(dir.path(), &[png()], at(50_000)).unwrap();
        fs::write(dir.path().join("notes"), "mine").unwrap();

        save(dir.path(), &[png()], at(1_000 + 24 * 3600 + 1)).unwrap();

        assert!(!old[0].exists(), "a day old image was kept");
        assert!(
            recent[0].exists(),
            "an image younger than a day was deleted"
        );
        assert!(dir.path().join("notes").exists());
    }

    #[test]
    fn paste_text_escapes_spaces_and_joins_with_one() {
        let text = paste_text(&[
            PathBuf::from("/home/a b/1.png"),
            PathBuf::from("/tmp/2.png"),
        ]);
        assert_eq!(text, "/home/a\\ b/1.png /tmp/2.png");
    }
}
