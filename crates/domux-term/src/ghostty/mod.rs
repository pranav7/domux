//! libghostty-vt behind the `Emulator` trait.
//!
//! Ownership: `GhosttyEmulator` owns the terminal, a render state, a row iterator, a row
//! cells cursor, a key encoder, and a boxed `Callbacks` whose address is registered with the
//! terminal as user data. The terminal is freed before the box drops. The handles are not
//! thread-safe; the type is `Send` because it is only ever used from the task that owns it,
//! and never `Sync`.

pub mod ffi;

use crate::emulator::{
    focus_report, osc7_path, Emulator, EmulatorConfig, Mode, ScrollbackPos, CLIPBOARD_MAX_BYTES,
};
use crate::key::{Key, KeyAction, KeyEvent, Mods};
use crate::mouse::{MouseAction, MouseButton, MouseEvent};
use crate::types::{Attrs, Cell, Color, Cursor, CursorShape, Grid, Rgb, Size};
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;

/// Packs a mode number the way `ghostty_mode_new` does. That function is a static inline in
/// the header, so bindgen does not generate it. Bit 15 marks an ANSI mode; DEC private modes
/// (the ones domux queries) leave it clear.
const fn mode(value: u16, ansi: bool) -> ffi::GhosttyMode {
    (value & 0x7FFF) | ((ansi as u16) << 15)
}

const MODE_APP_CURSOR: ffi::GhosttyMode = mode(1, false);
const MODE_FOCUS_EVENT: ffi::GhosttyMode = mode(1004, false);
const MODE_BRACKETED_PASTE: ffi::GhosttyMode = mode(2004, false);
const MODE_ALTERNATE_SCROLL: ffi::GhosttyMode = mode(1007, false);
const MODE_WRAPAROUND: ffi::GhosttyMode = mode(7, false);

/// State the C callbacks write into. Lives in a Box so its address is stable.
struct Callbacks {
    responses: Vec<u8>,
    bell: bool,
    clipboard: Vec<String>,
}

/// A libghostty handle paired with its destructor, so dropping it frees it. A failure part
/// way through `GhosttyEmulator::new` then releases the handles already built, and adding a
/// handle costs one line instead of another rung on a cleanup ladder.
struct Handle<T: Copy> {
    raw: T,
    free: unsafe extern "C" fn(T),
}

impl<T: Copy> Drop for Handle<T> {
    fn drop(&mut self) {
        unsafe { (self.free)(self.raw) };
    }
}

/// Builds one of the handles whose constructor takes an allocator and an out pointer. `name`
/// is the C function, named back in the error when it fails.
fn new_handle<T: Copy>(
    name: &str,
    new: unsafe extern "C" fn(*const ffi::GhosttyAllocator, *mut T) -> ffi::GhosttyResult,
    free: unsafe extern "C" fn(T),
) -> Result<Handle<T>, String> {
    let mut raw = std::mem::MaybeUninit::<T>::uninit();
    if unsafe { new(ptr::null(), raw.as_mut_ptr()) } != ffi::GhosttyResult_GHOSTTY_SUCCESS {
        return Err(format!("{name} failed"));
    }
    Ok(Handle {
        raw: unsafe { raw.assume_init() },
        free,
    })
}

/// Fields drop in declaration order, so listing the handles in reverse order of creation
/// frees them in the order libghostty expects, and `callbacks` outlives the terminal that
/// holds its address.
pub struct GhosttyEmulator {
    mouse_encoder: Handle<ffi::GhosttyMouseEncoder>,
    key_encoder: Handle<ffi::GhosttyKeyEncoder>,
    row_cells: Handle<ffi::GhosttyRenderStateRowCells>,
    row_iterator: Handle<ffi::GhosttyRenderStateRowIterator>,
    render_state: Handle<ffi::GhosttyRenderState>,
    terminal: Handle<ffi::GhosttyTerminal>,
    callbacks: Box<Callbacks>,
    size: Size,
}

// Safety: every handle is used only from the task that owns the emulator. The type is never
// shared between threads, so it is `Send` but deliberately not `Sync`.
unsafe impl Send for GhosttyEmulator {}

/// Called by libghostty-vt when the terminal owes the inner program bytes (DSR replies, mode
/// reports, in-band size reports). The data is only valid for the call, so it is copied.
unsafe extern "C" fn write_pty(
    _terminal: ffi::GhosttyTerminal,
    userdata: *mut c_void,
    data: *const u8,
    len: usize,
) {
    let cb = unsafe { &mut *(userdata as *mut Callbacks) };
    cb.responses
        .extend_from_slice(unsafe { std::slice::from_raw_parts(data, len) });
}

unsafe extern "C" fn bell(_terminal: ffi::GhosttyTerminal, userdata: *mut c_void) {
    let cb = unsafe { &mut *(userdata as *mut Callbacks) };
    cb.bell = true;
}

/// Takes a clipboard write from the program: OSC 52, OSC 1337 Copy and the Kitty clipboard
/// protocol (OSC 5522), which libghostty normalizes to the same request (decision 0070).
///
/// Only the standard clipboard's plain text is kept, which is what the client can pass on with
/// its own OSC 52. A write that keeps nothing is answered as unsupported: a selection or primary
/// location, a request to clear the clipboard, a write with no plain text, text that is not
/// UTF-8, and text longer than `CLIPBOARD_MAX_BYTES`. OSC 52 and OSC 1337 discard the answer;
/// a Kitty clipboard program reads it as ENOSYS. Reads have no callback, so libghostty answers
/// an OSC 52 read with nothing.
unsafe extern "C" fn clipboard_write(
    _terminal: ffi::GhosttyTerminal,
    userdata: *mut c_void,
    write: *const ffi::GhosttyClipboardWrite,
) {
    let cb = unsafe { &mut *(userdata as *mut Callbacks) };
    let write = unsafe { &*write };
    let text = if write.location
        == ffi::GhosttyClipboardLocation_GHOSTTY_CLIPBOARD_LOCATION_STANDARD
        && !write.contents.is_null()
    {
        let contents = unsafe { std::slice::from_raw_parts(write.contents, write.contents_len) };
        contents.iter().find_map(|content| {
            let mime = unsafe { borrowed_bytes(content.mime) };
            let data = unsafe { borrowed_bytes(content.data) };
            if !mime.starts_with(b"text/plain") || data.len() > CLIPBOARD_MAX_BYTES {
                return None;
            }
            std::str::from_utf8(data).ok().map(str::to_string)
        })
    } else {
        None
    };
    let result = match text {
        Some(text) => {
            cb.clipboard.push(text);
            ffi::GhosttyClipboardWriteResult_GHOSTTY_CLIPBOARD_WRITE_RESULT_SUCCESS
        }
        None => ffi::GhosttyClipboardWriteResult_GHOSTTY_CLIPBOARD_WRITE_RESULT_UNSUPPORTED,
    };
    if let Some(reply) = write.reply {
        let answer = ffi::GhosttyClipboardWriteReply {
            size: std::mem::size_of::<ffi::GhosttyClipboardWriteReply>(),
            result,
            remember: false,
        };
        unsafe { reply(write, &answer) };
    }
}

/// The bytes of a string libghostty lends for the length of a callback.
unsafe fn borrowed_bytes<'a>(s: ffi::GhosttyString) -> &'a [u8] {
    if s.ptr.is_null() || s.len == 0 {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(s.ptr, s.len) }
}

/// Answers device attributes queries. Without this callback libghostty-vt drops them, and
/// programs that wait for a DA1 reply (neovim, Claude Code) stall at start. The values match
/// what Ghostty itself reports: a VT220 with 132 columns, printer, selective erase, and
/// technical characters.
unsafe extern "C" fn device_attributes(
    _terminal: ffi::GhosttyTerminal,
    _userdata: *mut c_void,
    out_attrs: *mut ffi::GhosttyDeviceAttributes,
) -> bool {
    let attrs = unsafe { &mut *out_attrs };
    attrs.primary.conformance_level = 62; // VT220
    let features = [1u16, 2, 6, 22]; // 132 columns, printer, selective erase, ANSI color
    attrs.primary.features[..features.len()].copy_from_slice(&features);
    attrs.primary.num_features = features.len();
    attrs.secondary.device_type = 1;
    attrs.secondary.firmware_version = 10;
    attrs.secondary.rom_cartridge = 0;
    attrs.tertiary.unit_id = 0;
    true
}

/// Answers XTVERSION, the query for the terminal's name. The emulator is Ghostty's, and a
/// program that knows that uses what Ghostty has: Claude Code opens a link on a plain click
/// there, and libghostty's own answer of `libghostty` is a name it does not know (decision
/// record 0079).
unsafe extern "C" fn xtversion(
    _terminal: ffi::GhosttyTerminal,
    _userdata: *mut c_void,
) -> ffi::GhosttyString {
    const NAME: &str = "ghostty (domux)";
    ffi::GhosttyString {
        ptr: NAME.as_ptr(),
        len: NAME.len(),
    }
}

/// The C setters take a bare `void*`, so the casts above lose the signature check. These
/// bindings restore it: each fails to compile if a vendor bump changes the callback's shape.
const _: ffi::GhosttyTerminalWritePtyFn = Some(write_pty);
const _: ffi::GhosttyTerminalBellFn = Some(bell);
const _: ffi::GhosttyTerminalDeviceAttributesFn = Some(device_attributes);
const _: ffi::GhosttyTerminalClipboardWriteFn = Some(clipboard_write);
const _: ffi::GhosttyTerminalXtversionFn = Some(xtversion);

fn rgb(c: Rgb) -> ffi::GhosttyColorRgb {
    ffi::GhosttyColorRgb {
        r: c.r,
        g: c.g,
        b: c.b,
    }
}

/// How much of a sequence the program has not finished writing the terminal keeps, so a
/// snapshot taken between two reads can carry it (decision 0046). A sequence longer than this
/// when a snapshot is taken costs that pane its screen, and tracking picks up again once the
/// stream reaches ground.
const CONTINUATION_LIMIT: usize = 1 << 20;

impl GhosttyEmulator {
    pub fn new(config: EmulatorConfig) -> Result<Self, String> {
        let mut raw_terminal: ffi::GhosttyTerminal = ptr::null_mut();
        if unsafe {
            ffi::ghostty_terminal_new(
                ptr::null(),
                &mut raw_terminal,
                config.size.cols,
                config.size.rows,
            )
        } != ffi::GhosttyResult_GHOSTTY_SUCCESS
        {
            return Err("ghostty_terminal_new failed".into());
        }
        let terminal = Handle {
            raw: raw_terminal,
            free: ffi::ghostty_terminal_free,
        };
        let fg = rgb(config.default_fg);
        let bg = rgb(config.default_bg);
        let limit = CONTINUATION_LIMIT;
        // The default colors are what OSC 10 and OSC 11 queries answer with. A decoded
        // terminal keeps the ones its snapshot carries, so these are set here and not in
        // `around`.
        let options: [(ffi::GhosttyTerminalOption, *const c_void); 3] = [
            (
                ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND,
                &fg as *const _ as *const c_void,
            ),
            (
                ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND,
                &bg as *const _ as *const c_void,
            ),
            (
                ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_CONTINUATION_MAX_BYTES,
                &limit as *const usize as *const c_void,
            ),
        ];
        for (option, value) in options {
            unsafe { ffi::ghostty_terminal_set(terminal.raw, option, value) };
        }
        Self::around(terminal, config.scrollback_lines, config.size)
    }

    /// The terminal's whole state as a Ghostty snapshot: both screens, the scrollback, the
    /// modes, the title, the working directory, and whatever sequence the program was half way
    /// through writing. `decode_snapshot` turns it back into an emulator.
    pub fn encode_snapshot(&self) -> Result<Vec<u8>, String> {
        let mut data: *mut u8 = ptr::null_mut();
        let mut len: usize = 0;
        let rc = unsafe {
            ffi::ghostty_snapshot_encode_alloc(self.terminal.raw, ptr::null(), &mut data, &mut len)
        };
        if rc != ffi::GhosttyResult_GHOSTTY_SUCCESS {
            return Err(format!("ghostty_snapshot_encode_alloc failed ({rc})"));
        }
        let bytes = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
        unsafe { ffi::ghostty_free(ptr::null(), data, len) };
        Ok(bytes)
    }

    /// The active screen and its history as VT sequences, with the modes, the scrolling
    /// region, the tab stops, the working directory and the keyboard modes the program set.
    /// Feeding them to a fresh emulator of the same size draws the same screen.
    ///
    /// This is the form a screen takes between machines (decision 0069). A snapshot has no
    /// compatibility guarantee across Ghostty commits, and the two machines can run different
    /// pins; VT is read by any Ghostty. The palette is left out: it is the viewer's, sent as
    /// colours, and an OSC 4 would pin it against a later theme change. Trailing blanks stay,
    /// because a trailing cell can carry a background. A soft wrap stays a soft wrap: the
    /// formatter writes the wrapped rows as one line and the receiving emulator wraps it again
    /// at the same width.
    ///
    /// What does not cross, because this Ghostty's VT formatter leaves it out: the OSC 8
    /// hyperlinks on cells already drawn, the background an erase gave a cell that holds no
    /// text, and the primary screen under an alternate one.
    pub fn encode_screen(&self) -> Result<Vec<u8>, String> {
        let whole = self.format_screen(true)?;
        let blank_rows = self.trailing_blank_rows();
        if blank_rows == 0 {
            return Ok(whole);
        }
        // The formatter leaves out the blank rows below the last row with content. A screen
        // taller than the output would then land that row on the bottom row, so the rows
        // below it are written as line feeds: each scrolls one row up into the history, which
        // puts the content where it was. The line feeds go before everything the formatter
        // writes after the content (scrolling region, cursor position, style, working
        // directory), so those still apply last: a scrolling region would move the cursor and
        // scroll inside itself.
        let content = self.format_screen(false)?;
        if !whole.starts_with(&content) {
            return Err("what follows the screen's content does not start with it".into());
        }
        let extras = &whole[content.len()..];
        let mut out = content;
        out.extend_from_slice(b"\x1b[0m");
        out.extend(std::iter::repeat_n(*b"\r\n", blank_rows).flatten());
        out.extend_from_slice(extras);
        Ok(out)
    }

    /// One run of the VT formatter over the active screen: `tail` says whether what the
    /// formatter writes after the content follows it (scrolling region, keyboard modes,
    /// working directory, cursor position, style, hyperlink, protection, charsets). The modes
    /// and tab stops come before the content and are always there.
    ///
    /// Soft-wrapped rows are written as one line, which the receiver wraps again, but only
    /// while autowrap is on: with it off, the receiver would overwrite the last column
    /// instead, so each row is written on its own.
    fn format_screen(&self, tail: bool) -> Result<Vec<u8>, String> {
        fn sized<T>() -> usize {
            std::mem::size_of::<T>()
        }
        let options = ffi::GhosttyFormatterTerminalOptions {
            size: sized::<ffi::GhosttyFormatterTerminalOptions>(),
            emit: ffi::GhosttyFormatterFormat_GHOSTTY_FORMATTER_FORMAT_VT,
            unwrap: self.mode_enabled(MODE_WRAPAROUND),
            trim: false,
            extra: ffi::GhosttyFormatterTerminalExtra {
                size: sized::<ffi::GhosttyFormatterTerminalExtra>(),
                palette: false,
                modes: true,
                scrolling_region: tail,
                tabstops: true,
                pwd: tail,
                keyboard: tail,
                screen: ffi::GhosttyFormatterScreenExtra {
                    size: sized::<ffi::GhosttyFormatterScreenExtra>(),
                    cursor: tail,
                    style: tail,
                    hyperlink: tail,
                    protection: tail,
                    kitty_keyboard: tail,
                    charsets: tail,
                },
            },
            selection: ptr::null(),
        };
        let mut raw: ffi::GhosttyFormatter = ptr::null_mut();
        let rc = unsafe {
            ffi::ghostty_formatter_terminal_new(ptr::null(), &mut raw, self.terminal.raw, options)
        };
        if rc != ffi::GhosttyResult_GHOSTTY_SUCCESS {
            return Err(format!("ghostty_formatter_terminal_new failed ({rc})"));
        }
        // The formatter borrows the terminal, which outlives it: it is freed at the end of
        // this function, on every path.
        let formatter = Handle {
            raw,
            free: ffi::ghostty_formatter_free,
        };
        let mut data: *mut u8 = ptr::null_mut();
        let mut len: usize = 0;
        let rc = unsafe {
            ffi::ghostty_formatter_format_alloc(formatter.raw, ptr::null(), &mut data, &mut len)
        };
        if rc != ffi::GhosttyResult_GHOSTTY_SUCCESS {
            return Err(format!("ghostty_formatter_format_alloc failed ({rc})"));
        }
        let bytes = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
        unsafe { ffi::ghostty_free(ptr::null(), data, len) };
        Ok(bytes)
    }

    /// How many rows at the bottom of the active screen the formatter treats as blank.
    fn trailing_blank_rows(&self) -> usize {
        let first = self.scrollback_len();
        (0..self.size.rows as usize)
            .rev()
            .take_while(|&row| {
                (0..self.size.cols).all(|col| {
                    self.grid_ref_at(ScrollbackPos {
                        row: first + row,
                        col,
                    })
                    .is_some_and(|reference| cell_is_blank(&reference))
                })
            })
            .count()
    }

    /// An emulator in the state `encode_snapshot` recorded. The size and the default colors
    /// are the snapshot's, and `scrollback_lines` is the limit from here on. Bytes that are
    /// not a whole snapshot are refused. The format has no compatibility guarantee across
    /// Ghostty commits yet, so a snapshot from another pin may be refused too.
    pub fn decode_snapshot(bytes: &[u8], scrollback_lines: usize) -> Result<Self, String> {
        let decoder = {
            let mut raw: ffi::GhosttySnapshotDecoder = ptr::null_mut();
            let rc = unsafe {
                ffi::ghostty_snapshot_decoder_new_buf(
                    ptr::null(),
                    &mut raw,
                    bytes.as_ptr(),
                    bytes.len(),
                )
            };
            if rc != ffi::GhosttyResult_GHOSTTY_SUCCESS {
                return Err(format!("ghostty_snapshot_decoder_new_buf failed ({rc})"));
            }
            Handle {
                raw,
                free: ffi::ghostty_snapshot_decoder_free,
            }
        };
        // The decoded terminal goes on tracking what the program has not finished, so its
        // screen can be carried across the next upgrade too.
        let limit = CONTINUATION_LIMIT;
        let retain = true;
        let options: [(ffi::GhosttySnapshotDecoderOption, *const c_void); 2] = [
            (
                ffi::GhosttySnapshotDecoderOption_GHOSTTY_SNAPSHOT_DECODER_OPT_MAX_CONTINUATION_BYTES,
                &limit as *const usize as *const c_void,
            ),
            (
                ffi::GhosttySnapshotDecoderOption_GHOSTTY_SNAPSHOT_DECODER_OPT_RETAIN_CONTINUATION,
                &retain as *const bool as *const c_void,
            ),
        ];
        for (option, value) in options {
            let rc = unsafe { ffi::ghostty_snapshot_decoder_set(decoder.raw, option, value) };
            if rc != ffi::GhosttyResult_GHOSTTY_SUCCESS {
                return Err(format!("ghostty_snapshot_decoder_set failed ({rc})"));
            }
        }
        let mut raw_terminal: ffi::GhosttyTerminal = ptr::null_mut();
        let rc = unsafe { ffi::ghostty_snapshot_decoder_decode(decoder.raw, &mut raw_terminal) };
        if rc != ffi::GhosttyResult_GHOSTTY_SUCCESS || raw_terminal.is_null() {
            return Err(format!("the snapshot could not be decoded ({rc})"));
        }
        // The decoder is freed at the end of this function and the terminal is not: the
        // decoder does not own what it returned.
        let terminal = Handle {
            raw: raw_terminal,
            free: ffi::ghostty_terminal_free,
        };
        let dimension = |data: ffi::GhosttyTerminalData| {
            let mut value: u16 = 0;
            let rc = unsafe {
                ffi::ghostty_terminal_get(terminal.raw, data, &mut value as *mut u16 as *mut c_void)
            };
            (rc == ffi::GhosttyResult_GHOSTTY_SUCCESS).then_some(value)
        };
        let size = match (
            dimension(ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_COLS),
            dimension(ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_ROWS),
        ) {
            (Some(cols), Some(rows)) => Size { cols, rows },
            _ => return Err("the decoded terminal did not say its size".into()),
        };
        Self::around(terminal, scrollback_lines, size)
    }

    /// Registers the callbacks on `terminal` and builds the handles that read it. A new
    /// terminal and a decoded one both come through here, so both answer the program the same
    /// way.
    fn around(
        terminal: Handle<ffi::GhosttyTerminal>,
        scrollback_lines: usize,
        size: Size,
    ) -> Result<Self, String> {
        let mut callbacks = Box::new(Callbacks {
            responses: Vec::new(),
            bell: false,
            clipboard: Vec::new(),
        });
        let userdata = &mut *callbacks as *mut Callbacks as *mut c_void;
        let scrollback = scrollback_lines;
        let clipboard_max = CLIPBOARD_MAX_BYTES;
        // Userdata first: every callback below receives it.
        let options: [(ffi::GhosttyTerminalOption, *const c_void); 8] = [
            (
                ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_USERDATA,
                userdata,
            ),
            (
                ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_WRITE_PTY,
                write_pty as *const c_void,
            ),
            (
                ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_BELL,
                bell as *const c_void,
            ),
            (
                ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_DEVICE_ATTRIBUTES,
                device_attributes as *const c_void,
            ),
            (
                ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_XTVERSION,
                xtversion as *const c_void,
            ),
            (
                ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE,
                clipboard_write as *const c_void,
            ),
            // A Kitty clipboard write may otherwise grow to 64 MiB, which no frame can carry
            // to a client. Past the limit libghostty fails the write with EFBIG.
            (
                ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE_MAX_BYTES,
                &clipboard_max as *const usize as *const c_void,
            ),
            (
                ffi::GhosttyTerminalOption_GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES,
                &scrollback as *const usize as *const c_void,
            ),
        ];
        for (option, value) in options {
            unsafe { ffi::ghostty_terminal_set(terminal.raw, option, value) };
        }

        // Each `?` below drops the handles already built.
        Ok(GhosttyEmulator {
            render_state: new_handle(
                "ghostty_render_state_new",
                ffi::ghostty_render_state_new,
                ffi::ghostty_render_state_free,
            )?,
            row_iterator: new_handle(
                "ghostty_render_state_row_iterator_new",
                ffi::ghostty_render_state_row_iterator_new,
                ffi::ghostty_render_state_row_iterator_free,
            )?,
            row_cells: new_handle(
                "ghostty_render_state_row_cells_new",
                ffi::ghostty_render_state_row_cells_new,
                ffi::ghostty_render_state_row_cells_free,
            )?,
            key_encoder: new_handle(
                "ghostty_key_encoder_new",
                ffi::ghostty_key_encoder_new,
                ffi::ghostty_key_encoder_free,
            )?,
            mouse_encoder: new_handle(
                "ghostty_mouse_encoder_new",
                ffi::ghostty_mouse_encoder_new,
                ffi::ghostty_mouse_encoder_free,
            )?,
            terminal,
            callbacks,
            size,
        })
    }

    /// Reads a DEC private or ANSI mode from the terminal.
    fn mode_enabled(&self, m: ffi::GhosttyMode) -> bool {
        let mut config = ffi::GhosttyTerminalModeConfig {
            mode: m,
            value: false,
        };
        let rc = unsafe {
            ffi::ghostty_terminal_get(
                self.terminal.raw,
                ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_MODE,
                &mut config as *mut _ as *mut c_void,
            )
        };
        rc == ffi::GhosttyResult_GHOSTTY_SUCCESS && config.value
    }

    /// Refreshes the render state from the terminal. `cursor` and `snapshot_grid` both read
    /// it, and `cursor` takes `&self`, so the update happens through a raw handle copy.
    fn update_render_state(&self) {
        unsafe { ffi::ghostty_render_state_update(self.render_state.raw, self.terminal.raw) };
    }

    /// Copies a borrowed string property. libghostty owns the bytes and only promises them
    /// until the next mutating terminal call, so they are copied here and now. A zero-length
    /// value means the program never set the property, which is `None` rather than `""`, and
    /// bytes that are not UTF-8 are not a fact domux can report, so they are absent too.
    fn terminal_string(&self, data: ffi::GhosttyTerminalData) -> Option<String> {
        let mut s = ffi::GhosttyString {
            ptr: ptr::null(),
            len: 0,
        };
        let rc = unsafe {
            ffi::ghostty_terminal_get(self.terminal.raw, data, &mut s as *mut _ as *mut c_void)
        };
        if rc != ffi::GhosttyResult_GHOSTTY_SUCCESS || s.ptr.is_null() || s.len == 0 {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(s.ptr, s.len) };
        std::str::from_utf8(bytes).ok().map(str::to_string)
    }

    /// Moves the viewport so `row` (counted from the top of the scrollback) is its first
    /// row, runs `f` on the emulator, and puts the viewport back on the live screen.
    /// libghostty clamps a row past the top of the active area.
    ///
    /// The restore is a guard built before the scroll, so it covers the scroll itself and
    /// every exit from `f`, an unwinding panic included. `snapshot_grid` and `cursor`
    /// therefore always see the live screen.
    ///
    /// The guard is scoped to this function rather than returned. It holds the terminal
    /// handle and no borrow, which is what lets `f` take `&mut self` for the fill, and it is
    /// also what makes it unable to say how long the terminal lives. Handing it to a caller
    /// therefore let the caller drop the emulator first and then run the guard's `Drop`
    /// against a freed handle: that compiled with no warnings under the gate's own clippy
    /// and the process died on signal 11. A closure removes the shape rather than warning
    /// about it - the guard never leaves this frame, so nothing can outlive the terminal,
    /// and there is no way to move the viewport without a scope that puts it back.
    fn with_viewport_at<R>(&mut self, row: usize, f: impl FnOnce(&mut Self) -> R) -> R {
        // The handle is copied out before the closure borrows `self`, so `f` still gets
        // `&mut self` for the fill while the guard lives in `viewport`, where nothing else
        // can build one.
        let raw = self.terminal.raw;
        viewport::scrolled_to(raw, row, || f(self))
    }

    /// True while the alternate screen is the active one. Read from the active screen rather
    /// than from mode 1049 so that a program which switched with 47 or 1047 reports the same.
    fn alt_screen_active(&self) -> bool {
        let mut screen: ffi::GhosttyTerminalScreen =
            ffi::GhosttyTerminalScreen_GHOSTTY_TERMINAL_SCREEN_PRIMARY;
        let rc = unsafe {
            ffi::ghostty_terminal_get(
                self.terminal.raw,
                ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN,
                &mut screen as *mut _ as *mut c_void,
            )
        };
        rc == ffi::GhosttyResult_GHOSTTY_SUCCESS
            && screen == ffi::GhosttyTerminalScreen_GHOSTTY_TERMINAL_SCREEN_ALTERNATE
    }

    /// True while the program has asked to be told about the mouse in any tracking mode: X10
    /// (9), normal (1000), button (1002) or any (1003).
    ///
    /// One question rather than four mode reads, because the four are one decision: whether the
    /// wheel over this pane belongs to the program or to copy mode. Reporting no tracking when
    /// the call fails keeps the wheel with copy mode, which is the answer that still moves
    /// something on the screen.
    fn mouse_tracking_active(&self) -> bool {
        let mut tracking = false;
        let rc = unsafe {
            ffi::ghostty_terminal_get(
                self.terminal.raw,
                ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING,
                &mut tracking as *mut _ as *mut c_void,
            )
        };
        rc == ffi::GhosttyResult_GHOSTTY_SUCCESS && tracking
    }

    /// Resolves a scrollback position to a grid reference. `ScrollbackPos::row` counts from
    /// the top of the scrollback, which is exactly what `GHOSTTY_POINT_TAG_SCREEN` means
    /// ("Full screen including scrollback", `vt/point.h:53`), so the row needs no arithmetic.
    /// `None` when libghostty rejects the point, which callers must prevent by clamping.
    fn grid_ref_at(&self, pos: ScrollbackPos) -> Option<ffi::GhosttyGridRef> {
        let mut value: ffi::GhosttyPointValue = unsafe { std::mem::zeroed() };
        value.coordinate = ffi::GhosttyPointCoordinate {
            x: pos.col,
            y: u32::try_from(pos.row).ok()?,
        };
        let point = ffi::GhosttyPoint {
            tag: ffi::GhosttyPointTag_GHOSTTY_POINT_TAG_SCREEN,
            value,
        };
        let mut out = ffi::GhosttyGridRef {
            size: std::mem::size_of::<ffi::GhosttyGridRef>(),
            ..unsafe { std::mem::zeroed() }
        };
        let rc = unsafe { ffi::ghostty_terminal_grid_ref(self.terminal.raw, point, &mut out) };
        (rc == ffi::GhosttyResult_GHOSTTY_SUCCESS).then_some(out)
    }

    /// One boolean from the row at a scrollback row: the soft-wrap flags. False when the row
    /// cannot be resolved, which stops a walk rather than extending it past what is known.
    fn row_flag(&self, row: usize, data: ffi::GhosttyRowData) -> bool {
        let Some(reference) = self.grid_ref_at(ScrollbackPos { row, col: 0 }) else {
            return false;
        };
        let mut handle: ffi::GhosttyRow = unsafe { std::mem::zeroed() };
        if unsafe { ffi::ghostty_grid_ref_row(&reference, &mut handle) }
            != ffi::GhosttyResult_GHOSTTY_SUCCESS
        {
            return false;
        }
        let mut flag = false;
        let rc =
            unsafe { ffi::ghostty_row_get(handle, data, &mut flag as *mut bool as *mut c_void) };
        rc == ffi::GhosttyResult_GHOSTTY_SUCCESS && flag
    }

    /// Fills `out` with whatever the viewport currently shows. `snapshot_grid` and
    /// `snapshot_grid_at` differ only in where they leave the viewport before calling this.
    fn fill_grid_from_render_state(&mut self, out: &mut Grid) {
        out.resize(self.size);
        out.clear();
        self.update_render_state();
        unsafe {
            let mut colors = ffi::GhosttyRenderStateColors {
                size: std::mem::size_of::<ffi::GhosttyRenderStateColors>(),
                ..std::mem::zeroed()
            };
            ffi::ghostty_render_state_get(
                self.render_state.raw,
                ffi::GhosttyRenderStateData_GHOSTTY_RENDER_STATE_DATA_COLORS,
                &mut colors as *mut _ as *mut c_void,
            );

            // Bind the reusable iterator to this render state, then walk every row.
            if ffi::ghostty_render_state_get(
                self.render_state.raw,
                ffi::GhosttyRenderStateData_GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR,
                &mut self.row_iterator.raw as *mut _ as *mut c_void,
            ) != ffi::GhosttyResult_GHOSTTY_SUCCESS
            {
                return;
            }
            let mut r: u16 = 0;
            while r < self.size.rows
                && ffi::ghostty_render_state_row_iterator_next(self.row_iterator.raw)
            {
                if ffi::ghostty_render_state_row_get(
                    self.row_iterator.raw,
                    ffi::GhosttyRenderStateRowData_GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
                    &mut self.row_cells.raw as *mut _ as *mut c_void,
                ) == ffi::GhosttyResult_GHOSTTY_SUCCESS
                {
                    let mut c: u16 = 0;
                    while c < self.size.cols
                        && ffi::ghostty_render_state_row_cells_next(self.row_cells.raw)
                    {
                        fill_cell(self.row_cells.raw, out.cell_mut(r, c));
                        c += 1;
                    }
                }
                r += 1;
            }
        }
    }
}

impl Emulator for GhosttyEmulator {
    fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        unsafe { ffi::ghostty_terminal_vt_write(self.terminal.raw, bytes.as_ptr(), bytes.len()) };
    }

    fn take_responses(&mut self, out: &mut Vec<u8>) {
        out.append(&mut self.callbacks.responses);
    }

    fn resize(&mut self, size: Size) {
        unsafe { ffi::ghostty_terminal_resize(self.terminal.raw, size.cols, size.rows, 0, 0) };
        self.size = size;
    }

    fn size(&self) -> Size {
        self.size
    }

    fn snapshot_grid(&mut self, out: &mut Grid) {
        self.fill_grid_from_render_state(out);
    }

    fn cursor(&self) -> Cursor {
        self.update_render_state();
        unsafe {
            let mut c = ffi::GhosttyRenderStateCursor {
                size: std::mem::size_of::<ffi::GhosttyRenderStateCursor>(),
                ..std::mem::zeroed()
            };
            if ffi::ghostty_render_state_get(
                self.render_state.raw,
                ffi::GhosttyRenderStateData_GHOSTTY_RENDER_STATE_DATA_CURSOR,
                &mut c as *mut _ as *mut c_void,
            ) != ffi::GhosttyResult_GHOSTTY_SUCCESS
            {
                return Cursor::default();
            }
            let shape = match c.visual_style {
                ffi::GhosttyRenderStateCursorVisualStyle_GHOSTTY_RENDER_STATE_CURSOR_VISUAL_STYLE_UNDERLINE => {
                    CursorShape::Underline
                }
                ffi::GhosttyRenderStateCursorVisualStyle_GHOSTTY_RENDER_STATE_CURSOR_VISUAL_STYLE_BAR => {
                    CursorShape::Bar
                }
                _ => CursorShape::Block,
            };
            let (row, col) = if c.viewport_has_value {
                (c.viewport_y, c.viewport_x)
            } else {
                (0, 0)
            };
            Cursor {
                row,
                col,
                visible: c.visible,
                shape,
                blink: c.blinking,
            }
        }
    }

    fn encode_key(&mut self, key: &KeyEvent, out: &mut Vec<u8>) {
        unsafe {
            ffi::ghostty_key_encoder_setopt_from_terminal(self.key_encoder.raw, self.terminal.raw);
            // `setopt_from_terminal` leaves this false because the terminal cannot know it.
            // domux receives key events the client already decoded, so ALT means alt and
            // must produce the escape prefix on every platform.
            let option_as_alt = ffi::GhosttyOptionAsAlt_GHOSTTY_OPTION_AS_ALT_TRUE;
            ffi::ghostty_key_encoder_setopt(
                self.key_encoder.raw,
                ffi::GhosttyKeyEncoderOption_GHOSTTY_KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT,
                &option_as_alt as *const _ as *const c_void,
            );
            let mut event: ffi::GhosttyKeyEvent = ptr::null_mut();
            if ffi::ghostty_key_event_new(ptr::null(), &mut event)
                != ffi::GhosttyResult_GHOSTTY_SUCCESS
            {
                return;
            }
            ffi::ghostty_key_event_set_action(
                event,
                match key.action {
                    KeyAction::Press => ffi::GhosttyKeyAction_GHOSTTY_KEY_ACTION_PRESS,
                    KeyAction::Repeat => ffi::GhosttyKeyAction_GHOSTTY_KEY_ACTION_REPEAT,
                    KeyAction::Release => ffi::GhosttyKeyAction_GHOSTTY_KEY_ACTION_RELEASE,
                },
            );
            ffi::ghostty_key_event_set_mods(event, mods_to_ghostty(key.mods));
            let (code, text) = key_to_ghostty(key.key);
            ffi::ghostty_key_event_set_key(event, code);
            if !text.is_empty() {
                ffi::ghostty_key_event_set_utf8(
                    event,
                    text.as_ptr() as *const std::os::raw::c_char,
                    text.len(),
                );
            }
            if let Key::Char(ch) = key.key {
                ffi::ghostty_key_event_set_unshifted_codepoint(
                    event,
                    ch.to_lowercase().next().unwrap_or(ch) as u32,
                );
            }
            // Most encodings are a handful of bytes. On GHOSTTY_OUT_OF_SPACE the encoder
            // reports the size it needs in `written`, so retry once at that size rather than
            // dropping the key.
            let mut buf = [0u8; 128];
            let mut written: usize = 0;
            let rc = ffi::ghostty_key_encoder_encode(
                self.key_encoder.raw,
                event,
                buf.as_mut_ptr() as *mut std::os::raw::c_char,
                buf.len(),
                &mut written,
            );
            match rc {
                ffi::GhosttyResult_GHOSTTY_SUCCESS => out.extend_from_slice(&buf[..written]),
                ffi::GhosttyResult_GHOSTTY_OUT_OF_SPACE => {
                    let mut big = vec![0u8; written];
                    let rc = ffi::ghostty_key_encoder_encode(
                        self.key_encoder.raw,
                        event,
                        big.as_mut_ptr() as *mut std::os::raw::c_char,
                        big.len(),
                        &mut written,
                    );
                    if rc == ffi::GhosttyResult_GHOSTTY_SUCCESS {
                        out.extend_from_slice(&big[..written]);
                    }
                }
                _ => {}
            }
            ffi::ghostty_key_event_free(event);
        }
    }

    /// The tracking mode and the report format both come from the terminal itself, so a
    /// program that asked for SGR reports gets SGR and one that asked for none gets nothing.
    /// Nothing here decides whether the program wanted the mouse: `setopt_from_terminal`
    /// carries that, and the encoder writes no bytes when the answer is no tracking.
    ///
    /// The encoder works in pixels because it was written for a renderer that has them. One
    /// cell is one pixel here, which makes a cell coordinate its own surface position and
    /// leaves the mapping the encoder does an identity rather than a second geometry to keep in
    /// step with the layout.
    fn encode_mouse(&mut self, event: &MouseEvent, out: &mut Vec<u8>) {
        unsafe {
            ffi::ghostty_mouse_encoder_setopt_from_terminal(
                self.mouse_encoder.raw,
                self.terminal.raw,
            );
            let size = ffi::GhosttyMouseEncoderSize {
                size: std::mem::size_of::<ffi::GhosttyMouseEncoderSize>(),
                screen_width: self.size.cols as u32,
                screen_height: self.size.rows as u32,
                cell_width: 1,
                cell_height: 1,
                padding_top: 0,
                padding_bottom: 0,
                padding_right: 0,
                padding_left: 0,
            };
            ffi::ghostty_mouse_encoder_setopt(
                self.mouse_encoder.raw,
                ffi::GhosttyMouseEncoderOption_GHOSTTY_MOUSE_ENCODER_OPT_SIZE,
                &size as *const _ as *const c_void,
            );
            // A drag is motion, and motion is only reported at all while a button is down, so
            // the encoder is told a button is held for exactly that case.
            let held = event.action == MouseAction::Drag;
            ffi::ghostty_mouse_encoder_setopt(
                self.mouse_encoder.raw,
                ffi::GhosttyMouseEncoderOption_GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED,
                &held as *const bool as *const c_void,
            );
            let mut raw: ffi::GhosttyMouseEvent = ptr::null_mut();
            if ffi::ghostty_mouse_event_new(ptr::null(), &mut raw)
                != ffi::GhosttyResult_GHOSTTY_SUCCESS
            {
                return;
            }
            ffi::ghostty_mouse_event_set_action(
                raw,
                match event.action {
                    MouseAction::Press => ffi::GhosttyMouseAction_GHOSTTY_MOUSE_ACTION_PRESS,
                    MouseAction::Release => ffi::GhosttyMouseAction_GHOSTTY_MOUSE_ACTION_RELEASE,
                    MouseAction::Drag => ffi::GhosttyMouseAction_GHOSTTY_MOUSE_ACTION_MOTION,
                },
            );
            ffi::ghostty_mouse_event_set_button(raw, button_to_ghostty(event.button));
            ffi::ghostty_mouse_event_set_mods(raw, mods_to_ghostty(event.mods));
            ffi::ghostty_mouse_event_set_position(
                raw,
                ffi::GhosttyMousePosition {
                    x: event.col as f32,
                    y: event.row as f32,
                },
            );
            let mut buf = [0u8; 64];
            let mut written: usize = 0;
            let rc = ffi::ghostty_mouse_encoder_encode(
                self.mouse_encoder.raw,
                raw,
                buf.as_mut_ptr() as *mut std::os::raw::c_char,
                buf.len(),
                &mut written,
            );
            // No retry at a larger size: a mouse report is a dozen bytes and the buffer is 64.
            // A report that did not fit is a vendor bump changing the protocol, which the
            // suite has to fail on rather than paper over.
            if rc == ffi::GhosttyResult_GHOSTTY_SUCCESS {
                out.extend_from_slice(&buf[..written]);
            }
            ffi::ghostty_mouse_event_free(raw);
        }
    }

    fn encode_paste(&self, text: &str, out: &mut Vec<u8>) {
        crate::emulator::wrap_paste(text, self.mode_enabled(MODE_BRACKETED_PASTE), out);
    }

    fn scrollback_len(&self) -> usize {
        let mut rows: usize = 0;
        let rc = unsafe {
            ffi::ghostty_terminal_get(
                self.terminal.raw,
                ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS,
                &mut rows as *mut _ as *mut c_void,
            )
        };
        // The call only fails on a null handle. Reporting no history is the conservative
        // answer: a caller reads fewer rows rather than rows that are not there.
        if rc == ffi::GhosttyResult_GHOSTTY_SUCCESS {
            rows
        } else {
            0
        }
    }

    fn snapshot_grid_at(&mut self, offset_from_bottom: usize, out: &mut Grid) {
        if offset_from_bottom == 0 {
            self.snapshot_grid(out);
            return;
        }
        // The read happens inside the scope, so the viewport returns to the live screen on
        // every exit from it, an unwinding panic in the fill included.
        //
        // `saturating_sub` is the clamp the trait promises: an offset past the oldest line
        // lands on row 0, the top of the scrollback.
        let row = self.scrollback_len().saturating_sub(offset_from_bottom);
        self.with_viewport_at(row, |s| s.fill_grid_from_render_state(out));
    }

    fn logical_line(&self, row: usize) -> (usize, usize) {
        let last = self.scrollback_len() + self.size.rows.max(1) as usize - 1;
        let row = row.min(last);
        let mut first = row;
        // A row that continues the one above it is part of the same line, so walk up while the
        // row is a continuation and down while the row itself wraps into the next.
        while first > 0
            && self.row_flag(
                first,
                ffi::GhosttyRowData_GHOSTTY_ROW_DATA_WRAP_CONTINUATION,
            )
        {
            first -= 1;
        }
        let mut end = row;
        while end < last && self.row_flag(end, ffi::GhosttyRowData_GHOSTTY_ROW_DATA_WRAP) {
            end += 1;
        }
        (first, end)
    }

    fn hyperlink_at(&self, pos: ScrollbackPos) -> Option<String> {
        let cols = self.size.cols;
        if cols == 0 || self.size.rows == 0 {
            return None;
        }
        let last_row = self.scrollback_len() + self.size.rows as usize - 1;
        let reference = self.grid_ref_at(ScrollbackPos {
            row: pos.row.min(last_row),
            col: pos.col.min(cols - 1),
        })?;
        // The two-call shape the header documents: a null buffer asks for the size, and a
        // cell with no hyperlink answers success with a length of zero rather than an error.
        // The reference is an untracked snapshot and nothing between the calls mutates the
        // terminal, so it stays valid for both.
        let mut needed: usize = 0;
        let rc = unsafe {
            ffi::ghostty_grid_ref_hyperlink_uri(
                &reference,
                std::ptr::null_mut(),
                0,
                &mut needed as *mut usize,
            )
        };
        if rc != ffi::GhosttyResult_GHOSTTY_SUCCESS && rc != ffi::GhosttyResult_GHOSTTY_OUT_OF_SPACE
        {
            return None;
        }
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u8; needed];
        let mut written: usize = 0;
        let rc = unsafe {
            ffi::ghostty_grid_ref_hyperlink_uri(
                &reference,
                buf.as_mut_ptr(),
                buf.len(),
                &mut written as *mut usize,
            )
        };
        if rc != ffi::GhosttyResult_GHOSTTY_SUCCESS || written == 0 {
            return None;
        }
        buf.truncate(written.min(buf.len()));
        // A target that is not UTF-8 is dropped rather than repaired. It came from a program
        // over a pipe, and a lossy conversion would hand the opener a different address from
        // the one the program wrote.
        String::from_utf8(buf).ok().filter(|s| !s.is_empty())
    }

    fn text_in_range(&mut self, start: ScrollbackPos, end: ScrollbackPos) -> Option<String> {
        let rows = self.size.rows as usize;
        let cols = self.size.cols;
        if rows == 0 || cols == 0 {
            return None;
        }
        // Rows `0..scrollback_len` are history and the `rows` after them are the screen, so
        // this is the last row that exists. `ghostty_terminal_grid_ref` rejects a point past
        // it, so the clamp the trait promises has to happen before the lookup.
        let last_row = self.scrollback_len() + rows - 1;
        let start = ScrollbackPos {
            row: start.row.min(last_row),
            col: start.col.min(cols - 1),
        };
        let end = ScrollbackPos {
            row: end.row.min(last_row),
            col: end.col.min(cols - 1),
        };
        // A reversed range reads as the forward one. A drag upward or leftward produces
        // exactly that shape, and clamping two different rows onto the last one can reverse
        // the columns of a range that was not reversed as given, so the swap happens after
        // the clamp and covers both.
        let (start, end) = if start > end {
            (end, start)
        } else {
            (start, end)
        };
        let (Some(start_ref), Some(end_ref)) = (self.grid_ref_at(start), self.grid_ref_at(end))
        else {
            return None;
        };

        // Both endpoints are inclusive and `rectangle: false` means a linear selection, which
        // is the reading-order range this method promises.
        let selection = ffi::GhosttySelection {
            size: std::mem::size_of::<ffi::GhosttySelection>(),
            start: start_ref,
            end: end_ref,
            rectangle: false,
        };
        // `unwrap: true` rejoins the rows a soft-wrapped line was drawn as, which is what
        // the trait documents and what ghostty's own clipboard does: a break the writer sent
        // is a line, a break the screen width caused is not. Ruled with copy mode in front of
        // it (task 19): a user who selects a wrapped URL wants one URL back.
        let options = ffi::GhosttyTerminalSelectionFormatOptions {
            size: std::mem::size_of::<ffi::GhosttyTerminalSelectionFormatOptions>(),
            emit: ffi::GhosttyFormatterFormat_GHOSTTY_FORMATTER_FORMAT_PLAIN,
            unwrap: true,
            trim: true,
            selection: &selection,
        };
        // The grid refs are untracked snapshots, valid only until the next mutating terminal
        // call. Nothing below mutates, so they stay valid for both calls: a null buffer asks
        // for the size, then one more call fills it.
        let mut needed: usize = 0;
        let rc = unsafe {
            ffi::ghostty_terminal_selection_format_buf(
                self.terminal.raw,
                options,
                ptr::null_mut(),
                0,
                &mut needed,
            )
        };
        if !matches!(
            rc,
            ffi::GhosttyResult_GHOSTTY_SUCCESS | ffi::GhosttyResult_GHOSTTY_OUT_OF_SPACE
        ) {
            return None;
        }
        // Zero bytes is the answer for a range of blank cells, not a failure to read one.
        if needed == 0 {
            return Some(String::new());
        }
        let mut buf = vec![0u8; needed];
        let mut written: usize = 0;
        let rc = unsafe {
            ffi::ghostty_terminal_selection_format_buf(
                self.terminal.raw,
                options,
                buf.as_mut_ptr(),
                buf.len(),
                &mut written,
            )
        };
        if rc != ffi::GhosttyResult_GHOSTTY_SUCCESS {
            return None;
        }
        buf.truncate(written);
        // Bytes that are not UTF-8 are not a fact domux can report, so they read as absent
        // rather than as the empty text of a range that held nothing.
        String::from_utf8(buf).ok()
    }

    fn title(&self) -> Option<String> {
        self.terminal_string(ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_TITLE)
    }

    fn cwd(&self) -> Option<PathBuf> {
        // libghostty stores the bytes the shell emitted without parsing them (see the
        // pwd_changed callback in vt/terminal.h), so OSC 7's file URL is decoded here. OSC 9
        // and OSC 1337 report a bare path, which is not a file URL and so reads as absent
        // rather than as a guess.
        osc7_path(&self.terminal_string(ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_PWD)?)
    }

    fn take_bell(&mut self) -> bool {
        std::mem::take(&mut self.callbacks.bell)
    }

    fn take_clipboard(&mut self) -> Vec<String> {
        std::mem::take(&mut self.callbacks.clipboard)
    }

    fn mode_active(&self, mode: Mode) -> bool {
        match mode {
            Mode::AltScreen => self.alt_screen_active(),
            Mode::BracketedPaste => self.mode_enabled(MODE_BRACKETED_PASTE),
            Mode::FocusEvents => self.mode_enabled(MODE_FOCUS_EVENT),
            Mode::AppCursor => self.mode_enabled(MODE_APP_CURSOR),
            Mode::MouseTracking => self.mouse_tracking_active(),
            Mode::AlternateScroll => self.mode_enabled(MODE_ALTERNATE_SCROLL),
        }
    }

    fn encode_focus(&self, focused: bool, out: &mut Vec<u8>) {
        if !self.mode_enabled(MODE_FOCUS_EVENT) {
            return;
        }
        let event = if focused {
            ffi::GhosttyFocusEvent_GHOSTTY_FOCUS_GAINED
        } else {
            ffi::GhosttyFocusEvent_GHOSTTY_FOCUS_LOST
        };
        let mut buf = [0u8; 16];
        let mut written: usize = 0;
        let rc = unsafe {
            ffi::ghostty_focus_encode(
                event,
                buf.as_mut_ptr() as *mut std::os::raw::c_char,
                buf.len(),
                &mut written,
            )
        };
        // A non-success result is not retried, GHOSTTY_OUT_OF_SPACE included: CSI I and
        // CSI O are three bytes, so a 16-byte buffer is never too small, and the fallback
        // bytes are the ones the library itself emits (`focus.h:11-13`). Appending them is
        // therefore the same answer, not a guess at one. `get` rather than `&buf[..written]`
        // so that a library that reported more than it wrote appends nothing instead of
        // panicking.
        if rc == ffi::GhosttyResult_GHOSTTY_SUCCESS {
            out.extend_from_slice(buf.get(..written).unwrap_or_default());
        } else {
            out.extend_from_slice(focus_report(focused));
        }
    }
}

/// Returns the viewport to the live screen when it drops. Reading the scrollback is the one
/// operation that moves the viewport, and a read must not leave it moved, so the restore is
/// tied to the scope rather than written out after the read: an unwinding panic in between
/// still runs it.
/// Owns the viewport guard so that nothing outside can build one.
///
/// The guard holds a raw handle and carries no lifetime, so the type cannot state that the
/// terminal outlives it. An earlier version returned the guard from the scroll function and
/// relied on `must_use` to stop a caller discarding it. That caught the discard and missed
/// the real hazard: a caller could keep the guard, drop the emulator, and then run `Drop`
/// against a freed handle. It compiled with no warnings under the gate's own clippy and the
/// process died on signal 11.
///
/// Keeping the type private to this module leaves `scrolled_to` as its only producer, and
/// `scrolled_to` never lets it escape the frame. The guarantee is then the module system's
/// rather than a comment's, which is the difference that failed the first time.
mod viewport {
    use super::ffi;

    /// Scrolls the viewport to `row`, runs `f`, and puts the viewport back on the way out,
    /// including when `f` unwinds. The guard is built before the scroll, so a panic inside
    /// the scroll itself is covered too.
    pub(super) fn scrolled_to<R>(
        terminal: ffi::GhosttyTerminal,
        row: usize,
        f: impl FnOnce() -> R,
    ) -> R {
        let _restore = Restore(terminal);
        // The union is 16 bytes wide and `row` fills 8 of them, so it is zeroed first rather
        // than passing the padding to C uninitialized.
        let mut value: ffi::GhosttyTerminalScrollViewportValue = unsafe { std::mem::zeroed() };
        value.row = row;
        let behavior = ffi::GhosttyTerminalScrollViewport {
            tag: ffi::GhosttyTerminalScrollViewportTag_GHOSTTY_SCROLL_VIEWPORT_ROW,
            value,
        };
        unsafe { ffi::ghostty_terminal_scroll_viewport(terminal, behavior) };
        f()
    }

    struct Restore(ffi::GhosttyTerminal);

    impl Drop for Restore {
        fn drop(&mut self) {
            let behavior = ffi::GhosttyTerminalScrollViewport {
                tag: ffi::GhosttyTerminalScrollViewportTag_GHOSTTY_SCROLL_VIEWPORT_BOTTOM,
                value: unsafe { std::mem::zeroed() },
            };
            unsafe { ffi::ghostty_terminal_scroll_viewport(self.0, behavior) };
        }
    }
}

/// Copies the cell the row cells iterator is positioned on into a domux `Cell`.
///
/// Safety: `cells` must be a live iterator positioned on a cell.
unsafe fn fill_cell(cells: ffi::GhosttyRenderStateRowCells, out: &mut Cell) {
    // The wide state and the compact background-only representation live on the raw cell,
    // not the render-state style.
    let mut raw: ffi::GhosttyCell = 0;
    let mut wide = ffi::GhosttyCellWide_GHOSTTY_CELL_WIDE_NARROW;
    let mut content_bg = None;
    if unsafe {
        ffi::ghostty_render_state_row_cells_get(
            cells,
            ffi::GhosttyRenderStateRowCellsData_GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW,
            &mut raw as *mut _ as *mut c_void,
        )
    } == ffi::GhosttyResult_GHOSTTY_SUCCESS
    {
        unsafe {
            ffi::ghostty_cell_get(
                raw,
                ffi::GhosttyCellData_GHOSTTY_CELL_DATA_WIDE,
                &mut wide as *mut _ as *mut c_void,
            )
        };
        content_bg = background_from_content(raw);
    }
    out.width = match wide {
        ffi::GhosttyCellWide_GHOSTTY_CELL_WIDE_WIDE => 2,
        ffi::GhosttyCellWide_GHOSTTY_CELL_WIDE_SPACER_TAIL
        | ffi::GhosttyCellWide_GHOSTTY_CELL_WIDE_SPACER_HEAD => 0,
        _ => 1,
    };

    out.text.clear();
    if out.width > 0 {
        let mut len: u32 = 0;
        unsafe {
            ffi::ghostty_render_state_row_cells_get(
                cells,
                ffi::GhosttyRenderStateRowCellsData_GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_LEN,
                &mut len as *mut _ as *mut c_void,
            )
        };
        if len > 0 {
            // GRAPHEMES_BUF writes exactly `len` codepoints, so the buffer must hold all of
            // them. A fixed-size array would be overrun by a cluster with many combining
            // marks, so anything longer than the common case goes on the heap.
            let len = len as usize;
            let mut stack = [0u32; 16];
            let mut spill = Vec::new();
            let cps: &mut [u32] = if len <= stack.len() {
                &mut stack[..len]
            } else {
                spill.resize(len, 0u32);
                &mut spill
            };
            if unsafe {
                ffi::ghostty_render_state_row_cells_get(
                    cells,
                    ffi::GhosttyRenderStateRowCellsData_GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_BUF,
                    cps.as_mut_ptr() as *mut c_void,
                )
            } == ffi::GhosttyResult_GHOSTTY_SUCCESS
            {
                for &cp in cps.iter() {
                    if let Some(ch) = char::from_u32(cp) {
                        out.text.push(ch);
                    }
                }
            }
        }
        if out.text.is_empty() {
            out.text.push(' ');
        }
    }

    let mut style = ffi::GhosttyStyle {
        size: std::mem::size_of::<ffi::GhosttyStyle>(),
        ..unsafe { std::mem::zeroed() }
    };
    if unsafe {
        ffi::ghostty_render_state_row_cells_get(
            cells,
            ffi::GhosttyRenderStateRowCellsData_GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE,
            &mut style as *mut _ as *mut c_void,
        )
    } == ffi::GhosttyResult_GHOSTTY_SUCCESS
    {
        out.fg = color_from(style.fg_color);
        out.bg = color_from(style.bg_color);
        out.underline_color = match color_from(style.underline_color) {
            Color::Default => None,
            other => Some(other),
        };
        out.attrs = attrs_from(&style);
    } else {
        out.fg = Color::Default;
        out.bg = Color::Default;
        out.underline_color = None;
        out.attrs = Attrs::empty();
    }
    if let Some(bg) = content_bg {
        out.bg = bg;
    }
}

/// Whether the cell is one the VT formatter leaves out at the end of a screen: no text and no
/// styling. A cell that only an erase gave a background colour is blank to the formatter too.
fn cell_is_blank(reference: &ffi::GhosttyGridRef) -> bool {
    let mut cell: ffi::GhosttyCell = 0;
    if unsafe { ffi::ghostty_grid_ref_cell(reference, &mut cell) }
        != ffi::GhosttyResult_GHOSTTY_SUCCESS
    {
        return false;
    }
    let flag = |data: ffi::GhosttyCellData| {
        let mut value = false;
        unsafe { ffi::ghostty_cell_get(cell, data, &mut value as *mut bool as *mut c_void) };
        value
    };
    !flag(ffi::GhosttyCellData_GHOSTTY_CELL_DATA_HAS_TEXT)
        && !flag(ffi::GhosttyCellData_GHOSTTY_CELL_DATA_HAS_STYLING)
}

/// Reads the background Ghostty stores directly in a blank cell after an erase. Text cells
/// keep their background in the style table, but background-only cells use this compact form.
fn background_from_content(cell: ffi::GhosttyCell) -> Option<Color> {
    let mut tag = ffi::GhosttyCellContentTag_GHOSTTY_CELL_CONTENT_CODEPOINT;
    if unsafe {
        ffi::ghostty_cell_get(
            cell,
            ffi::GhosttyCellData_GHOSTTY_CELL_DATA_CONTENT_TAG,
            &mut tag as *mut _ as *mut c_void,
        )
    } != ffi::GhosttyResult_GHOSTTY_SUCCESS
    {
        return None;
    }
    match tag {
        ffi::GhosttyCellContentTag_GHOSTTY_CELL_CONTENT_BG_COLOR_PALETTE => {
            let mut index: ffi::GhosttyColorPaletteIndex = 0;
            (unsafe {
                ffi::ghostty_cell_get(
                    cell,
                    ffi::GhosttyCellData_GHOSTTY_CELL_DATA_COLOR_PALETTE,
                    &mut index as *mut _ as *mut c_void,
                )
            } == ffi::GhosttyResult_GHOSTTY_SUCCESS)
                .then_some(Color::Indexed(index))
        }
        ffi::GhosttyCellContentTag_GHOSTTY_CELL_CONTENT_BG_COLOR_RGB => {
            let mut rgb = ffi::GhosttyColorRgb { r: 0, g: 0, b: 0 };
            (unsafe {
                ffi::ghostty_cell_get(
                    cell,
                    ffi::GhosttyCellData_GHOSTTY_CELL_DATA_COLOR_RGB,
                    &mut rgb as *mut _ as *mut c_void,
                )
            } == ffi::GhosttyResult_GHOSTTY_SUCCESS)
                .then_some(Color::Rgb(Rgb {
                    r: rgb.r,
                    g: rgb.g,
                    b: rgb.b,
                }))
        }
        _ => None,
    }
}

fn color_from(c: ffi::GhosttyStyleColor) -> Color {
    unsafe {
        match c.tag {
            ffi::GhosttyStyleColorTag_GHOSTTY_STYLE_COLOR_PALETTE => {
                Color::Indexed(c.value.palette)
            }
            ffi::GhosttyStyleColorTag_GHOSTTY_STYLE_COLOR_RGB => {
                let v = c.value.rgb;
                Color::Rgb(Rgb {
                    r: v.r,
                    g: v.g,
                    b: v.b,
                })
            }
            _ => Color::Default,
        }
    }
}

fn attrs_from(style: &ffi::GhosttyStyle) -> Attrs {
    let mut a = Attrs::empty();
    if style.bold {
        a |= Attrs::BOLD;
    }
    if style.faint {
        a |= Attrs::DIM;
    }
    if style.italic {
        a |= Attrs::ITALIC;
    }
    if style.blink {
        a |= Attrs::BLINK;
    }
    if style.inverse {
        a |= Attrs::INVERSE;
    }
    if style.invisible {
        a |= Attrs::INVISIBLE;
    }
    if style.strikethrough {
        a |= Attrs::STRIKETHROUGH;
    }
    if style.overline {
        a |= Attrs::OVERLINE;
    }
    a |= match style.underline {
        ffi::GhosttySgrUnderline_GHOSTTY_SGR_UNDERLINE_SINGLE => Attrs::UNDERLINE,
        ffi::GhosttySgrUnderline_GHOSTTY_SGR_UNDERLINE_DOUBLE => Attrs::DOUBLE_UNDERLINE,
        ffi::GhosttySgrUnderline_GHOSTTY_SGR_UNDERLINE_CURLY => Attrs::CURLY_UNDERLINE,
        ffi::GhosttySgrUnderline_GHOSTTY_SGR_UNDERLINE_DOTTED => Attrs::DOTTED_UNDERLINE,
        ffi::GhosttySgrUnderline_GHOSTTY_SGR_UNDERLINE_DASHED => Attrs::DASHED_UNDERLINE,
        _ => Attrs::empty(),
    };
    a
}

fn mods_to_ghostty(m: Mods) -> ffi::GhosttyMods {
    // The GHOSTTY_MODS_* constants come through bindgen as u32; the field is u16.
    let mut out: ffi::GhosttyMods = 0;
    if m.contains(Mods::SHIFT) {
        out |= ffi::GHOSTTY_MODS_SHIFT as ffi::GhosttyMods;
    }
    if m.contains(Mods::CTRL) {
        out |= ffi::GHOSTTY_MODS_CTRL as ffi::GhosttyMods;
    }
    if m.contains(Mods::ALT) {
        out |= ffi::GHOSTTY_MODS_ALT as ffi::GhosttyMods;
    }
    if m.contains(Mods::SUPER) {
        out |= ffi::GHOSTTY_MODS_SUPER as ffi::GhosttyMods;
    }
    out
}

/// The wheel is buttons four and five in every mouse protocol, which is what Ghostty's
/// encoder turns into report codes 64 and 65.
fn button_to_ghostty(b: MouseButton) -> ffi::GhosttyMouseButton {
    match b {
        MouseButton::Left => ffi::GhosttyMouseButton_GHOSTTY_MOUSE_BUTTON_LEFT,
        MouseButton::Middle => ffi::GhosttyMouseButton_GHOSTTY_MOUSE_BUTTON_MIDDLE,
        MouseButton::Right => ffi::GhosttyMouseButton_GHOSTTY_MOUSE_BUTTON_RIGHT,
        MouseButton::WheelUp => ffi::GhosttyMouseButton_GHOSTTY_MOUSE_BUTTON_FOUR,
        MouseButton::WheelDown => ffi::GhosttyMouseButton_GHOSTTY_MOUSE_BUTTON_FIVE,
    }
}

/// Maps a logical key to Ghostty's physical key code plus the text it produces. Letters,
/// digits, and ASCII punctuation map by their unshifted US-layout key; other characters have
/// no physical key and are sent as text only.
fn key_to_ghostty(key: Key) -> (ffi::GhosttyKey, String) {
    use ffi::*;
    match key {
        Key::Char(c) => {
            let code = match c.to_ascii_lowercase() {
                'a' => GhosttyKey_GHOSTTY_KEY_A,
                'b' => GhosttyKey_GHOSTTY_KEY_B,
                'c' => GhosttyKey_GHOSTTY_KEY_C,
                'd' => GhosttyKey_GHOSTTY_KEY_D,
                'e' => GhosttyKey_GHOSTTY_KEY_E,
                'f' => GhosttyKey_GHOSTTY_KEY_F,
                'g' => GhosttyKey_GHOSTTY_KEY_G,
                'h' => GhosttyKey_GHOSTTY_KEY_H,
                'i' => GhosttyKey_GHOSTTY_KEY_I,
                'j' => GhosttyKey_GHOSTTY_KEY_J,
                'k' => GhosttyKey_GHOSTTY_KEY_K,
                'l' => GhosttyKey_GHOSTTY_KEY_L,
                'm' => GhosttyKey_GHOSTTY_KEY_M,
                'n' => GhosttyKey_GHOSTTY_KEY_N,
                'o' => GhosttyKey_GHOSTTY_KEY_O,
                'p' => GhosttyKey_GHOSTTY_KEY_P,
                'q' => GhosttyKey_GHOSTTY_KEY_Q,
                'r' => GhosttyKey_GHOSTTY_KEY_R,
                's' => GhosttyKey_GHOSTTY_KEY_S,
                't' => GhosttyKey_GHOSTTY_KEY_T,
                'u' => GhosttyKey_GHOSTTY_KEY_U,
                'v' => GhosttyKey_GHOSTTY_KEY_V,
                'w' => GhosttyKey_GHOSTTY_KEY_W,
                'x' => GhosttyKey_GHOSTTY_KEY_X,
                'y' => GhosttyKey_GHOSTTY_KEY_Y,
                'z' => GhosttyKey_GHOSTTY_KEY_Z,
                '0' | ')' => GhosttyKey_GHOSTTY_KEY_DIGIT_0,
                '1' | '!' => GhosttyKey_GHOSTTY_KEY_DIGIT_1,
                '2' | '@' => GhosttyKey_GHOSTTY_KEY_DIGIT_2,
                '3' | '#' => GhosttyKey_GHOSTTY_KEY_DIGIT_3,
                '4' | '$' => GhosttyKey_GHOSTTY_KEY_DIGIT_4,
                '5' | '%' => GhosttyKey_GHOSTTY_KEY_DIGIT_5,
                '6' | '^' => GhosttyKey_GHOSTTY_KEY_DIGIT_6,
                '7' | '&' => GhosttyKey_GHOSTTY_KEY_DIGIT_7,
                '8' | '*' => GhosttyKey_GHOSTTY_KEY_DIGIT_8,
                '9' | '(' => GhosttyKey_GHOSTTY_KEY_DIGIT_9,
                ' ' => GhosttyKey_GHOSTTY_KEY_SPACE,
                '-' | '_' => GhosttyKey_GHOSTTY_KEY_MINUS,
                '=' | '+' => GhosttyKey_GHOSTTY_KEY_EQUAL,
                '[' | '{' => GhosttyKey_GHOSTTY_KEY_BRACKET_LEFT,
                ']' | '}' => GhosttyKey_GHOSTTY_KEY_BRACKET_RIGHT,
                '\\' | '|' => GhosttyKey_GHOSTTY_KEY_BACKSLASH,
                ';' | ':' => GhosttyKey_GHOSTTY_KEY_SEMICOLON,
                '\'' | '"' => GhosttyKey_GHOSTTY_KEY_QUOTE,
                ',' | '<' => GhosttyKey_GHOSTTY_KEY_COMMA,
                '.' | '>' => GhosttyKey_GHOSTTY_KEY_PERIOD,
                '/' | '?' => GhosttyKey_GHOSTTY_KEY_SLASH,
                '`' | '~' => GhosttyKey_GHOSTTY_KEY_BACKQUOTE,
                _ => GhosttyKey_GHOSTTY_KEY_UNIDENTIFIED,
            };
            (code, c.to_string())
        }
        // Enter, tab, backspace, and escape carry no text: the encoder skips its PC-style
        // function key table whenever an event has utf8, and produces the control byte
        // itself. Ghostty's own encoder tests pass an empty utf8 for these keys.
        Key::Enter => (GhosttyKey_GHOSTTY_KEY_ENTER, String::new()),
        Key::Tab => (GhosttyKey_GHOSTTY_KEY_TAB, String::new()),
        Key::Backspace => (GhosttyKey_GHOSTTY_KEY_BACKSPACE, String::new()),
        Key::Escape => (GhosttyKey_GHOSTTY_KEY_ESCAPE, String::new()),
        Key::Up => (GhosttyKey_GHOSTTY_KEY_ARROW_UP, String::new()),
        Key::Down => (GhosttyKey_GHOSTTY_KEY_ARROW_DOWN, String::new()),
        Key::Left => (GhosttyKey_GHOSTTY_KEY_ARROW_LEFT, String::new()),
        Key::Right => (GhosttyKey_GHOSTTY_KEY_ARROW_RIGHT, String::new()),
        Key::Home => (GhosttyKey_GHOSTTY_KEY_HOME, String::new()),
        Key::End => (GhosttyKey_GHOSTTY_KEY_END, String::new()),
        Key::PageUp => (GhosttyKey_GHOSTTY_KEY_PAGE_UP, String::new()),
        Key::PageDown => (GhosttyKey_GHOSTTY_KEY_PAGE_DOWN, String::new()),
        Key::Insert => (GhosttyKey_GHOSTTY_KEY_INSERT, String::new()),
        Key::Delete => (GhosttyKey_GHOSTTY_KEY_DELETE, String::new()),
        Key::F(n) => (
            match n {
                1 => GhosttyKey_GHOSTTY_KEY_F1,
                2 => GhosttyKey_GHOSTTY_KEY_F2,
                3 => GhosttyKey_GHOSTTY_KEY_F3,
                4 => GhosttyKey_GHOSTTY_KEY_F4,
                5 => GhosttyKey_GHOSTTY_KEY_F5,
                6 => GhosttyKey_GHOSTTY_KEY_F6,
                7 => GhosttyKey_GHOSTTY_KEY_F7,
                8 => GhosttyKey_GHOSTTY_KEY_F8,
                9 => GhosttyKey_GHOSTTY_KEY_F9,
                10 => GhosttyKey_GHOSTTY_KEY_F10,
                11 => GhosttyKey_GHOSTTY_KEY_F11,
                _ => GhosttyKey_GHOSTTY_KEY_F12,
            },
            String::new(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{ffi, GhosttyEmulator};
    use crate::emulator::{Emulator, EmulatorConfig};
    use crate::types::{Grid, Rgb, Size};

    #[test]
    fn library_links_and_reports_a_codepoint_width() {
        // One call through the static library proves the Zig build and link flags.
        let w = unsafe { ffi::ghostty_unicode_codepoint_width('漢' as u32) };
        assert_eq!(w, 2);
    }

    fn make(cols: u16, rows: u16) -> GhosttyEmulator {
        GhosttyEmulator::new(EmulatorConfig {
            size: Size { cols, rows },
            scrollback_lines: 100,
            default_fg: Rgb {
                r: 0xcd,
                g: 0xd6,
                b: 0xf4,
            },
            default_bg: Rgb {
                r: 0x1e,
                g: 0x1e,
                b: 0x2e,
            },
        })
        .expect("ghostty emulator")
    }

    fn row_text(g: &Grid, row: u16) -> String {
        g.row(row)
            .iter()
            .filter(|c| c.width > 0)
            .map(|c| c.text.as_str())
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    /// What the closure shape buys cannot be asserted directly. The escape it prevents is a
    /// compile error now, and a compile-fail test cannot state it here: `with_viewport_at`
    /// and `ViewportRestore` are private to this module, so a file compiled against the
    /// crate could not name either one, and the workspace has no compile-fail harness to add
    /// one to. The form that returned the guard let a caller in this module write
    /// `let g = e.scroll_viewport_to_row(0); drop(e); drop(g);`, which built with no warnings
    /// under `cargo clippy --all-targets -- -D warnings` and then died on signal 11, because
    /// dropping the emulator frees the terminal the guard still points at.
    ///
    /// What stays observable is the coverage the guard exists for, and the scope has to keep
    /// it: the restore is built before the scroll and runs on every exit from the read. This
    /// pins the unwinding exit. Putting the viewport back with a plain call after the read
    /// instead of with the guard leaves it on the scrollback here.
    #[test]
    fn viewport_returns_to_the_live_screen_when_the_read_panics() {
        let mut e = make(10, 3);
        for i in 0..6 {
            e.feed(format!("line{i}\r\n").as_bytes());
        }
        // Six lines through three rows leaves line0 to line3 in the scrollback, so an offset
        // of 4 puts the viewport on its top row.
        let row = e.scrollback_len().saturating_sub(4);
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            e.with_viewport_at(row, |_| panic!("the read failed"));
        }));
        std::panic::set_hook(hook);
        assert!(read.is_err(), "the read has to have panicked");

        let mut g = Grid::new(e.size());
        e.snapshot_grid(&mut g);
        assert_eq!(
            row_text(&g, 0),
            "line4",
            "the panic unwound out of the read and the guard still put the viewport back"
        );
        assert_eq!(row_text(&g, 1), "line5");
    }
}
