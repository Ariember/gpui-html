//! Native six-tab GPUI HTML preview workbench and `--bench` automation host.

mod bench;
mod fixtures;
mod ui;

use anyhow::{Context as _, Result, anyhow};
use gpui_html::{HtmlConfig, HtmlServices, HtmlSession, ProjectRoot};
use gpui_kit::component::TitleBar;
use gpui_kit::{AppContext as _, Bounds, TaskExt as _, WindowBounds, WindowOptions, px, size};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use ui::{GalleryMode, GalleryView};

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliArgs {
    bench: bool,
    fixtures: PathBuf,
    retain_all: bool,
    interactive: bool,
}

fn parse_args<I>(args: I) -> Result<Option<CliArgs>>
where
    I: IntoIterator<Item = String>,
{
    let mut bench = false;
    let mut fixtures: Option<PathBuf> = None;
    let mut retain_all = false;
    let mut interactive = false;

    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--bench" => bench = true,
            "--retain-all" => retain_all = true,
            "--interactive" => interactive = true,
            "--fixtures" => {
                let value = iter
                    .next()
                    .ok_or_else(|| anyhow!("`--fixtures` requires a directory path"))?;
                fixtures = Some(PathBuf::from(value));
            }
            "--help" | "-h" => {
                println!(
                    "Usage: html-gallery [--bench] [--fixtures <DIR>] [--retain-all] [--interactive]"
                );
                return Ok(None);
            }
            other if other.starts_with("--fixtures=") => {
                let value = &other["--fixtures=".len()..];
                if value.is_empty() {
                    return Err(anyhow!("`--fixtures=` requires a non-empty path"));
                }
                fixtures = Some(PathBuf::from(value));
            }
            other => return Err(anyhow!("unknown CLI argument: {other}")),
        }
    }

    let fixtures = fixtures.unwrap_or_else(default_fixtures_path);
    Ok(Some(CliArgs {
        bench,
        fixtures,
        retain_all,
        interactive,
    }))
}

fn default_fixtures_path() -> PathBuf {
    let direct = Path::new("fixtures/html");
    if direct.is_dir() {
        return direct.to_path_buf();
    }
    let from_example = Path::new("../../fixtures/html");
    if from_example.is_dir() {
        return from_example.to_path_buf();
    }
    direct.to_path_buf()
}

fn build_config(retain_all: bool) -> Result<HtmlConfig> {
    let mut config = HtmlConfig::default();
    if retain_all {
        config.max_warm_tabs = 5;
        config.warm_ttl_ms = 86_400_000;
    }
    config
        .validate()
        .map_err(|err| anyhow!("invalid HtmlConfig: {err}"))?;
    Ok(config)
}

fn main() -> Result<()> {
    let Some(args) = parse_args(std::env::args().skip(1))? else {
        return Ok(());
    };

    let mut config = build_config(args.retain_all)?;
    if !args.bench {
        config.max_visible_tabs = 2;
    }
    let root = ProjectRoot::new(&args.fixtures)
        .with_context(|| "failed to open fixtures root (pass --fixtures <DIR>)")?;

    // Normal mode may preload all six fixtures before starting GPUI;
    // benchmark mode strictly defers fixture reads until `open <n>`.
    let preloaded = if args.bench {
        Vec::new()
    } else {
        fixtures::preload_default_pages(&root)
    };
    let bench_rx = args.bench.then(bench::start_stdin_reader);

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let window_size = if args.bench {
                size(px(1920.), px(1080.))
            } else {
                size(px(1380.), px(880.))
            };
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    window_size,
                    cx,
                ))),
                focus: !args.bench,
                window_min_size: Some(size(px(840.), px(540.))),
                ..TitleBar::window_options()
            };

            let session_root = Arc::new(root.clone());
            let mode = GalleryMode {
                bench: args.bench,
                retain_all: args.retain_all,
                interactive_6: args.interactive,
            };

            gpui_kit::open_window(options, cx, move |window, cx| {
                let session = cx.new(|cx| {
                    HtmlSession::new(config, HtmlServices::new(session_root), cx)
                        .with_author_defaults(true)
                });
                let view =
                    cx.new(|cx| GalleryView::new(session, root, preloaded, mode, window, cx));
                if let Some(rx) = bench_rx {
                    bench::spawn_bench_loop(view.downgrade(), rx, cx);
                }
                view
            })
            .detach_and_log_err(cx);
        });

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_flags_and_retain_all_config() {
        let parsed = parse_args([
            "--bench".to_owned(),
            "--fixtures".to_owned(),
            "fixtures/html".to_owned(),
            "--retain-all".to_owned(),
            "--interactive".to_owned(),
        ])
        .expect("args should parse")
        .expect("should not exit on help");

        assert!(parsed.bench);
        assert_eq!(parsed.fixtures, PathBuf::from("fixtures/html"));
        assert!(parsed.retain_all);
        assert!(parsed.interactive);

        let cfg = build_config(true).expect("retain-all config should validate");
        assert_eq!(cfg.max_warm_tabs, 5);
        assert_eq!(cfg.warm_ttl_ms, 86_400_000);
    }

    #[test]
    fn rejects_unknown_cli_args() {
        assert!(parse_args(["--bogus".to_owned()]).is_err());
        assert!(parse_args(["--fixtures".to_owned()]).is_err());
    }
}
