use crate::HtmlError;
use std::{ops::Range, sync::Arc};

/// A search uses the same immutable UTF-8 snapshot as selection and copy.
/// Only the current literal and its byte position travel over the helper pipe.
#[derive(Clone)]
pub(crate) struct Find {
    pub text: Arc<str>,
    pub query: String,
    pub previous: bool,
    pub cursor: Option<usize>,
}

pub(crate) struct Matches {
    pub query: String,
    pub ranges: Vec<Range<usize>>,
    pub index: usize,
}

impl Find {
    pub fn scan(&self) -> Result<Matches, HtmlError> {
        let literal = regex::RegexBuilder::new(&regex::escape(&self.query))
            .case_insensitive(true)
            .build()
            .map_err(|_| HtmlError::ResourceLimit("find pattern".into()))?;
        let mut ranges = Vec::new();
        for m in literal.find_iter(&self.text) {
            // Keep at most 1 MiB of ranges on the active tab. Do not report
            // truncated counts as though they covered the whole document.
            if ranges.len() == (1 << 20) / size_of::<Range<usize>>() {
                return Err(HtmlError::ResourceLimit("find matches".into()));
            }
            ranges.push(m.range());
        }
        let index = if self.previous {
            let end = self.cursor.unwrap_or(self.text.len());
            ranges
                .partition_point(|r| r.end <= end)
                .checked_sub(1)
                .unwrap_or_else(|| ranges.len().saturating_sub(1))
        } else {
            let start = self.cursor.unwrap_or_default();
            let next = ranges.partition_point(|r| r.start < start);
            if next == ranges.len() { 0 } else { next }
        };
        Ok(Matches {
            query: self.query.clone(),
            ranges,
            index,
        })
    }
}

impl Matches {
    pub fn current(&self) -> Option<Range<usize>> {
        self.ranges.get(self.index).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_search_tracks_utf8_bytes_and_wraps_in_both_directions() {
        let mut f = Find {
            text: "中K. k. K. Kx".into(),
            query: "k.".into(),
            previous: false,
            cursor: None,
        };
        let hits = f.scan().unwrap();
        assert_eq!(hits.ranges, [3..5, 6..8, 9..13]);
        assert_eq!(hits.current(), Some(3..5));
        f.cursor = Some(5);
        assert_eq!(f.scan().unwrap().current(), Some(6..8));
        f.cursor = Some(13);
        assert_eq!(f.scan().unwrap().current(), Some(3..5));
        f.previous = true;
        f.cursor = Some(3);
        assert_eq!(f.scan().unwrap().current(), Some(9..13));
        f.cursor = Some(9);
        assert_eq!(f.scan().unwrap().current(), Some(6..8));
        f.query = "absent".into();
        assert_eq!(f.scan().unwrap().current(), None);
    }
}
