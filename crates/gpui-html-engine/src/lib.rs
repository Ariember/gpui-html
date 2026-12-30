//! A single-owner Blitz document. Only protocol values leave the owner thread.
// Keep workspace lockfile & dependency graph audit intact while using direct DOM painting.
use anyrender as _;
use blitz_paint as _;

mod blitz_adapter;
mod document;
mod limits;
mod recorder;
mod selection;

pub use document::Document;
pub use limits::validate_html;
pub use recorder::RecordingBackend;
pub use selection::{byte_to_utf16, grapheme_boundary, utf16_to_byte};
