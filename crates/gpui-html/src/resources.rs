//! Static layout resources. Only the worker calls the host resolver. No CSS
//! text or image dimensions are spliced into the trusted document source.
use crate::{HtmlError, MAX_RESOURCE, ResourceResolver, images};
use cssparser::{Parser, ParserInput, Token};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Mutex};

pub(crate) struct Deny;
impl ResourceResolver for Deny {
    fn read(&self, _: &str, _: usize) -> Result<Vec<u8>, HtmlError> {
        Err(HtmlError::ResourceDenied)
    }
}

// Probing happens before viewport culling. Bound the otherwise multiplicative
// cost of a page with thousands of distinct, offscreen 8 MiB resources.
const MAX_PROBES: usize = 256;
const MAX_PROBE_BYTES: usize = MAX_RESOURCE * 8;

pub(crate) struct LayoutResources {
    sizes: HashMap<[u8; 32], Option<(u32, u32)>>,
    budget: Mutex<(usize, usize)>,
    pub image_error: Option<HtmlError>,
}

impl Default for LayoutResources {
    fn default() -> Self {
        Self {
            sizes: HashMap::new(),
            budget: Mutex::new((MAX_PROBES, MAX_PROBE_BYTES)),
            image_error: None,
        }
    }
}

struct Probe<'a> {
    resolver: &'a dyn ResourceResolver,
    budget: &'a Mutex<(usize, usize)>,
}

impl ResourceResolver for Probe<'_> {
    fn read(&self, path: &str, limit: usize) -> Result<Vec<u8>, HtmlError> {
        let mut budget = self.budget.lock().unwrap();
        let (requests, bytes) = &mut *budget;
        *requests = requests.checked_sub(1).ok_or_else(|| {
            HtmlError::ResourceLimit(format!("layout resource requests > {MAX_PROBES}"))
        })?;
        let data = self.resolver.read(path, limit.min(*bytes))?;
        *bytes = bytes.checked_sub(data.len()).ok_or_else(|| {
            HtmlError::ResourceLimit(format!("layout resource bytes > {MAX_PROBE_BYTES}"))
        })?;
        Ok(data)
    }
}

impl LayoutResources {
    pub fn size(
        &mut self,
        src: &str,
        base: &str,
        resolver: &dyn ResourceResolver,
    ) -> Option<(u32, u32)> {
        let key = Sha256::digest(src.as_bytes()).into();
        if let Some(size) = self.sizes.get(&key) {
            return *size;
        }
        if self.sizes.len() == MAX_PROBES {
            self.image_error = Some(HtmlError::ResourceLimit(format!(
                "image metadata entries > {MAX_PROBES}"
            )));
            return None;
        }
        let probe = Probe {
            resolver,
            budget: &self.budget,
        };
        let size = match images::dimensions(src, base, &probe) {
            Ok(size) => Some(size),
            Err(error) => {
                self.image_error.get_or_insert(error);
                None
            }
        };
        self.sizes.insert(key, size);
        size
    }
}

pub(crate) fn stylesheets<'a>(
    base: &'a str,
    resolver: &'a dyn ResourceResolver,
) -> impl FnMut(&str, &str, usize) -> Result<String, HtmlError> + 'a {
    // Include rejected stylesheets in the read budget too.
    let budget = Mutex::new((MAX_PROBES, MAX_PROBE_BYTES));
    move |href, media, limit| {
        stylesheet(
            href,
            media,
            limit,
            base,
            &Probe {
                resolver,
                budget: &budget,
            },
        )
    }
}

fn stylesheet(
    href: &str,
    media: &str,
    limit: usize,
    base: &str,
    resolver: &dyn ResourceResolver,
) -> Result<String, HtmlError> {
    let path = href.split(['?', '#']).next().unwrap_or_default();
    if path.is_empty()
        || path.starts_with(['/', '\\'])
        || path.contains(':')
        || href.chars().any(char::is_control)
        || media.contains(['{', '}', ';', '@'])
    {
        return Err(HtmlError::ResourceDenied);
    }
    let path = if base.is_empty() {
        path.to_owned()
    } else {
        format!("{base}/{path}")
    };
    let bytes = resolver.read(&path, limit)?;
    if bytes.len() > limit {
        return Err(HtmlError::ResourceLimit(format!(
            "CSS bytes: {} > remaining {limit}",
            bytes.len()
        )));
    }
    let css = String::from_utf8(bytes).map_err(|_| HtmlError::ResourceDenied)?;
    // @import is valid only at the top level. Tokenization handles CSS escapes,
    // ignores comments and strings, and skips nested blocks.
    {
        let mut input = ParserInput::new(&css);
        let mut parser = Parser::new(&mut input);
        while let Ok(token) = parser.next() {
            if matches!(token, Token::AtKeyword(name) if name.eq_ignore_ascii_case("import")) {
                return Err(HtmlError::ResourceDenied);
            }
        }
    }
    if media.is_empty() || media.eq_ignore_ascii_case("all") {
        Ok(css)
    } else {
        Ok(format!("@media {media} {{\n{css}\n}}"))
    }
}
