//! Owned, serializable data crossing document and process boundaries.
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, ops::Range, sync::Arc};

mod config;
pub mod ipc;
mod metrics;
pub use config::*;
pub use metrics::*;

pub type TabId = u64;
pub type Color = u32; // 0xRRGGBBAA
pub const MAX_HTML: usize = 2 * 1024 * 1024;
pub const MAX_RESOURCE: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Stamp {
    pub session: u64,
    pub tab: TabId,
    pub generation: u64,
    pub revision: u64,
    pub layout: u64,
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SceneHeader {
    pub stamp: Stamp,
    pub sequence: u64,
    pub scroll_epoch: u64,
    pub resource_epoch: u64,
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NodeKey {
    pub generation: u64,
    pub id: usize,
    pub epoch: u64,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}
impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }
    pub fn valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width >= 0.
            && self.height >= 0.
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Viewport {
    pub width: f32,
    pub height: f32,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub zoom: f32,
    pub scale: f32,
}
impl Default for Viewport {
    fn default() -> Self {
        Self {
            width: 960.,
            height: 600.,
            scroll_x: 0.,
            scroll_y: 0.,
            zoom: 1.,
            scale: 1.,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HtmlTheme {
    pub background: Color,
    pub foreground: Color,
    pub muted: Color,
    pub border: Color,
    pub link: Color,
    pub selection: Color,
    pub focus: Color,
    pub font: String,
    pub mono: String,
    pub dark: bool,
    pub reader: bool,
}
impl Default for HtmlTheme {
    fn default() -> Self {
        Self {
            background: 0xffffffff,
            foreground: 0x202735ff,
            muted: 0x637288ff,
            border: 0xd4dbe5ff,
            link: 0x125bccff,
            selection: 0x359afa66,
            focus: 0x125bccff,
            font: "Segoe UI".into(),
            mono: "Consolas".into(),
            dark: false,
            reader: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TextRun {
    pub rect: Rect,
    pub baseline: f32,
    pub text: String,
    pub range: Range<usize>,
    pub family: String,
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    pub underline: bool,
    pub rtl: bool,
    pub color: Color,
    pub clusters: Vec<(usize, f32)>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DrawOp {
    PushClip(Rect),
    PopClip,
    PushTransform([f32; 6]),
    PopTransform,
    FillRect {
        rect: Rect,
        color: Color,
        radius: f32,
    },
    Border {
        rect: Rect,
        color: Color,
        width: f32,
        radius: f32,
    },
    Path {
        points: Vec<(f32, f32)>,
        color: Color,
    },
    TextRun(usize),
    Image {
        rect: Rect,
        src: String,
        alt: String,
    },
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SemanticKind {
    #[default]
    Text,
    Link,
    Button,
    Input,
    Image,
    Other,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HitRegion {
    pub node: NodeKey,
    pub rect: Rect,
    pub clip: Rect,
    pub kind: SemanticKind,
    pub href: Option<String>,
    pub id: String,
    pub label: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ResourceId {
    pub domain: u64,
    pub digest: [u8; 32],
    pub width: u32,
    pub height: u32,
    pub generation: u64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ImageData {
    pub id: ResourceId,
    pub rgba: Arc<Vec<u8>>,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SceneSnapshot {
    pub header: SceneHeader,
    pub viewport: Viewport,
    pub doc_width: f32,
    pub doc_height: f32,
    pub coverage: Rect,
    pub ops: Vec<DrawOp>,
    pub runs: Vec<TextRun>,
    pub hits: Vec<HitRegion>,
    pub text: Arc<str>,
    pub title: String,
    pub diagnostics: Vec<String>,
    pub estimated_bytes: usize,
    #[serde(skip)]
    pub images: HashMap<String, ImageData>,
}
impl SceneSnapshot {
    pub fn hit(&self, x: f32, y: f32) -> Option<&HitRegion> {
        self.hits
            .iter()
            .rev()
            .find(|h| h.rect.contains(x, y) && h.clip.contains(x, y))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HtmlError {
    InvalidConfig(String),
    ParseLimit(String),
    ResourceLimit(String),
    ResourceDenied,
    ScriptDenied,
    ScriptUnavailable,
    ScriptTimeout,
    ScriptOom,
    ScriptError(String),
    ProtocolMismatch,
    EngineError(String),
    WorkerClosed,
    UnsupportedPaint,
    FontMismatch,
    Busy,
    StaleReply,
    DuplicateTab,
    UnknownTab,
    NeedsBrowser,
}
impl std::fmt::Display for HtmlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for HtmlError {}
