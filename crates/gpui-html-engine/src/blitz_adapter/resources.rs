//! Attach authorized resources to the parsed DOM without serializing HTML.
use super::{DOCUMENT_BASE, Policy};
use crate::limits::validate_dom;
use blitz_dom::{
    BaseDocument, LocalName,
    node::{ImageData, RasterImageData, SpecialElementData},
};
use gpui_html_protocol::HtmlError;
use std::sync::atomic::Ordering;
use style::stylesheets::Origin;

/// Blitz's replaced-element layout reads only these dimensions. The direct
/// painter records the source reference, never this pixel-free metadata.
pub(super) fn image_metadata(width: u32, height: u32) -> SpecialElementData {
    SpecialElementData::Image(Box::new(ImageData::Raster(RasterImageData {
        width,
        height,
        ..Default::default()
    })))
}

pub(crate) fn resolve_resources(
    doc: &mut BaseDocument,
    policy: &Policy,
    mut stylesheet: impl FnMut(&str, &str, usize) -> Result<String, HtmlError>,
    mut image_size: impl FnMut(&str) -> Option<(u32, u32)>,
) -> Result<(), HtmlError> {
    let mut links = Vec::new();
    let mut images = Vec::new();
    let mut controls = Vec::new();
    for (id, node) in doc.tree() {
        let Some(el) = node.element_data() else {
            continue;
        };
        let attr = |name: &str| el.attr(LocalName::from(name));
        match el.name.local.as_ref() {
            // Blitz 0.2 switches on the literal type string when assigning
            // intrinsic input dimensions. HTML type keywords ignore ASCII case.
            "input" if el.name.ns == blitz_dom::ns!(html) => {
                if let Some(ty) = attr("type")
                    && ty.as_bytes().iter().any(u8::is_ascii_uppercase)
                {
                    controls.push((id, ty.to_ascii_lowercase()));
                }
            }
            "img" if attr("width").is_none() || attr("height").is_none() => {
                if let Some(src) = attr("src")
                    && let Some((width, height)) = image_size(src)
                    && width > 0
                    && height > 0
                {
                    images.push((id, width, height));
                }
            }
            "link" => {
                let mut rel = attr("rel").unwrap_or_default().split_ascii_whitespace();
                if rel.clone().any(|v| v.eq_ignore_ascii_case("stylesheet"))
                    && !rel.any(|v| v.eq_ignore_ascii_case("alternate"))
                    && attr("disabled").is_none()
                    && attr("type")
                        .is_none_or(|t| t.is_empty() || t.eq_ignore_ascii_case("text/css"))
                {
                    links.push(id);
                }
            }
            _ => {}
        }
    }
    if !controls.is_empty() {
        let mut dom = doc.mutate();
        for (id, ty) in controls {
            let attr = blitz_dom::QualName::new(None, blitz_dom::ns!(), "type".into());
            dom.set_attribute(id, attr, &ty);
        }
    }
    for (id, width, height) in images {
        doc.get_node_mut(id)
            .unwrap()
            .element_data_mut()
            .unwrap()
            .special_data = image_metadata(width, height);
    }
    if links.is_empty() {
        return Ok(());
    }

    // Charge embedded style elements and attributes before reading linked CSS.
    let mut remaining = validate_dom(doc)?;
    for id in links {
        let el = doc.tree()[id].element_data().unwrap();
        let href = el
            .attr(LocalName::from("href"))
            .unwrap_or_default()
            .trim_ascii();
        let media = el
            .attr(LocalName::from("media"))
            .unwrap_or_default()
            .trim_ascii();
        let css = match stylesheet(href, media, remaining) {
            Ok(css) => css,
            Err(HtmlError::ResourceDenied) => {
                policy.denied.store(true, Ordering::Relaxed);
                continue;
            }
            Err(error) => return Err(error),
        };
        remaining = remaining.checked_sub(css.len()).ok_or_else(|| {
            HtmlError::ResourceLimit(format!("CSS bytes: {} > remaining {remaining}", css.len()))
        })?;

        if css.contains(":hover") || css.contains(":active") {
            policy.pointer_styles.store(true, Ordering::Relaxed);
        }
        // Keep author cascade order and resolve url(...) against the linked
        // stylesheet's own directory. Never parse CSS bytes as HTML.
        doc.set_base_url(&format!("{DOCUMENT_BASE}{href}"));
        let sheet = doc.make_stylesheet(css, Origin::Author);
        doc.set_base_url(DOCUMENT_BASE);
        doc.add_stylesheet_for_node(sheet, id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::Document;
    use gpui_html_protocol::{DrawOp, HtmlTheme, SceneHeader, Viewport};

    #[test]
    fn metadata_and_linked_styles_survive_relayout() {
        let mut view = Viewport::default();
        let theme = HtmlTheme::default();
        let mut doc = Document::new_with_resources(
            r#"<link rel=stylesheet href='css/examples.css'>
               <link rel=stylesheet disabled href='disabled.css'>
               <img src='portrait.png'><img src='missing.png'>"#,
            &view,
            &theme,
            |href, _, _| {
                assert_eq!(href, "css/examples.css");
                Ok("img { max-width: 50px }".to_owned())
            },
            |src| (src == "portrait.png").then_some((80, 120)),
        )
        .unwrap();
        for width in [500., 640.] {
            view.width = width;
            let scene = doc.render(SceneHeader::default(), &view, &theme).unwrap();
            let sizes: Vec<_> = scene
                .ops
                .iter()
                .filter_map(|op| match op {
                    DrawOp::Image { rect, .. } => Some((rect.width, rect.height)),
                    _ => None,
                })
                .collect();
            assert_eq!(sizes, [(50., 75.), (50., 25.)]);
        }
    }
}
