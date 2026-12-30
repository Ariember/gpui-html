//! A single-owner Blitz document. Only protocol values leave the owner thread.

mod blitz_adapter;
mod document;
mod limits;
mod recorder;
mod selection;

pub use document::Document;
pub use limits::validate_html;
pub use recorder::RecordingBackend;
pub use selection::{byte_to_utf16, grapheme_boundary, utf16_to_byte};
