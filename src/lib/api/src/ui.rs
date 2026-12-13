//! `org.matte.ui.v1` (api/org.matte.ui.v1.varlink, plan section 4.5).

use serde::{Deserialize, Serialize};

pub const INTERFACE: &str = "org.matte.ui.v1";
pub const CREATE_SURFACE: &str = "org.matte.ui.v1.CreateSurface";
pub const ATTACH_BUFFER: &str = "org.matte.ui.v1.AttachBuffer";
pub const GET_RENDER_NODE: &str = "org.matte.ui.v1.GetRenderNode";
pub const ATTACH_DMABUF: &str = "org.matte.ui.v1.AttachDmabuf";
pub const COMMIT: &str = "org.matte.ui.v1.Commit";
pub const REQUEST_TEXT: &str = "org.matte.ui.v1.RequestText";
pub const EVENTS: &str = "org.matte.ui.v1.Events";

pub const ERROR_TOO_LARGE: &str = "org.matte.ui.v1.TooLarge";
pub const ERROR_BAD_FORMAT: &str = "org.matte.ui.v1.BadFormat";
pub const ERROR_NO_SUCH_SURFACE: &str = "org.matte.ui.v1.NoSuchSurface";
pub const ERROR_NO_SUCH_BUFFER: &str = "org.matte.ui.v1.NoSuchBuffer";
pub const ERROR_TOO_MANY_BUFFERS: &str = "org.matte.ui.v1.TooManyBuffers";
pub const ERROR_BAD_BUFFER: &str = "org.matte.ui.v1.BadBuffer";
pub const ERROR_BUSY: &str = "org.matte.ui.v1.Busy";
pub const ERROR_ALREADY_LISTENING: &str = "org.matte.ui.v1.AlreadyListening";

/// Bytes R, G, B, A, premultiplied (see the IDL: not the plan's ARGB, so
/// no conversion per frame).
pub const FORMAT_RGBA8888: &str = "rgba8888-premultiplied";
pub const MAX_WIDTH: i64 = 3840;
pub const MAX_HEIGHT: i64 = 2160;
pub const MAX_BUFFERS: i64 = 3;
/// Damage rectangles per commit, at most (more: the whole surface).
pub const MAX_DAMAGE: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rect {
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSurface {
    pub width: i64,
    pub height: i64,
    pub format: String,
    pub scale_hint: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurfaceReply {
    pub surface: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachBuffer {
    pub surface: i64,
    pub buffer_index: i64,
    pub buffer_fd: i64,
    pub offset: i64,
    pub stride: i64,
    pub width: i64,
    pub height: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderNodeReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachDmabuf {
    pub surface: i64,
    pub buffer_index: i64,
    pub plane_fds: Vec<i64>,
    pub width: i64,
    pub height: i64,
    pub fourcc: i64,
    pub modifier: i64,
    pub offsets: Vec<i64>,
    pub pitches: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commit {
    pub surface: i64,
    pub buffer_index: i64,
    pub damage: Vec<Rect>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextLayout {
    Text,
    Address,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestText {
    pub title: String,
    pub max_length: i64,
    pub secret: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_length: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<TextLayout>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Frame,
    Released,
    Action,
    Text,
    Visible,
    Resize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub kind: EventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer_index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<i64>,
}

impl Event {
    pub fn new(kind: EventKind) -> Self {
        Self {
            kind,
            surface: None,
            buffer_index: None,
            action: None,
            text: None,
            visible: None,
            width: None,
            height: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventReply {
    pub event: Event,
}
