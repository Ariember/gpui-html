//! Fixture catalog and controlled loading via [`ProjectRoot`] + [`ResourceResolver`].

use gpui_html::{HtmlError, MAX_HTML, ProjectRoot, ResourceResolver, TabId};
use std::sync::Arc;

pub const STYLESHEET_LINK: &str = r#"<link rel="stylesheet" href="./styles.css">"#;

/// Static metadata for one of the six gallery / benchmark fixture pages.
#[derive(Clone, Copy, Debug)]
pub struct PageSpec {
    pub id: TabId,
    pub dir: &'static str,
    pub zh_title: &'static str,
    pub en_title: &'static str,
    pub static_entry: &'static str,
    pub interactive_entry: &'static str,
    pub summary: &'static str,
}

/// Canonical six-tab corpus matching `fixtures/html/manifest.json`.
pub const PAGES: [PageSpec; 6] = [
    PageSpec {
        id: 1,
        dir: "01-report",
        zh_title: "01 报告",
        en_title: "Report",
        static_entry: "01-report/index.html",
        interactive_entry: "01-report/index.html",
        summary: "60 段中英文排版、锚点跳转与跨行复制",
    },
    PageSpec {
        id: 2,
        dir: "02-table",
        zh_title: "02 表格",
        en_title: "Table",
        static_entry: "02-table/index.html",
        interactive_entry: "02-table/index.html",
        summary: "200×8 宽表横向溢出与链接命中",
    },
    PageSpec {
        id: 3,
        dir: "03-layout",
        zh_title: "03 布局",
        en_title: "Layout",
        static_entry: "03-layout/index.html",
        interactive_entry: "03-layout/index.html",
        summary: "40 卡片 Flex/Grid、CSS 变量与断点",
    },
    PageSpec {
        id: 4,
        dir: "04-images",
        zh_title: "04 图片",
        en_title: "Images",
        static_entry: "04-images/index.html",
        interactive_entry: "04-images/index.html",
        summary: "6 张 1600×900 本地图复用与破图占位",
    },
    PageSpec {
        id: 5,
        dir: "05-code",
        zh_title: "05 代码",
        en_title: "Code",
        static_entry: "05-code/index.html",
        interactive_entry: "05-code/index.html",
        summary: "1,500 行代码、Emoji 与组合字素",
    },
    PageSpec {
        id: 6,
        dir: "06-interactive",
        zh_title: "06 交互",
        en_title: "Interactive",
        static_entry: "06-interactive/static.html",
        interactive_entry: "06-interactive/benchmark.html",
        summary: "计数器、中文输入、Promise 与受控定时器",
    },
];

/// Resolved inline HTML snapshot and its relative directory base.
#[derive(Clone, Debug)]
pub struct LoadedPage {
    pub tab: TabId,
    pub html: Arc<str>,
    pub base: String,
    pub source_path: String,
}

pub fn page_spec(tab: TabId) -> Option<&'static PageSpec> {
    PAGES.iter().find(|spec| spec.id == tab)
}

/// Replaces the fixed fixture stylesheet link with an inline `<style>` block.
pub fn inline_stylesheet(html: &str, css: &str) -> String {
    if !html.contains(STYLESHEET_LINK) {
        return html.to_owned();
    }
    let replacement = format!("<style>\n{css}\n</style>");
    html.replace(STYLESHEET_LINK, &replacement)
}

/// Static fixtures exercise the component's own stylesheet resolver. Bundle
/// only the trusted interactive fixture, whose helper has no file access.
pub fn load_page(
    root: &ProjectRoot,
    tab: TabId,
    interactive_6: bool,
) -> Result<LoadedPage, HtmlError> {
    let spec = page_spec(tab).ok_or(HtmlError::UnknownTab)?;
    let entry = if tab == 6 && interactive_6 {
        spec.interactive_entry
    } else {
        spec.static_entry
    };

    let (bytes, base, source_path) = match ResourceResolver::read(root, entry, MAX_HTML) {
        Ok(bytes) => (bytes, spec.dir.to_owned(), entry.to_owned()),
        Err(HtmlError::ResourceDenied) => {
            // Support control corpora (`controls/six-blank`, `controls/six-identical`)
            // whose directories are numbered `01/index.html` .. `06/index.html`.
            let fallback_base = format!("{tab:02}");
            let fallback_entry = format!("{fallback_base}/index.html");
            let bytes = ResourceResolver::read(root, &fallback_entry, MAX_HTML)?;
            (bytes, fallback_base, fallback_entry)
        }
        Err(err) => return Err(err),
    };

    let raw_html = String::from_utf8(bytes)
        .map_err(|_| HtmlError::EngineError(format!("fixture `{source_path}` is not UTF-8")))?;

    let final_html = if tab == 6 && interactive_6 && raw_html.contains(STYLESHEET_LINK) {
        let css_path = format!("{base}/styles.css");
        let css_bytes = ResourceResolver::read(root, &css_path, MAX_HTML)?;
        let css = String::from_utf8(css_bytes)
            .map_err(|_| HtmlError::EngineError(format!("stylesheet `{css_path}` is not UTF-8")))?;
        let merged = inline_stylesheet(&raw_html, &css);
        if merged.len() > MAX_HTML {
            return Err(HtmlError::ParseLimit(format!(
                "inlined HTML {} bytes exceeds limit {MAX_HTML}",
                merged.len()
            )));
        }
        merged
    } else {
        raw_html
    };

    Ok(LoadedPage {
        tab,
        html: Arc::from(final_html),
        base,
        source_path,
    })
}

/// Preloads all six pages for normal interactive gallery startup (tab 6 uses `benchmark.html`).
pub fn preload_default_pages(root: &ProjectRoot) -> Vec<(TabId, Result<LoadedPage, HtmlError>)> {
    PAGES
        .iter()
        .map(|spec| (spec.id, load_page(root, spec.id, true)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_stylesheet_replaces_fixed_link_tag() {
        let html = format!("<!doctype html><head>{STYLESHEET_LINK}</head><body><p>ok</p></body>");
        let merged = inline_stylesheet(&html, "body { color: #222; }");
        assert!(!merged.contains(STYLESHEET_LINK));
        assert!(merged.contains("<style>\nbody { color: #222; }\n</style>"));
    }

    #[test]
    fn inline_stylesheet_leaves_pages_without_link_unchanged() {
        let html = "<!doctype html><head><title>blank</title></head><body></body>";
        assert_eq!(inline_stylesheet(html, "body {}"), html);
    }

    #[test]
    fn page_specs_cover_tabs_one_through_six() {
        for id in 1..=6 {
            let spec = page_spec(id).expect("tab spec should exist");
            assert_eq!(spec.id, id);
        }
        assert!(page_spec(0).is_none());
        assert!(page_spec(7).is_none());
    }
}
