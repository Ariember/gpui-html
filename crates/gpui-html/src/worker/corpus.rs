//! Local corpus audit. Never include source text, paths, URLs or diagnostics
//! supplied by a document in the exported result. Each page gets a fresh root.
use super::*;
use crate::ProjectRoot;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn pages(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let path = entry.path();
        if ty.is_dir() {
            pages(&path, out)?;
        } else if ty.is_file()
            && path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm")
            })
        {
            out.push(path);
        }
    }
    Ok(())
}

fn inspect(path: &Path, domain: u64) -> Result<SceneSnapshot, HtmlError> {
    let resolver = ProjectRoot::new(path.parent().ok_or(HtmlError::ResourceDenied)?)?;
    let file = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(HtmlError::ResourceDenied)?;
    let bytes = resolver.read(file, MAX_HTML)?;
    let html = String::from_utf8(bytes).map_err(|_| HtmlError::ParseLimit("UTF-8".into()))?;
    let config = HtmlConfig::default();
    let req = Request {
        stamp: Stamp {
            generation: domain,
            ..Default::default()
        },
        html: html.into(),
        base: String::new(),
        script: false,
        view: Viewport {
            width: 1920.,
            height: 1080.,
            ..Default::default()
        },
        theme: HtmlTheme::default(),
        jump: None,
        pointer: None,
        epoch: 0,
    };
    let header = SceneHeader {
        stamp: req.stamp,
        ..Default::default()
    };
    let mut owned = Owned {
        generation: domain,
        layout: 0,
        backend: create(&req, header, &config, &resolver)?,
    };
    let mut scene = render(&mut owned, &req, header, None, &mut None, &resolver)?;
    images::populate(&mut scene, domain, "", &resolver, &config);
    Ok(scene)
}

type Counts = std::collections::BTreeMap<&'static str, usize>;
fn increment(counts: &mut Counts, key: &'static str) {
    *counts.entry(key).or_default() += 1;
}

fn report(counts: &mut Counts, scene: &SceneSnapshot) {
    increment(counts, "rendered");
    for (condition, key) in [
        (scene.ops.is_empty(), "no_ops"),
        (!scene.images.is_empty(), "with_images"),
        (!scene.runs.is_empty(), "with_text"),
        (scene.diagnostics.is_empty(), "without_diagnostics"),
    ] {
        if condition {
            increment(counts, key);
        }
    }
    for (prefix, group) in [
        ("NeedsBrowser", "needs_browser"),
        ("ResourceDenied", "denied"),
        ("ResourceLimit", "resource_limits"),
    ] {
        if scene.diagnostics.iter().any(|d| d.starts_with(prefix)) {
            increment(counts, group);
        }
    }
}

#[test]
fn static_corpus() {
    let external = std::env::var_os("GPUI_HTML_LOCAL_CORPUS");
    let root = external
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/html"));
    if external.is_none() && !root.is_dir() {
        return;
    }
    let mut docs = Vec::new();
    pages(&root, &mut docs).expect("read local corpus");
    assert!(!docs.is_empty());
    docs.sort();
    let mut counts = Counts::new();
    let total = docs.len();
    let mut failed = false;
    let mut standalone = Counts::new();
    for (i, path) in docs.iter().enumerate() {
        // Artifact stores may use .html slots for binary attachments, plain
        // snippets and source files. Never count images as rejected documents.
        use std::io::Read;
        let mut header = [0; 1024];
        let n = fs::File::open(path)
            .expect("read sample")
            .read(&mut header)
            .expect("read header");
        let header = &header[..n];
        if image::guess_format(header).is_ok() {
            increment(&mut counts, "binary_image");
            continue;
        }
        let prefix = String::from_utf8_lossy(header).to_ascii_lowercase();
        let full = prefix.contains("<!doctype html") || prefix.contains("<html");
        if full {
            *standalone.entry("documents").or_default() += 1;
        }
        if path.metadata().expect("read metadata").len() > MAX_HTML as u64 {
            increment(&mut counts, "oversize");
            continue;
        }
        match catch_unwind(AssertUnwindSafe(|| inspect(path, (i + 1) as u64))) {
            Ok(Ok(scene)) => {
                report(&mut counts, &scene);
                if full {
                    report(&mut standalone, &scene);
                }
            }
            Ok(Err(HtmlError::ResourceLimit(_))) => increment(&mut counts, "rejected_resource"),
            Ok(Err(HtmlError::ParseLimit(_))) => increment(&mut counts, "rejected_parse"),
            Ok(Err(HtmlError::ResourceDenied)) => increment(&mut counts, "rejected_path"),
            Ok(Err(_)) => {
                failed = true;
                increment(&mut counts, "other_error");
                eprintln!("unexpected error at sample {}", i + 1);
            }
            Err(_) => {
                failed = true;
                increment(&mut counts, "panic");
                eprintln!("panic at sample {}", i + 1);
            }
        }
    }
    println!(
        "CORPUS {}",
        serde_json::json!({"external":external.is_some(),"total":total,"pages":counts,"standalone":standalone})
    );
    assert!(!failed, "unexpected document failure");
    assert!(counts.get("rendered").copied().unwrap_or(0) > 0);
    if external.is_none() {
        assert_eq!(counts.get("rendered").copied().unwrap_or(0), total);
    }
}
