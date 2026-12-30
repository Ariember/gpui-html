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

const fn default_surface() -> Color {
    0xf6f8faff
}
const fn default_surface_alt() -> Color {
    0xeef2f6ff
}
const fn default_accent() -> Color {
    0x147a52ff
}
const fn default_accent_bg() -> Color {
    0xdafbe1ff
}
const fn default_warn() -> Color {
    0x9a6700ff
}
const fn default_warn_bg() -> Color {
    0xfff8c5ff
}
const fn default_danger() -> Color {
    0xcf222eff
}
const fn default_danger_bg() -> Color {
    0xffebe9ff
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HtmlTheme {
    pub background: Color,
    pub foreground: Color,
    #[serde(default = "default_surface")]
    pub surface: Color,
    #[serde(default = "default_surface_alt")]
    pub surface_alt: Color,
    pub muted: Color,
    pub border: Color,
    pub link: Color,
    #[serde(default = "default_accent")]
    pub accent: Color,
    #[serde(default = "default_accent_bg")]
    pub accent_bg: Color,
    #[serde(default = "default_warn")]
    pub warn: Color,
    #[serde(default = "default_warn_bg")]
    pub warn_bg: Color,
    #[serde(default = "default_danger")]
    pub danger: Color,
    #[serde(default = "default_danger_bg")]
    pub danger_bg: Color,
    pub selection: Color,
    pub focus: Color,
    pub font: String,
    pub mono: String,
    pub dark: bool,
    pub reader: bool,
    /// Let light documents use their own CSS variable fallbacks.
    #[serde(default)]
    pub author_defaults: bool,
}
impl Default for HtmlTheme {
    fn default() -> Self {
        Self {
            background: 0xffffffff,
            foreground: 0x1f2328ff,
            surface: default_surface(),
            surface_alt: default_surface_alt(),
            muted: 0x57606aff,
            border: 0xd0d7deff,
            link: 0x0969daff,
            accent: default_accent(),
            accent_bg: default_accent_bg(),
            warn: default_warn(),
            warn_bg: default_warn_bg(),
            danger: default_danger(),
            danger_bg: default_danger_bg(),
            selection: 0x359afa66,
            focus: 0x0969daff,
            font: "Segoe UI".into(),
            mono: "Consolas".into(),
            dark: false,
            reader: false,
            author_defaults: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BorderLineStyle {
    #[default]
    Solid,
    Dashed,
    Dotted,
    Double,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageFit {
    #[default]
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextDecorationStyle {
    #[default]
    Solid,
    Double,
    Dotted,
    Dashed,
    Wavy,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TextShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub color: Color,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum PathCmd {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    QuadTo(f32, f32, f32, f32),
    CubicTo(f32, f32, f32, f32, f32, f32),
    Close,
}
impl PathCmd {
    pub fn valid(self) -> bool {
        match self {
            Self::MoveTo(x, y) | Self::LineTo(x, y) => x.is_finite() && y.is_finite(),
            Self::QuadTo(cx, cy, x, y) => [cx, cy, x, y].iter().all(|v| v.is_finite()),
            Self::CubicTo(c1x, c1y, c2x, c2y, x, y) => {
                [c1x, c1y, c2x, c2y, x, y].iter().all(|v| v.is_finite())
            }
            Self::Close => true,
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
    #[serde(default)]
    pub fallbacks: Vec<String>,
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    pub underline: bool,
    #[serde(default)]
    pub strikethrough: bool,
    #[serde(default)]
    pub overline: bool,
    #[serde(default)]
    pub decoration_color: Option<Color>,
    #[serde(default)]
    pub decoration_style: TextDecorationStyle,
    #[serde(default)]
    pub decoration_thickness: f32,
    #[serde(default)]
    pub underline_offset: f32,
    #[serde(default)]
    pub strikethrough_offset: f32,
    #[serde(default)]
    pub small_caps: bool,
    #[serde(default)]
    pub letter_spacing: f32,
    #[serde(default)]
    pub ellipsis_width: Option<f32>,
    #[serde(default)]
    pub line_end: bool,
    #[serde(default)]
    pub shadows: Vec<TextShadow>,
    pub rtl: bool,
    pub color: Color,
    pub clusters: Vec<(usize, f32)>,
}

/// Uncropped contour. Clipping the box to a viewport before rounding would
/// move the corner centres every time the page scrolls.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoundedClip {
    pub rect: Rect,
    pub radii: [f32; 4],
}

impl RoundedClip {
    pub fn valid(&self) -> bool {
        self.rect.valid() && self.radii.iter().all(|v| v.is_finite() && *v >= 0.)
    }

    /// Horizontal interior at y, shared by hit testing and GPUI mask bands.
    pub fn span(&self, y: f32) -> (f32, f32) {
        let [tl, tr, br, bl] = self.radii;
        let top = y - self.rect.y;
        let bottom = self.rect.height - top;
        let inset = |r: f32, d: f32| {
            if d >= r {
                0.
            } else {
                let dy = (r - d.max(0.)) / r.max(f32::MIN_POSITIVE);
                r * (1. - (1. - dy * dy).max(0.).sqrt())
            }
        };
        (
            self.rect.x + inset(tl, top).max(inset(bl, bottom)),
            self.rect.x + self.rect.width - inset(tr, top).max(inset(br, bottom)),
        )
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        let (l, r) = self.span(y);
        self.rect.contains(x, y) && x >= l && x < r
    }

    /// For a rectangle already intersected with the rectangular clip.
    pub fn cuts(&self, rect: Rect) -> bool {
        [rect.y, rect.y + rect.height].into_iter().any(|y| {
            let (l, r) = self.span(y);
            l > rect.x || r < rect.x + rect.width
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DrawOp {
    PushClip(Rect),
    PushRoundedClip(RoundedClip),
    PopClip,
    PushTransform([f32; 6]),
    PopTransform,
    FillRect {
        rect: Rect,
        color: Color,
        /// Corner radii in CSS clockwise order: `[top_left, top_right, bottom_right, bottom_left]`.
        radii: [f32; 4],
    },
    LinearGradient {
        rect: Rect,
        /// CSS linear-gradient angle in degrees (`0` = to top, `90` = to right, `180` = to bottom).
        angle: f32,
        /// Color stops `(offset, rgba)` with `offset` in `[0.0, 1.0]`.
        stops: Vec<(f32, Color)>,
        /// Corner radii `[top_left, top_right, bottom_right, bottom_left]`.
        radii: [f32; 4],
    },
    Border {
        rect: Rect,
        color: Color,
        /// Border widths in CSS order: `[top, right, bottom, left]`.
        widths: [f32; 4],
        /// Corner radii `[top_left, top_right, bottom_right, bottom_left]`.
        radii: [f32; 4],
        style: BorderLineStyle,
    },
    BoxShadow {
        rect: Rect,
        radii: [f32; 4],
        offset_x: f32,
        offset_y: f32,
        /// CSS blur-radius in CSS pixels.
        blur: f32,
        /// CSS spread-radius in CSS pixels.
        spread: f32,
        color: Color,
        inset: bool,
    },
    Path {
        commands: Vec<PathCmd>,
        color: Color,
        /// `None` fills with NonZero rule; `Some(width)` strokes with round cap/join.
        stroke_width: Option<f32>,
        /// Optional stroke dash pattern in CSS pixels.
        #[serde(default)]
        dash: Vec<f32>,
    },
    TextRun(usize),
    /// Non-selectable visual text such as `<input placeholder>`, `<select>` label,
    /// or password masks, kept out of document `scene.text`.
    PlaceholderText {
        rect: Rect,
        baseline: f32,
        text: String,
        family: String,
        #[serde(default)]
        fallbacks: Vec<String>,
        size: f32,
        weight: u16,
        italic: bool,
        color: Color,
    },
    Image {
        rect: Rect,
        radii: [f32; 4],
        object_fit: ImageFit,
        /// Normalized object-position `(x, y)` in `[0.0, 1.0]` (`[0.5, 0.5]` = center).
        object_position: [f32; 2],
        opacity: f32,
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
pub struct EditStyle {
    pub multiline: bool,
    pub password: bool,
    pub font_size: f32,
    pub padding: [f32; 4],
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    pub selected: bool,
    pub disabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NestedThumb {
    pub node: NodeKey,
    pub rect: Rect,
    pub clip: Rect,
    pub vertical: bool,
    pub travel: f32,
    pub offset: f32,
    pub maximum: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HitRegion {
    pub node: NodeKey,
    /// Document-to-local transform and original box for precise point testing.
    /// The public rect remains the transformed envelope for focus and accessibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inverse: Option<([f32; 6], Rect)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rounded_clips: Vec<RoundedClip>,
    /// The node or one of its ancestors can consume wheel deltas.
    #[serde(default)]
    pub nested_scroll: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<EditStyle>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<Choice>,
    #[serde(default)]
    pub disclosure: bool,
    #[serde(default)]
    pub disabled: bool,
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
    /// Only the static owner may opt in to UI-side projection of this coverage.
    #[serde(skip)]
    pub scroll_reusable: bool,
    pub ops: Vec<DrawOp>,
    pub runs: Vec<TextRun>,
    pub hits: Vec<HitRegion>,
    #[serde(default)]
    pub thumbs: Vec<NestedThumb>,
    #[serde(default)]
    pub pointer_styles: bool,
    pub text: Arc<str>,
    pub title: String,
    pub diagnostics: Vec<String>,
    pub estimated_bytes: usize,
    /// Document-side measurements travel with the scene they describe.
    #[serde(default)]
    pub timings: HtmlStageTimingsMs,
    #[serde(skip)]
    pub images: HashMap<String, ImageData>,
}
impl SceneSnapshot {
    pub fn hit(&self, x: f32, y: f32) -> Option<&HitRegion> {
        self.hits.iter().rev().find(|h| h.contains(x, y))
    }
}

impl HitRegion {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        if !self.clip.contains(x, y) || self.rounded_clips.iter().any(|c| !c.contains(x, y)) {
            return false;
        }
        match self.inverse {
            Some(([a, b, c, d, e, f], local)) => {
                local.contains(a * x + c * y + e, b * x + d * y + f)
            }
            None => self.rect.contains(x, y),
        }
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
