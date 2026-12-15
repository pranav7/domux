//! The link's wire format (decision 0069). A frame is a big-endian `u32` length of what
//! follows, a `u8` type and the body. Bodies that describe things are JSON. Pane bytes are raw:
//! a `u8` id length, the machine's pane id, then the bytes. `FromMachine` and `FromLocal` share
//! one encoder and one decoder through `Frame`.
//!
//! `LINK_VERSION` is its own number, apart from `PROTOCOL_VERSION`. A message of a type this
//! build does not know is skipped, so a newer peer can add one without a version bump, and a
//! change that an older peer cannot read bumps `LINK_VERSION`.

use super::tree::Tree;
use crate::api::Response;
use crate::image::{Image, ImageFormat};
use crate::proto::{ProtoError, MAX_FRAME};
use crate::theme::answers::TerminalColors;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const LINK_VERSION: u32 = 1;

/// A machine that names this runs `project.rename` (decision 0072).
pub const PROJECT_RENAME: &str = "project.rename";

/// A machine that names this reads a `project.add` path that starts with `~` against its own
/// home (decision 0072).
pub const PROJECT_ADD_HOME: &str = "project.add.home";

/// A machine that names this reads `FromLocal::PasteImages`: it saves the images and pastes
/// their paths into the pane (decision 0074).
pub const PASTE_IMAGES: &str = "pane.paste_images";

/// A machine that names this runs `workspace.worktree`: a workspace takes on a worktree of its
/// project (decision 0077).
pub const WORKSPACE_WORKTREE: &str = "workspace.worktree";

/// A machine that names this runs `agent.rename` (decision 0078).
pub const AGENT_RENAME: &str = "agent.rename";

/// What this build can do beyond `LINK_VERSION`, named in the hello. A call that needs one is
/// refused before it is sent to a machine whose hello did not name it, so a capability is
/// listed here only once this build does what it names.
pub const LINK_CAPABILITIES: &[&str] = &[
    PROJECT_RENAME,
    PROJECT_ADD_HOME,
    PASTE_IMAGES,
    WORKSPACE_WORKTREE,
    AGENT_RENAME,
];

pub const MAX_LINK_FRAME: u32 = 64 * 1024 * 1024;

/// How often the local side sends `FromLocal::Keepalive`, so the machine can tell a link whose
/// other end is gone from one that has nothing to say.
pub const KEEPALIVE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);

/// How long the machine waits for a frame, on a link that has sent a keepalive, before it closes
/// the link: three keepalives missed. A link from a build that sends none is never timed out,
/// because nothing tells its silence from a vanished peer.
pub const KEEPALIVE_SILENCE: std::time::Duration = std::time::Duration::from_secs(45);

const _: () = assert!(
    MAX_LINK_FRAME == MAX_FRAME,
    "the error a too large link frame raises names MAX_FRAME, so the two limits stay equal"
);

/// The first message each way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkHello {
    /// `domux_core::VERSION` of the sender.
    pub version: String,
    pub link: u32,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

impl LinkHello {
    /// Whether the sender said it can do `capability`.
    pub fn can(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|c| c == capability)
    }

    pub fn ours() -> LinkHello {
        LinkHello {
            version: crate::VERSION.to_string(),
            link: LINK_VERSION,
            capabilities: LINK_CAPABILITIES.iter().map(|c| c.to_string()).collect(),
        }
    }
}

/// A control API request for the machine's handler. `seq` pairs it with its reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkCall {
    pub seq: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// The control API's own response, so the error shape is the API's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkReply {
    pub seq: u64,
    pub response: Response,
}

/// Start sending a pane's screen and output, for a view of this size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watch {
    pub pane: String,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneSize {
    pub pane: String,
    pub cols: u16,
    pub rows: u16,
}

/// The size of the area a tab's layout is laid out in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabArea {
    pub tab: String,
    pub cols: u16,
    pub rows: u16,
}

/// The local view focused a pane; `seq` orders it against calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub seq: u64,
    pub pane: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusDir {
    Left,
    Right,
    Up,
    Down,
    Last,
}

/// A program in a watched pane asked to move the focus out of itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusRequest {
    pub pane: String,
    pub dir: FocusDir,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FromMachine {
    Hello(LinkHello),
    Tree(Tree),
    /// The pane's screen as Ghostty's formatter wrote it.
    Screen {
        pane: String,
        bytes: Vec<u8>,
    },
    /// The pane's raw output after the screen.
    Output {
        pane: String,
        bytes: Vec<u8>,
    },
    FocusRequest(FocusRequest),
    Reply(LinkReply),
}

#[derive(Debug, Clone, PartialEq)]
pub enum FromLocal {
    Hello(LinkHello),
    Call(LinkCall),
    Watch(Watch),
    Unwatch {
        pane: String,
    },
    Input {
        pane: String,
        bytes: Vec<u8>,
    },
    Resize(PaneSize),
    Area(TabArea),
    Seen(Seen),
    Colours(TerminalColors),
    /// Nothing but that the local side is still there, every `KEEPALIVE_INTERVAL`. An older
    /// machine skips it as a type it does not know, so it needs no new link version.
    Keepalive,
    /// Images the person pasted into the pane: the machine saves each one and pastes their
    /// paths. Sent only to a machine whose hello names `PASTE_IMAGES` (decision 0074).
    PasteImages {
        pane: String,
        images: Vec<Image>,
    },
}

/// A message that is a frame: its type byte, its body, and the way back.
pub trait Frame: Sized {
    fn kind(&self) -> u8;
    fn body(&self) -> Result<Vec<u8>, ProtoError>;
    /// The message of this type and body, or `None` for a type this side does not know.
    fn from_frame(kind: u8, body: &[u8]) -> Result<Option<Self>, ProtoError>;
}

fn json<T: Serialize>(value: &T) -> Result<Vec<u8>, ProtoError> {
    serde_json::to_vec(value).map_err(|e| ProtoError::Decode(e.to_string()))
}

fn from_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, ProtoError> {
    serde_json::from_slice(body).map_err(|e| ProtoError::Decode(e.to_string()))
}

/// The body of a pane's raw bytes: a `u8` id length, the id, then the bytes.
fn pane_body(pane: &str, bytes: &[u8]) -> Result<Vec<u8>, ProtoError> {
    let len = u8::try_from(pane.len())
        .map_err(|_| ProtoError::Decode(format!("pane id of {} bytes is too long", pane.len())))?;
    let mut out = Vec::with_capacity(1 + pane.len() + bytes.len());
    out.push(len);
    out.extend_from_slice(pane.as_bytes());
    out.extend_from_slice(bytes);
    Ok(out)
}

fn split_pane_body(body: &[u8]) -> Result<(String, Vec<u8>), ProtoError> {
    let short = || ProtoError::Decode("pane bytes frame is shorter than its id".to_string());
    let (&len, rest) = body.split_first().ok_or_else(short)?;
    let (id, bytes) = rest.split_at_checked(len as usize).ok_or_else(short)?;
    let id = std::str::from_utf8(id)
        .map_err(|_| ProtoError::Decode("pane id is not text".to_string()))?;
    Ok((id.to_string(), bytes.to_vec()))
}

/// The images of a paste as bytes: for each, a `u8` format, a big-endian `u32` length and the
/// image. Raw rather than JSON, which would write each byte as a number.
fn images_body(images: &[Image]) -> Vec<u8> {
    let mut out = Vec::with_capacity(images.iter().map(|i| i.bytes.len() + 5).sum());
    for image in images {
        out.push(format_code(image.format));
        out.extend_from_slice(&(image.bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(&image.bytes);
    }
    out
}

fn split_images_body(mut body: &[u8]) -> Result<Vec<Image>, ProtoError> {
    let short = || ProtoError::Decode("image frame is shorter than its lengths".to_string());
    let mut images = Vec::new();
    while let Some((&code, rest)) = body.split_first() {
        let format = ImageFormat::ALL
            .into_iter()
            .find(|f| format_code(*f) == code)
            .ok_or_else(|| ProtoError::Decode(format!("image format {code} is not known")))?;
        let (len, rest) = rest.split_at_checked(4).ok_or_else(short)?;
        let len = u32::from_be_bytes([len[0], len[1], len[2], len[3]]) as usize;
        let (bytes, rest) = rest.split_at_checked(len).ok_or_else(short)?;
        images.push(Image {
            format,
            bytes: bytes.to_vec(),
        });
        body = rest;
    }
    Ok(images)
}

fn format_code(format: ImageFormat) -> u8 {
    match format {
        ImageFormat::Png => 1,
        ImageFormat::Jpeg => 2,
        ImageFormat::Gif => 3,
        ImageFormat::Webp => 4,
    }
}

#[derive(Serialize, Deserialize)]
struct PaneOnly {
    pane: String,
}

impl FromMachine {
    /// The type byte of a tree, which the local side reads on its own: a tree that does not
    /// read is skipped and the copy kept, where any other frame that does not read ends the
    /// link.
    pub const TREE_KIND: u8 = 0x10;
}

impl Frame for FromMachine {
    fn kind(&self) -> u8 {
        match self {
            FromMachine::Hello(_) => 0x01,
            FromMachine::Tree(_) => FromMachine::TREE_KIND,
            FromMachine::Screen { .. } => 0x11,
            FromMachine::Output { .. } => 0x12,
            FromMachine::FocusRequest(_) => 0x13,
            FromMachine::Reply(_) => 0x14,
        }
    }

    fn body(&self) -> Result<Vec<u8>, ProtoError> {
        match self {
            FromMachine::Hello(m) => json(m),
            FromMachine::Tree(m) => json(m),
            FromMachine::Screen { pane, bytes } | FromMachine::Output { pane, bytes } => {
                pane_body(pane, bytes)
            }
            FromMachine::FocusRequest(m) => json(m),
            FromMachine::Reply(m) => json(m),
        }
    }

    fn from_frame(kind: u8, body: &[u8]) -> Result<Option<Self>, ProtoError> {
        Ok(Some(match kind {
            0x01 => FromMachine::Hello(from_json(body)?),
            FromMachine::TREE_KIND => FromMachine::Tree(from_json(body)?),
            0x11 => {
                let (pane, bytes) = split_pane_body(body)?;
                FromMachine::Screen { pane, bytes }
            }
            0x12 => {
                let (pane, bytes) = split_pane_body(body)?;
                FromMachine::Output { pane, bytes }
            }
            0x13 => FromMachine::FocusRequest(from_json(body)?),
            0x14 => FromMachine::Reply(from_json(body)?),
            _ => return Ok(None),
        }))
    }
}

impl Frame for FromLocal {
    fn kind(&self) -> u8 {
        match self {
            FromLocal::Hello(_) => 0x01,
            FromLocal::Call(_) => 0x20,
            FromLocal::Watch(_) => 0x21,
            FromLocal::Unwatch { .. } => 0x22,
            FromLocal::Input { .. } => 0x23,
            FromLocal::Resize(_) => 0x24,
            FromLocal::Area(_) => 0x25,
            FromLocal::Seen(_) => 0x26,
            FromLocal::Colours(_) => 0x27,
            FromLocal::Keepalive => 0x28,
            FromLocal::PasteImages { .. } => 0x29,
        }
    }

    fn body(&self) -> Result<Vec<u8>, ProtoError> {
        match self {
            FromLocal::Hello(m) => json(m),
            FromLocal::Call(m) => json(m),
            FromLocal::Watch(m) => json(m),
            FromLocal::Unwatch { pane } => json(&PaneOnly { pane: pane.clone() }),
            FromLocal::Input { pane, bytes } => pane_body(pane, bytes),
            FromLocal::Resize(m) => json(m),
            FromLocal::Area(m) => json(m),
            FromLocal::Seen(m) => json(m),
            FromLocal::Colours(m) => json(m),
            FromLocal::Keepalive => Ok(Vec::new()),
            FromLocal::PasteImages { pane, images } => pane_body(pane, &images_body(images)),
        }
    }

    fn from_frame(kind: u8, body: &[u8]) -> Result<Option<Self>, ProtoError> {
        Ok(Some(match kind {
            0x01 => FromLocal::Hello(from_json(body)?),
            0x20 => FromLocal::Call(from_json(body)?),
            0x21 => FromLocal::Watch(from_json(body)?),
            0x22 => FromLocal::Unwatch {
                pane: from_json::<PaneOnly>(body)?.pane,
            },
            0x23 => {
                let (pane, bytes) = split_pane_body(body)?;
                FromLocal::Input { pane, bytes }
            }
            0x24 => FromLocal::Resize(from_json(body)?),
            0x25 => FromLocal::Area(from_json(body)?),
            0x26 => FromLocal::Seen(from_json(body)?),
            0x27 => FromLocal::Colours(from_json(body)?),
            0x28 => FromLocal::Keepalive,
            0x29 => {
                let (pane, bytes) = split_pane_body(body)?;
                FromLocal::PasteImages {
                    pane,
                    images: split_images_body(&bytes)?,
                }
            }
            _ => return Ok(None),
        }))
    }
}

/// The 4-byte big-endian length prefix for a frame of a type byte and `body_len` bytes, or
/// `FrameTooLarge` when the decoder would refuse it. Split out from `encode` so the limit is
/// testable without allocating a frame that size.
fn length_prefix(body_len: usize) -> Result<[u8; 4], ProtoError> {
    let len = body_len.saturating_add(1);
    if len > MAX_LINK_FRAME as usize {
        return Err(ProtoError::FrameTooLarge(
            u32::try_from(len).unwrap_or(u32::MAX),
        ));
    }
    Ok((len as u32).to_be_bytes())
}

/// A message as a frame. Fails rather than emit one the peer's decoder would refuse.
pub fn encode<M: Frame>(msg: &M) -> Result<Vec<u8>, ProtoError> {
    let body = msg.body()?;
    let prefix = length_prefix(body.len())?;
    let mut out = Vec::with_capacity(body.len() + 5);
    out.extend_from_slice(&prefix);
    out.push(msg.kind());
    out.extend_from_slice(&body);
    Ok(out)
}

/// One decoded frame: a message, or the type byte of a frame this build skipped.
#[derive(Debug, Clone, PartialEq)]
pub enum Decoded<M> {
    Message(M),
    Unknown(u8),
}

/// Accumulates bytes and yields whole frames.
#[derive(Debug, Default)]
pub struct LinkDecoder {
    buf: Vec<u8>,
}

impl LinkDecoder {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next whole frame, or `Ok(None)` when the buffer does not hold one yet. A frame of
    /// an unknown type is consumed and reported as `Unknown`.
    ///
    /// A `ProtoError` is terminal for the stream, as for `proto::Decoder`: the offending
    /// bytes stay at the front of the buffer and the caller drops the connection.
    // Not `Iterator::next`: the message type is chosen per call, and decoding can fail.
    #[allow(clippy::should_implement_trait)]
    pub fn next<M: Frame>(&mut self) -> Result<Option<Decoded<M>>, ProtoError> {
        let Some(end) = self.whole_frame()? else {
            return Ok(None);
        };
        let kind = self.buf[4];
        let decoded = match M::from_frame(kind, &self.buf[5..end])? {
            Some(msg) => Decoded::Message(msg),
            None => Decoded::Unknown(kind),
        };
        self.buf.drain(..end);
        Ok(Some(decoded))
    }

    /// The next whole frame as its type byte and its body, consumed whether or not its body
    /// reads, so a caller can skip one frame that does not and go on. A length the decoder
    /// refuses is still terminal, because nothing after it can be found.
    pub fn next_frame(&mut self) -> Result<Option<(u8, Vec<u8>)>, ProtoError> {
        let Some(end) = self.whole_frame()? else {
            return Ok(None);
        };
        let kind = self.buf[4];
        let body = self.buf[5..end].to_vec();
        self.buf.drain(..end);
        Ok(Some((kind, body)))
    }

    /// Where the frame at the front of the buffer ends, once all of it is there.
    fn whole_frame(&self) -> Result<Option<usize>, ProtoError> {
        if self.buf.len() < 4 {
            return Ok(None);
        }
        let len = u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]);
        if len > MAX_LINK_FRAME {
            return Err(ProtoError::FrameTooLarge(len));
        }
        if len == 0 {
            return Err(ProtoError::Decode("frame has no type".to_string()));
        }
        let end = 4 + len as usize;
        Ok((self.buf.len() >= end).then_some(end))
    }
}

/// Whether `first` can open a frame: the top byte of a length no larger than `MAX_LINK_FRAME`.
/// Text that a shell startup file printed on the machine before `domux link` ran cannot.
pub fn frame_head(first: u8) -> bool {
    u32::from(first) <= MAX_LINK_FRAME >> 24
}

/// True for `{`, the first byte of the control API's error line. An older server answers
/// `link.open` with one, where a link starts with the top byte of a frame length, at most
/// 0x04 (the same relation `proto::is_control_api_first_byte` relies on).
pub fn json_error_head(first: u8) -> bool {
    first == b'{'
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::Fact;
    use crate::ids::PaneId;
    use crate::machine::tree::{TreeAgent, TreePane, TreeProject, TreeTab, TreeWorkspace};
    use crate::model::{
        AgentKind, AgentState, LayoutNode, Pane, ProjectKind, SplitDir, WorkspaceHandle,
    };
    use serde_json::json;
    use std::path::PathBuf;
    use std::time::Duration;

    fn leaf(id: &str) -> LayoutNode {
        LayoutNode::leaf(Pane {
            id: PaneId(id.to_string()),
            cwd: PathBuf::from("/work"),
            command: None,
            title: None,
            pid: None,
            copy_mode: false,
            holds_keys: false,
        })
    }

    fn sample_tree() -> Tree {
        let fact = Fact::new(
            "main",
            None,
            "2026-12-08T09:14:03Z",
            Duration::from_secs(60),
        );
        Tree {
            through: 7,
            projects: vec![TreeProject {
                id: "pr_0001".to_string(),
                name: "domux".to_string(),
                root: PathBuf::from("/work"),
                kind: ProjectKind::Git {
                    default_branch: "main".to_string(),
                },
                workspaces: vec![TreeWorkspace {
                    id: "w_0001".to_string(),
                    handle: WorkspaceHandle::Slot(2),
                    name: Some("spike".to_string()),
                    path: PathBuf::from("/work"),
                    tabs: vec![TreeTab {
                        id: "t_0001".to_string(),
                        name: None,
                        layout: LayoutNode::Split {
                            dir: SplitDir::Right,
                            ratio: 0.5,
                            first: Box::new(leaf("p_0001")),
                            second: Box::new(leaf("p_0002")),
                        },
                        focused: "p_0001".to_string(),
                        zoomed: None,
                        last_focused: Some("p_0002".to_string()),
                        panes: vec![TreePane {
                            id: "p_0001".to_string(),
                            command: Some("nvim".to_string()),
                            title: Some("main.rs".to_string()),
                            holds_keys: true,
                        }],
                    }],
                    last_tab: Some("t_0001".to_string()),
                    branch: Some(fact.clone()),
                    pr: None,
                }],
            }],
            agents: vec![TreeAgent {
                id: "a_0001".to_string(),
                kind: AgentKind::Claude,
                name: Some("review".to_string()),
                session_id: Some("s1".to_string()),
                cwd: PathBuf::from("/work"),
                pane: Some("p_0001".to_string()),
                state: AgentState::Waiting,
                reason: Some("permission".to_string()),
                recap: None,
                started_at: "2026-12-08T09:00:00Z".to_string(),
                last_activity_at: "2026-12-08T09:14:00Z".to_string(),
                unseen: true,
                workspace: "w_0001".to_string(),
                branch: Some(fact),
                pr: None,
            }],
        }
    }

    fn every_from_machine() -> Vec<FromMachine> {
        vec![
            FromMachine::Hello(LinkHello::ours()),
            FromMachine::Tree(sample_tree()),
            FromMachine::Screen {
                pane: "p_0001".to_string(),
                bytes: b"\x1b[2Jscreen".to_vec(),
            },
            FromMachine::Output {
                pane: "p_0001".to_string(),
                bytes: vec![0, 1, 2, 255],
            },
            FromMachine::Output {
                pane: "p_0002".to_string(),
                bytes: Vec::new(),
            },
            FromMachine::FocusRequest(FocusRequest {
                pane: "p_0001".to_string(),
                dir: FocusDir::Last,
            }),
            FromMachine::Reply(LinkReply {
                seq: 4,
                response: Response::ok(json!(4), json!({"ok": true})),
            }),
        ]
    }

    fn every_from_local() -> Vec<FromLocal> {
        let colours = TerminalColors {
            bg: Some(domux_term::Rgb { r: 1, g: 2, b: 3 }),
            ..Default::default()
        };
        vec![
            FromLocal::Hello(LinkHello::ours()),
            FromLocal::Call(LinkCall {
                seq: 9,
                method: "tab.focus".to_string(),
                params: json!({"tab": "t_0001"}),
            }),
            FromLocal::Watch(Watch {
                pane: "p_0001".to_string(),
                cols: 120,
                rows: 40,
            }),
            FromLocal::Unwatch {
                pane: "p_0001".to_string(),
            },
            FromLocal::Input {
                pane: "p_0001".to_string(),
                bytes: b"ls\r".to_vec(),
            },
            FromLocal::Resize(PaneSize {
                pane: "p_0001".to_string(),
                cols: 80,
                rows: 24,
            }),
            FromLocal::Area(TabArea {
                tab: "t_0001".to_string(),
                cols: 200,
                rows: 50,
            }),
            FromLocal::Seen(Seen {
                seq: 10,
                pane: "p_0001".to_string(),
            }),
            FromLocal::Colours(colours),
            FromLocal::Keepalive,
            FromLocal::PasteImages {
                pane: "p_1".into(),
                images: vec![
                    Image {
                        format: ImageFormat::Png,
                        bytes: b"\x89PNG\r\n\x1a\nimage".to_vec(),
                    },
                    Image {
                        format: ImageFormat::Webp,
                        bytes: Vec::new(),
                    },
                ],
            },
        ]
    }

    /// Encodes every message, feeds the stream one byte at a time and collects what comes out.
    fn round_trip<M: Frame + Clone + std::fmt::Debug + PartialEq>(msgs: &[M]) {
        let stream: Vec<u8> = msgs.iter().flat_map(|m| encode(m).unwrap()).collect();
        let mut decoder = LinkDecoder::default();
        let mut got = Vec::new();
        for byte in &stream {
            decoder.push(&[*byte]);
            while let Some(d) = decoder.next::<M>().unwrap() {
                got.push(d);
            }
        }
        let want: Vec<Decoded<M>> = msgs.iter().cloned().map(Decoded::Message).collect();
        assert_eq!(got, want);
        assert_eq!(decoder.next::<M>().unwrap(), None);
    }

    #[test]
    fn text_cannot_open_a_frame_and_a_length_can() {
        for frame in [
            encode(&FromLocal::Keepalive).unwrap(),
            encode(&FromMachine::Hello(LinkHello::ours())).unwrap(),
        ] {
            assert!(frame_head(frame[0]));
        }
        assert!(frame_head(0x04));
        for text in [b'W', b'\n', b' ', b'{', 0x05] {
            assert!(!frame_head(text), "{text:#x}");
        }
    }

    #[test]
    fn every_message_survives_a_round_trip_split_at_every_byte() {
        round_trip(&every_from_machine());
        round_trip(&every_from_local());
    }

    #[test]
    fn a_frame_is_a_length_a_type_and_a_body() {
        let frame = encode(&FromMachine::Output {
            pane: "p_0001".to_string(),
            bytes: b"hi".to_vec(),
        })
        .unwrap();
        // 1 type byte, 1 id length byte, 6 id bytes and 2 output bytes.
        assert_eq!(frame[..4], 10u32.to_be_bytes());
        assert_eq!(frame[4], 0x12);
        assert_eq!(frame[5], 6);
        assert_eq!(&frame[6..12], b"p_0001");
        assert_eq!(&frame[12..], b"hi");
    }

    #[test]
    fn the_hello_describes_this_build() {
        let hello = LinkHello::ours();
        assert_eq!(hello.version, crate::VERSION);
        assert_eq!(hello.link, LINK_VERSION);
        assert_eq!(hello.capabilities, LINK_CAPABILITIES);
    }

    #[test]
    fn this_build_says_it_can_rename_a_project() {
        assert!(LinkHello::ours().can(PROJECT_RENAME));
    }

    #[test]
    fn this_build_says_it_can_expand_home_in_a_project_path() {
        assert!(LinkHello::ours().can(PROJECT_ADD_HOME));
    }

    #[test]
    fn a_hello_without_capabilities_reads() {
        let hello: LinkHello = serde_json::from_str(r#"{"version":"0.1.0","link":1}"#).unwrap();
        assert!(hello.capabilities.is_empty());
        assert!(!hello.can(PROJECT_RENAME));
    }

    #[test]
    fn a_frame_of_an_unknown_type_is_skipped() {
        let output = |bytes: &[u8]| FromMachine::Output {
            pane: "p_0001".to_string(),
            bytes: bytes.to_vec(),
        };
        let mut stream = encode(&output(b"one")).unwrap();
        // Type 0x7f with a body this build cannot read.
        stream.extend_from_slice(&4u32.to_be_bytes());
        stream.extend_from_slice(&[0x7f, 1, 2, 3]);
        stream.extend(encode(&output(b"two")).unwrap());

        let mut decoder = LinkDecoder::default();
        decoder.push(&stream);
        assert_eq!(
            decoder.next::<FromMachine>().unwrap(),
            Some(Decoded::Message(output(b"one")))
        );
        assert_eq!(
            decoder.next::<FromMachine>().unwrap(),
            Some(Decoded::Unknown(0x7f))
        );
        assert_eq!(
            decoder.next::<FromMachine>().unwrap(),
            Some(Decoded::Message(output(b"two")))
        );
        assert_eq!(decoder.next::<FromMachine>().unwrap(), None);
    }

    #[test]
    fn a_type_one_side_sends_is_unknown_to_the_other() {
        let frame = encode(&FromLocal::Call(LinkCall {
            seq: 1,
            method: "x".to_string(),
            params: Value::Null,
        }))
        .unwrap();
        let mut decoder = LinkDecoder::default();
        decoder.push(&frame);
        assert_eq!(
            decoder.next::<FromMachine>().unwrap(),
            Some(Decoded::Unknown(0x20))
        );
    }

    #[test]
    fn a_frame_past_the_limit_is_refused() {
        let mut decoder = LinkDecoder::default();
        decoder.push(&(MAX_LINK_FRAME + 1).to_be_bytes());
        assert!(matches!(
            decoder.next::<FromMachine>(),
            Err(ProtoError::FrameTooLarge(n)) if n == MAX_LINK_FRAME + 1
        ));
        // The frame is not dropped: asking again gives the same error.
        assert!(decoder.next::<FromMachine>().is_err());
    }

    #[test]
    fn a_frame_at_the_limit_waits_for_its_bytes() {
        let mut decoder = LinkDecoder::default();
        decoder.push(&MAX_LINK_FRAME.to_be_bytes());
        decoder.push(&[0x12]);
        assert_eq!(decoder.next::<FromMachine>().unwrap(), None);
    }

    #[test]
    fn a_message_past_the_limit_is_not_encoded() {
        // The type byte counts toward the length.
        assert!(length_prefix(MAX_LINK_FRAME as usize - 1).is_ok());
        assert!(matches!(
            length_prefix(MAX_LINK_FRAME as usize),
            Err(ProtoError::FrameTooLarge(_))
        ));
        assert!(matches!(
            length_prefix(usize::MAX),
            Err(ProtoError::FrameTooLarge(u32::MAX))
        ));
    }

    #[test]
    fn a_frame_whose_body_does_not_read_can_be_skipped_whole() {
        let mut stream = 3u32.to_be_bytes().to_vec();
        stream.extend_from_slice(&[FromMachine::TREE_KIND, b'{', b'x']);
        let hello = FromMachine::Hello(LinkHello::ours());
        stream.extend(encode(&hello).unwrap());
        let mut decoder = LinkDecoder::default();
        decoder.push(&stream);

        let (kind, body) = decoder.next_frame().unwrap().unwrap();
        assert_eq!(kind, FromMachine::TREE_KIND);
        assert!(FromMachine::from_frame(kind, &body).is_err());
        assert_eq!(
            decoder.next::<FromMachine>().unwrap(),
            Some(Decoded::Message(hello))
        );
    }

    #[test]
    fn an_image_frame_whose_length_runs_past_its_end_is_an_error() {
        let mut body = pane_body("p_1", &[1, 0, 0, 0, 9, 1, 2]).unwrap();
        assert!(FromLocal::from_frame(0x29, &body).is_err());
        body = pane_body("p_1", &[7, 0, 0, 0, 0]).unwrap();
        assert!(FromLocal::from_frame(0x29, &body).is_err());
    }

    #[test]
    fn a_frame_with_no_type_is_refused() {
        let mut decoder = LinkDecoder::default();
        decoder.push(&0u32.to_be_bytes());
        assert!(matches!(
            decoder.next::<FromMachine>(),
            Err(ProtoError::Decode(_))
        ));
    }

    #[test]
    fn a_known_type_with_a_body_that_does_not_read_is_an_error() {
        let mut stream = 3u32.to_be_bytes().to_vec();
        stream.extend_from_slice(&[0x10, b'{', b'x']);
        let mut decoder = LinkDecoder::default();
        decoder.push(&stream);
        assert!(matches!(
            decoder.next::<FromMachine>(),
            Err(ProtoError::Decode(_))
        ));
    }

    #[test]
    fn pane_bytes_with_a_truncated_id_are_an_error() {
        // Claims a 9 byte id and carries 2.
        let mut stream = 4u32.to_be_bytes().to_vec();
        stream.extend_from_slice(&[0x12, 9, b'p', b'_']);
        let mut decoder = LinkDecoder::default();
        decoder.push(&stream);
        assert!(matches!(
            decoder.next::<FromMachine>(),
            Err(ProtoError::Decode(_))
        ));
    }

    #[test]
    fn a_pane_id_too_long_for_its_length_byte_is_not_encoded() {
        let msg = FromLocal::Input {
            pane: "p".repeat(256),
            bytes: Vec::new(),
        };
        assert!(matches!(encode(&msg), Err(ProtoError::Decode(_))));
        let ok = FromLocal::Input {
            pane: "p".repeat(255),
            bytes: vec![1],
        };
        round_trip(&[ok]);
    }

    #[test]
    fn a_tree_frame_from_a_newer_machine_still_decodes() {
        let body = serde_json::to_vec(&json!({
            "through": 2,
            "projects": [],
            "agents": [{"id": "a_0001", "kind": "claude", "state": "pondering"}],
            "future": [1, 2, 3],
        }))
        .unwrap();
        let mut stream = (body.len() as u32 + 1).to_be_bytes().to_vec();
        stream.push(0x10);
        stream.extend(body);
        let mut decoder = LinkDecoder::default();
        decoder.push(&stream);
        let Some(Decoded::Message(FromMachine::Tree(tree))) =
            decoder.next::<FromMachine>().unwrap()
        else {
            panic!("expected a tree");
        };
        assert_eq!(tree.through, 2);
        assert!(tree.agents.is_empty());
    }

    #[test]
    fn an_error_line_from_an_older_server_is_not_a_link() {
        assert!(json_error_head(b'{'));
        // The top byte of the longest frame length a link can carry.
        assert!(!json_error_head(MAX_LINK_FRAME.to_be_bytes()[0]));
        assert!(!json_error_head(0));
    }
}
