//! Positions refer to the same logical UTF-8 string as the scene's text runs.
use unicode_segmentation::UnicodeSegmentation;

pub fn byte_to_utf16(text: &str, byte: usize) -> Option<usize> {
    Some(text.get(..byte)?.encode_utf16().count())
}

/// Refuse offsets inside a surrogate pair.
pub fn utf16_to_byte(text: &str, offset: usize) -> Option<usize> {
    let mut left = offset;
    for (index, c) in text.char_indices() {
        if left == 0 {
            return Some(index);
        }
        left = left.checked_sub(c.len_utf16())?;
    }
    (left == 0).then_some(text.len())
}

/// Snap towards the preceding caret stop, including for a byte inside a scalar.
pub fn grapheme_boundary(text: &str, byte: usize) -> usize {
    if byte >= text.len() {
        return text.len();
    }
    text.grapheme_indices(true)
        .take_while(|(i, _)| *i <= byte)
        .last()
        .map_or(0, |(i, _)| i)
}
