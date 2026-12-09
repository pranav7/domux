//! The clipboard: OSC 52 when the outer terminal accepts it, else pbcopy, wl-copy, xclip. A
//! write from a program in a pane takes the OSC 52 route only (decision 0070).
//!
//! It is read in one case only: an image, on the reader's own ctrl+v or cmd+v into an agent on a
//! machine, which has no way to read this computer's clipboard itself (decision 0074).

use base64::Engine;
use domux_core::image::{Image, ImageFormat, MAX_PASTE_BYTES};
use domux_core::proto::Capabilities;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub fn osc52(text: &str) -> String {
    format!(
        "\x1b]52;c;{}\x07",
        base64::engine::general_purpose::STANDARD.encode(text)
    )
}

/// The first available clipboard command, in this order.
pub fn command_for(has: impl Fn(&str) -> bool) -> Option<&'static [&'static str]> {
    const CANDIDATES: &[&[&str]] = &[
        &["pbcopy"],
        &["wl-copy"],
        &["xclip", "-selection", "clipboard"],
    ];
    CANDIDATES.iter().copied().find(|c| has(c[0]))
}

fn on_path(cmd: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file()))
        .unwrap_or(false)
}

/// Puts `text` on the outer terminal's clipboard. The error is a sentence for the hint row:
/// it names the state, the object and the next action (principle 9).
pub fn copy(text: &str, caps: &Capabilities) -> Result<(), String> {
    copy_into(text, caps, &mut std::io::stdout(), command_for(on_path))
}

/// Puts text a program in a pane wrote on the outer terminal's clipboard, with OSC 52 only.
/// A terminal that does not take OSC 52 gets nothing, and nothing is said: the terminal decides
/// whether programs may write its clipboard, and a program that writes in a loop starts no
/// process per write (decision 0070).
pub fn copy_from_pane(text: &str, caps: &Capabilities) {
    copy_from_pane_into(text, caps, &mut std::io::stdout());
}

/// What `copy_from_pane` does, with the terminal as a parameter. A write that fails is dropped
/// the same way: the program that wrote is not domux's to report on.
pub fn copy_from_pane_into(text: &str, caps: &Capabilities, out: &mut impl Write) {
    if caps.osc52 {
        let _ = out
            .write_all(osc52(text).as_bytes())
            .and_then(|_| out.flush());
    }
}

/// The routing `copy` does, with the terminal and the search of `PATH` as parameters - the
/// same shape `terminal::write_restore` uses, and for the same reason: which route a
/// capability chooses is the behaviour worth holding, and it cannot be held through the real
/// stdout and the real clipboard.
pub fn copy_into(
    text: &str,
    caps: &Capabilities,
    out: &mut impl Write,
    cmd: Option<&[&str]>,
) -> Result<(), String> {
    if caps.osc52 {
        return out
            .write_all(osc52(text).as_bytes())
            .and_then(|_| out.flush())
            .map_err(|e| format!("could not write OSC 52: {e}"));
    }
    let Some(cmd) = cmd else {
        return Err("no clipboard tool found; install xclip or wl-clipboard, or use a terminal that accepts OSC 52".into());
    };
    let mut child = Command::new(cmd[0])
        .args(&cmd[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{}: {e}", cmd[0]))?;
    child
        .stdin
        .take()
        .ok_or("no stdin")?
        .write_all(text.as_bytes())
        .map_err(|e| e.to_string())?;
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{} exited with {status}", cmd[0]))
    }
}

/// Where the images of a paste come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageSource {
    /// The clipboard, on ctrl+v, or on the empty paste a terminal sends for cmd+v when the
    /// clipboard holds an image and no text.
    Clipboard,
    /// The files a pasted text names, which is what a terminal pastes for a dragged file.
    Files(Vec<String>),
}

/// Reads the images of a paste. `Ok` with none means there is nothing to send, and the key or
/// the text goes to the pane as it would have: the clipboard holds no image, or a pasted path is
/// not an image file on this computer. The error is a sentence for the hint row.
pub type ReadImagesFn = fn(&ImageSource) -> Result<Vec<Image>, String>;

/// The images of a paste, read from this computer.
pub fn read_images(source: &ImageSource) -> Result<Vec<Image>, String> {
    match source {
        ImageSource::Clipboard => Ok(clipboard_image()?.into_iter().collect()),
        ImageSource::Files(paths) => files(paths),
    }
}

fn too_large() -> String {
    format!(
        "the image is larger than {} MiB, so it was not pasted",
        MAX_PASTE_BYTES / (1024 * 1024)
    )
}

/// The images `paths` hold, when every one is an image file here; none otherwise, since the
/// text was then a path to something else, or to a file on the machine, and is pasted as text.
pub fn files(paths: &[String]) -> Result<Vec<Image>, String> {
    let mut total = 0u64;
    for path in paths {
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_file() => total += meta.len(),
            _ => return Ok(Vec::new()),
        }
    }
    if total > MAX_PASTE_BYTES as u64 {
        return Err(too_large());
    }
    let mut images = Vec::with_capacity(paths.len());
    for path in paths {
        let Some(image) = std::fs::read(path).ok().and_then(Image::from_bytes) else {
            return Ok(Vec::new());
        };
        images.push(image);
    }
    Ok(images)
}

/// How long a clipboard tool may take before it is stopped and the clipboard read as empty.
const READ_DEADLINE: Duration = Duration::from_secs(3);

/// What `program` writes to its standard output, when it exits with success within
/// `READ_DEADLINE`; `None` when it cannot be started, fails or takes too long. More than
/// `MAX_PASTE_BYTES` is the size error.
fn output_of(program: &str, args: &[&str]) -> Result<Option<Vec<u8>>, String> {
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Ok(None);
    };
    let Some(stdout) = child.stdout.take() else {
        return Ok(None);
    };
    // Read beside the wait, so a tool that writes more than a pipe holds is not left blocked.
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = stdout
            .take(MAX_PASTE_BYTES as u64 + 1)
            .read_to_end(&mut bytes);
        read.map(|_| bytes)
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if start.elapsed() < READ_DEADLINE => {
                std::thread::sleep(Duration::from_millis(5))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let bytes = reader.join().ok().and_then(Result::ok);
    match (status, bytes) {
        (Some(status), Some(bytes)) if status.success() => {
            if bytes.len() > MAX_PASTE_BYTES {
                Err(too_large())
            } else {
                Ok(Some(bytes))
            }
        }
        _ => Ok(None),
    }
}

/// The image on the macOS clipboard, as PNG. AppleScript writes it to a file of our own in the
/// temporary directory, because `osascript` prints data as text.
#[cfg(target_os = "macos")]
fn clipboard_image() -> Result<Option<Image>, String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "domux-clipboard-{}-{nanos}.png",
        std::process::id()
    ));
    let script = format!(
        "set png to (the clipboard as «class PNGf»)\n\
         set f to open for access POSIX file \"{}\" with write permission\n\
         set eof f to 0\n\
         write png to f\n\
         close access f",
        path.display()
    );
    let wrote = output_of("osascript", &["-e", &script]);
    let read = match wrote {
        Ok(Some(_)) => match std::fs::metadata(&path) {
            Ok(meta) if meta.len() > MAX_PASTE_BYTES as u64 => Err(too_large()),
            _ => Ok(std::fs::read(&path).ok().and_then(Image::from_bytes)),
        },
        Ok(None) => Ok(None),
        Err(e) => Err(e),
    };
    let _ = std::fs::remove_file(&path);
    read
}

/// The image on the Wayland or X11 clipboard, through `wl-paste` or `xclip`, in the first of
/// the four formats the clipboard offers. A session with no display has no clipboard to read.
#[cfg(not(target_os = "macos"))]
fn clipboard_image() -> Result<Option<Image>, String> {
    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    let wayland = if set("WAYLAND_DISPLAY") && on_path("wl-paste") {
        true
    } else if set("DISPLAY") && on_path("xclip") {
        false
    } else {
        return Ok(None);
    };
    let types = if wayland {
        output_of("wl-paste", &["--list-types"])?
    } else {
        output_of("xclip", &["-selection", "clipboard", "-t", "TARGETS", "-o"])?
    };
    let Some(format) = types.and_then(|t| first_image_type(&String::from_utf8_lossy(&t))) else {
        return Ok(None);
    };
    let mime = format.mime();
    let bytes = if wayland {
        output_of("wl-paste", &["--no-newline", "--type", mime])?
    } else {
        output_of("xclip", &["-selection", "clipboard", "-t", mime, "-o"])?
    };
    Ok(bytes.and_then(Image::from_bytes))
}

/// The first of the four formats a clipboard's list of types names, one type a line.
pub fn first_image_type(types: &str) -> Option<ImageFormat> {
    ImageFormat::ALL
        .into_iter()
        .find(|f| types.lines().any(|line| line.trim() == f.mime()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nred";

    #[test]
    fn files_reads_every_image_a_paste_names() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a b.png");
        std::fs::write(&a, PNG).unwrap();
        let paths = vec![a.display().to_string()];
        let images = files(&paths).unwrap();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].format, ImageFormat::Png);
        assert_eq!(images[0].bytes, PNG);
    }

    #[test]
    fn files_reads_none_when_a_path_is_not_an_image_file_here() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("a.png");
        std::fs::write(&png, PNG).unwrap();
        let fake = dir.path().join("b.png");
        std::fs::write(&fake, "not an image").unwrap();
        let png = png.display().to_string();
        let missing = dir.path().join("gone.png").display().to_string();

        assert!(files(&[png.clone(), missing]).unwrap().is_empty());
        assert!(files(&[png, fake.display().to_string()])
            .unwrap()
            .is_empty());
    }

    #[test]
    fn first_image_type_takes_the_first_of_the_four_formats_in_their_order() {
        assert_eq!(
            first_image_type("TARGETS\ntext/plain\nimage/jpeg\nimage/png\n"),
            Some(ImageFormat::Png)
        );
        assert_eq!(first_image_type("image/webp"), Some(ImageFormat::Webp));
        assert_eq!(first_image_type("text/plain\nimage/tiff"), None);
    }

    #[test]
    fn output_of_reads_none_from_a_tool_that_fails_or_is_missing() {
        assert_eq!(
            output_of("sh", &["-c", "printf hi"]),
            Ok(Some(b"hi".to_vec()))
        );
        assert_eq!(output_of("sh", &["-c", "printf hi; exit 1"]), Ok(None));
        assert_eq!(output_of("domux-no-such-tool", &[]), Ok(None));
    }

    #[test]
    fn osc52_base64_encodes_the_text() {
        assert_eq!(osc52("hi"), "\x1b]52;c;aGk=\x07");
    }

    fn caps(osc52: bool) -> Capabilities {
        Capabilities {
            osc52,
            ..Capabilities::default()
        }
    }

    /// A terminal that takes OSC 52 is written to directly and no process is started. Nothing
    /// held this before: the branch wrote to the real stdout, so it was skipped.
    #[test]
    fn copy_writes_osc52_when_the_terminal_takes_it() {
        let mut out: Vec<u8> = Vec::new();
        // The command is present and must still not be used: the capability decides.
        copy_into("hi", &caps(true), &mut out, Some(&["false"])).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "\x1b]52;c;aGk=\x07");
    }

    #[test]
    fn copy_from_pane_writes_osc52_when_the_terminal_takes_it() {
        let mut out: Vec<u8> = Vec::new();
        copy_from_pane_into("hi", &caps(true), &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "\x1b]52;c;aGk=\x07");
    }

    #[test]
    fn copy_from_pane_writes_nothing_when_the_terminal_does_not_take_osc52() {
        let mut out: Vec<u8> = Vec::new();
        copy_from_pane_into("hi", &caps(false), &mut out);
        assert!(out.is_empty());
    }

    /// No route at all. The sentence names the state, the object and the next action, and it
    /// is what the hint row shows, so it is pinned literally.
    #[test]
    fn copy_names_the_fix_when_there_is_no_clipboard_route() {
        let mut out: Vec<u8> = Vec::new();
        let err = copy_into("hi", &caps(false), &mut out, None).unwrap_err();
        assert_eq!(
            err,
            "no clipboard tool found; install xclip or wl-clipboard, or use a terminal that accepts OSC 52"
        );
        assert!(
            out.is_empty(),
            "nothing is written to a terminal that cannot take it"
        );
    }

    /// The command route, on a command that consumes stdin and says how it ended - never the
    /// real clipboard, which a test must not write to.
    #[test]
    fn copy_runs_the_clipboard_command_and_reports_how_it_ended() {
        let mut out: Vec<u8> = Vec::new();
        copy_into(
            "hi",
            &caps(false),
            &mut out,
            Some(&["sh", "-c", "cat >/dev/null"]),
        )
        .unwrap();
        assert!(
            out.is_empty(),
            "the command route writes nothing to the terminal"
        );

        let err = copy_into(
            "hi",
            &caps(false),
            &mut out,
            Some(&["sh", "-c", "cat >/dev/null; exit 3"]),
        )
        .unwrap_err();
        assert!(err.contains("exited with"), "{err}");
        assert!(err.starts_with("sh"), "the error names the command: {err}");
    }

    #[test]
    fn command_for_prefers_pbcopy_then_wl_copy_then_xclip() {
        assert_eq!(command_for(|c| c == "pbcopy"), Some(&["pbcopy"][..]));
        assert_eq!(
            command_for(|c| c == "wl-copy" || c == "xclip"),
            Some(&["wl-copy"][..])
        );
        assert_eq!(
            command_for(|c| c == "xclip"),
            Some(&["xclip", "-selection", "clipboard"][..])
        );
        assert_eq!(command_for(|_| false), None);
    }
}
