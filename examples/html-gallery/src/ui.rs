//! Native six-tab bilingual (中英文) HTML preview workbench built on GPUI Kit 1.2.0.

use crate::fixtures::{LoadedPage, PAGES, load_page, page_spec};
use gpui_html::{
    EventKind, HtmlError, HtmlEvent, HtmlMetricsSnapshot, HtmlSession, HtmlSource, HtmlView,
    OpenOptions, ProjectRoot, TabId, TabState, services::validate_link,
};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, Theme,
    ThemeMode, TitleBar,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    separator::Separator,
    status_bar::StatusBar,
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px,
};
use std::collections::HashMap;

/// Startup mode flags passed from CLI.
#[derive(Clone, Copy, Debug)]
pub struct GalleryMode {
    pub bench: bool,
    pub retain_all: bool,
    pub interactive_6: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoticeLevel {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug)]
struct Notice {
    level: NoticeLevel,
    message: SharedString,
    offer_source: bool,
    offer_retry: bool,
}

/// Root view of the native six-tab preview workbench.
pub struct GalleryView {
    session: Entity<HtmlSession>,
    root: ProjectRoot,
    mode: GalleryMode,
    open_tabs: Vec<TabId>,
    active: Option<TabId>,
    loaded: HashMap<TabId, LoadedPage>,
    titles: HashMap<TabId, String>,
    tab_diagnostics: HashMap<TabId, HtmlError>,
    find_open: bool,
    find_input: Entity<InputState>,
    show_source: bool,
    show_diagnostics: bool,
    notice: Option<Notice>,
    interactive_conflict_tab: Option<TabId>,
    last_external_url: Option<String>,
    hovered_link: Option<String>,
    split: Option<(TabId, Entity<HtmlSession>, Subscription)>,
    _subscriptions: Vec<Subscription>,
}

impl GalleryView {
    pub fn new(
        session: Entity<HtmlSession>,
        root: ProjectRoot,
        preloaded: Vec<(TabId, Result<LoadedPage, HtmlError>)>,
        mode: GalleryMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let find_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("页内查找 / Find in page…"));

        let observe_session = cx.observe(&session, |_, _, cx| cx.notify());

        let subscribe_session = cx.subscribe_in(
            &session,
            window,
            |this, _, event: &HtmlEvent, window, cx| {
                this.handle_session_event(event, window, cx);
            },
        );

        let subscribe_find = cx.subscribe_in(
            &find_input,
            window,
            |this, input, event: &InputEvent, _window, cx| match event {
                InputEvent::Change | InputEvent::PressEnter { .. } => {
                    let query = input.read(cx).value().to_string();
                    let previous = matches!(event, InputEvent::PressEnter { shift: true, .. });
                    this.run_find(&query, previous, cx);
                }
                InputEvent::Focus | InputEvent::Blur => {}
            },
        );

        let mut view = Self {
            session,
            root,
            mode,
            open_tabs: Vec::new(),
            active: None,
            loaded: HashMap::new(),
            titles: HashMap::new(),
            tab_diagnostics: HashMap::new(),
            find_open: false,
            find_input,
            show_source: false,
            show_diagnostics: false,
            notice: None,
            interactive_conflict_tab: None,
            last_external_url: None,
            hovered_link: None,
            split: None,
            _subscriptions: vec![observe_session, subscribe_session, subscribe_find],
        };

        // Normal mode opens all six preloaded tabs (tab 6 uses benchmark.html) and activates tab 1.
        // Bench mode starts with an empty window and defers loading until `open <n>`.
        if !mode.bench {
            for (tab, result) in preloaded {
                match result {
                    Ok(page) => {
                        if let Err(err) = view.open_loaded(page, false, cx) {
                            view.tab_diagnostics.insert(tab, err.clone());
                            view.set_error_notice(&err, false);
                        }
                    }
                    Err(err) => {
                        view.tab_diagnostics.insert(tab, err.clone());
                        view.set_error_notice(&err, false);
                    }
                }
            }
            if let Some(&first) = view.open_tabs.first()
                && let Err(err) = view.activate_tab(first, cx)
            {
                view.set_error_notice(&err, true);
            }
        }

        view
    }

    // --- Accessors used by the async benchmark driver ---

    pub fn session(&self) -> &Entity<HtmlSession> {
        &self.session
    }

    pub fn project_root(&self) -> &ProjectRoot {
        &self.root
    }

    pub fn mode(&self) -> GalleryMode {
        self.mode
    }

    pub fn active_tab(&self) -> Option<TabId> {
        self.active
    }

    pub fn metrics(&self, cx: &App) -> HtmlMetricsSnapshot {
        self.session.read(cx).metrics()
    }

    pub fn tab_state(&self, tab: TabId, cx: &App) -> Option<TabState> {
        self.session.read(cx).state(tab)
    }

    pub fn is_painted(&self, tab: TabId, cx: &App) -> bool {
        self.session.read(cx).is_painted(tab)
    }

    pub fn tab_error(&self, tab: TabId, cx: &App) -> Option<HtmlError> {
        self.session
            .read(cx)
            .error(tab)
            .or_else(|| self.tab_diagnostics.get(&tab).cloned())
    }

    pub fn clear_tab_diagnostic(&mut self, tab: TabId) {
        self.tab_diagnostics.remove(&tab);
    }

    pub fn bench_open_and_activate(
        &mut self,
        page: LoadedPage,
        cx: &mut Context<Self>,
    ) -> Result<(), HtmlError> {
        self.open_loaded(page, true, cx)
    }

    pub fn bench_activate(&mut self, tab: TabId, cx: &mut Context<Self>) -> Result<(), HtmlError> {
        self.activate_tab(tab, cx)
    }

    pub fn bench_split(&mut self, open: bool, cx: &mut Context<Self>) -> Result<(), HtmlError> {
        if open {
            let id = self.active.ok_or(HtmlError::UnknownTab)?;
            if self.split.is_some() {
                return Err(HtmlError::Busy);
            }
            let mut config = crate::build_config(self.mode.retain_all)
                .map_err(|e| HtmlError::InvalidConfig(e.to_string()))?;
            config.max_visible_tabs = 2;
            let panel = self.session.update(cx, |s, cx| {
                s.configure(config, cx)?;
                let panel = s.split(id, cx)?;
                if !matches!(s.split(id, cx), Err(HtmlError::ResourceLimit(_))) {
                    return Err(HtmlError::EngineError("split panel limit".into()));
                }
                Ok(panel)
            })?;
            let sub = cx.observe(&panel, |_, _, cx| cx.notify());
            self.split = Some((id, panel, sub));
        } else if let Some((id, panel, _)) = self.split.take() {
            panel.update(cx, |s, cx| s.close(id, cx))?;
        }
        cx.notify();
        Ok(())
    }

    pub fn split_state(&self, cx: &App) -> String {
        let Some((id, panel, _)) = &self.split else {
            return "panel absent".into();
        };
        let Some(tab) = self.active else {
            return "active tab absent".into();
        };
        let state = |s: &HtmlSession, id| {
            let v = s.viewport(id);
            format!(
                "{:?} painted={} {:.2}x{:.2} frames={}",
                s.state(id),
                s.is_painted(id),
                v.width,
                v.height,
                s.metrics().frames
            )
        };
        format!(
            "left {} right {}",
            state(self.session.read(cx), tab),
            state(panel.read(cx), *id)
        )
    }
    pub fn split_ready(&self, cx: &App) -> bool {
        let Some((id, panel, _)) = &self.split else {
            return false;
        };
        let Some(active) = self.active else {
            return false;
        };
        let left = self.session.read(cx);
        let right = panel.read(cx);
        left.is_painted(active)
            && right.is_painted(*id)
            && right.metrics().active_docs == 1
            && right.metrics().helper_processes == 0
            && match (left.scene(active), right.scene(*id)) {
                (Some(a), Some(b)) => {
                    a.header.stamp.session != b.header.stamp.session
                        && (a.viewport.width - b.viewport.width).abs() <= 2.
                }
                _ => false,
            }
    }

    pub fn bench_close_all(&mut self, cx: &mut Context<Self>) -> Result<(), HtmlError> {
        self.bench_split(false, cx)?;
        let mut to_close = self.open_tabs.clone();
        for id in 1..=6 {
            if self.session.read(cx).state(id).is_some() && !to_close.contains(&id) {
                to_close.push(id);
            }
        }
        let mut first_err = None;
        for id in to_close {
            if let Err(err) = self.session.update(cx, |s, cx| s.close(id, cx))
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        self.open_tabs.clear();
        self.loaded.clear();
        self.titles.clear();
        self.active = None;
        self.interactive_conflict_tab = None;
        self.tab_diagnostics.clear();
        cx.notify();
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    // --- Core workbench state transitions ---

    fn open_loaded(
        &mut self,
        page: LoadedPage,
        activate: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), HtmlError> {
        let tab = page.tab;
        self.tab_diagnostics.remove(&tab);
        self.loaded.insert(tab, page.clone());
        let opts = OpenOptions {
            base: page.base,
            ..Default::default()
        };
        self.session.update(cx, |s, cx| {
            s.open(tab, HtmlSource::Inline(page.html), opts, cx)
        })?;
        if !self.open_tabs.contains(&tab) {
            self.open_tabs.push(tab);
            self.open_tabs.sort_unstable();
        }
        if activate {
            self.activate_tab(tab, cx)?;
        } else {
            cx.notify();
        }
        Ok(())
    }

    fn activate_tab(&mut self, tab: TabId, cx: &mut Context<Self>) -> Result<(), HtmlError> {
        self.tab_diagnostics.remove(&tab);
        self.interactive_conflict_tab = None;
        self.session.update(cx, |s, cx| s.activate(tab, cx))?;
        if !self.open_tabs.contains(&tab) {
            self.open_tabs.push(tab);
            self.open_tabs.sort_unstable();
        }
        self.active = Some(tab);
        self.hovered_link = None;
        cx.notify();
        Ok(())
    }

    fn toggle_split(&mut self, cx: &mut Context<Self>) {
        if self.split.take().is_none()
            && let Some(id) = self.active
        {
            match self.session.update(cx, |s, cx| s.split(id, cx)) {
                Ok(panel) => {
                    let sub = cx.subscribe(&panel, |this, _, event: &HtmlEvent, cx| {
                        match &event.kind {
                            EventKind::Diagnostic(e) => this.set_error_notice(e, false),
                            EventKind::LinkRequested(url) => {
                                if let Ok(safe) = validate_link(url)
                                    && !safe.starts_with('#')
                                {
                                    cx.open_url(&safe);
                                }
                            }
                            EventKind::LinkHovered(url) => this.hovered_link = url.clone(),
                            _ => return,
                        }
                        cx.notify();
                    });
                    self.split = Some((id, panel, sub));
                }
                Err(e) => self.set_error_notice(&e, false),
            }
        }
        cx.notify();
    }

    fn close_tab(&mut self, tab: TabId, cx: &mut Context<Self>) {
        if self.split.as_ref().is_some_and(|(id, _, _)| *id == tab) {
            self.split = None;
        }
        if let Err(err) = self.session.update(cx, |s, cx| s.close(tab, cx)) {
            self.set_error_notice(&err, false);
            return;
        }
        self.open_tabs.retain(|&id| id != tab);
        self.loaded.remove(&tab);
        self.titles.remove(&tab);
        self.tab_diagnostics.remove(&tab);
        if self.interactive_conflict_tab == Some(tab) {
            self.interactive_conflict_tab = None;
        }
        if self.active == Some(tab) {
            self.active = None;
            if let Some(&next) = self.open_tabs.first()
                && let Err(err) = self.activate_tab(next, cx)
            {
                self.set_error_notice(&err, true);
            }
        }
        cx.notify();
    }

    fn reopen_tab(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let use_interactive_6 = !self.mode.bench || self.mode.interactive_6;
        match load_page(&self.root, tab, use_interactive_6) {
            Ok(page) => {
                if let Err(err) = self.open_loaded(page, true, cx) {
                    self.tab_diagnostics.insert(tab, err.clone());
                    self.set_error_notice(&err, true);
                } else {
                    self.notice = None;
                }
            }
            Err(err) => {
                self.tab_diagnostics.insert(tab, err.clone());
                self.set_error_notice(&err, true);
            }
        }
        cx.notify();
    }

    fn reopen_all_tabs(&mut self, cx: &mut Context<Self>) {
        let use_interactive_6 = !self.mode.bench || self.mode.interactive_6;
        for spec in PAGES {
            if self.open_tabs.contains(&spec.id) {
                continue;
            }
            match load_page(&self.root, spec.id, use_interactive_6) {
                Ok(page) => {
                    if let Err(err) = self.open_loaded(page, false, cx) {
                        self.tab_diagnostics.insert(spec.id, err.clone());
                        self.set_error_notice(&err, false);
                    }
                }
                Err(err) => {
                    self.tab_diagnostics.insert(spec.id, err.clone());
                    self.set_error_notice(&err, false);
                }
            }
        }
        if self.active.is_none()
            && let Some(&first) = self.open_tabs.first()
            && let Err(err) = self.activate_tab(first, cx)
        {
            self.set_error_notice(&err, true);
        }
        cx.notify();
    }

    fn handle_session_event(
        &mut self,
        event: &HtmlEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = event.stamp.tab;
        match &event.kind {
            EventKind::Ready => {
                self.tab_diagnostics.remove(&tab);
                if self.active == Some(tab)
                    && self
                        .notice
                        .as_ref()
                        .is_some_and(|n| n.level == NoticeLevel::Error)
                {
                    self.notice = None;
                }
            }
            EventKind::TitleChanged(title) => {
                if !title.is_empty() {
                    self.titles.insert(tab, title.clone());
                }
            }
            EventKind::FindRequested => {
                self.open_find_bar(window, cx);
            }
            EventKind::LinkHovered(url) => {
                if self.active == Some(tab) {
                    self.hovered_link = url.clone();
                    cx.notify();
                }
            }
            EventKind::LinkRequested(href) => {
                // Only validated external http/https URLs from explicit user clicks open via OS browser.
                match validate_link(href) {
                    Ok(safe_url)
                        if safe_url.starts_with("http://") || safe_url.starts_with("https://") =>
                    {
                        self.last_external_url = Some(safe_url.clone());
                        cx.open_url(&safe_url);
                        self.notice = Some(Notice {
                            level: NoticeLevel::Info,
                            message: format!(
                                "已请求系统浏览器打开外部链接 / Opened external URL: {safe_url}"
                            )
                            .into(),
                            offer_source: false,
                            offer_retry: false,
                        });
                    }
                    _ => {
                        self.notice = Some(Notice {
                            level: NoticeLevel::Warning,
                            message: "链接未通过 http/https 安全校验，已阻止打开 / Blocked non-http(s) link."
                                .into(),
                            offer_source: false,
                            offer_retry: false,
                        });
                    }
                }
            }
            EventKind::ScriptStateChanged(active) => {
                if *active {
                    self.interactive_conflict_tab = None;
                    self.notice = Some(Notice {
                        level: NoticeLevel::Info,
                        message: format!(
                            "标签 #{tab} 已授权启用交互脚本 / Interactive script active on tab #{tab}"
                        )
                        .into(),
                        offer_source: false,
                        offer_retry: false,
                    });
                } else {
                    self.notice = Some(Notice {
                        level: NoticeLevel::Info,
                        message: "已停止交互并返回静态预览，临时 JS 状态已清空 / Returned to static preview."
                            .into(),
                        offer_source: false,
                        offer_retry: false,
                    });
                }
            }
            EventKind::Diagnostic(err) => {
                self.tab_diagnostics.insert(tab, err.clone());
                if !self.mode.bench {
                    self.set_error_notice(err, true);
                }
            }
            EventKind::NeedsBrowser => {
                self.notice = Some(Notice {
                    level: NoticeLevel::Warning,
                    message: "当前未配置独立完整浏览器宿主，仅支持点击受校验的 http/https 外链时调用系统浏览器 / Full browser host unavailable."
                        .into(),
                    offer_source: false,
                    offer_retry: false,
                });
            }
            EventKind::ResourceDenied => {
                self.notice = Some(Notice {
                    level: NoticeLevel::Warning,
                    message: "部分子资源或相对链接被安全策略拒绝（不暴露本地绝对路径）/ Resource blocked by security policy."
                        .into(),
                    offer_source: false,
                    offer_retry: false,
                });
            }
            EventKind::Released | EventKind::SelectionChanged => {}
        }
        cx.notify();
    }

    fn set_error_notice(&mut self, err: &HtmlError, offer_retry: bool) {
        let (level, offer_source, message) = describe_error(err);
        self.notice = Some(Notice {
            level,
            message: message.into(),
            offer_source,
            offer_retry,
        });
    }

    fn open_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_open = true;
        self.find_input.update(cx, |input, cx| {
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn close_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_open = false;
        self.find_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        if let Some(tab) = self.active {
            let _ = self.session.update(cx, |s, cx| s.find(tab, "", cx));
        }
        cx.notify();
    }

    fn run_find(&mut self, query: &str, previous: bool, cx: &mut Context<Self>) {
        let Some(tab) = self.active else {
            return;
        };
        if let Err(err) = self
            .session
            .update(cx, |s, cx| s.find_in_direction(tab, query, previous, cx))
        {
            self.set_error_notice(&err, false);
        }
        cx.notify();
    }

    fn set_zoom(&mut self, ratio: f32, cx: &mut Context<Self>) {
        let Some(tab) = self.active else {
            return;
        };
        let clamped = (ratio * 100.0).round() / 100.0;
        let clamped = clamped.clamp(0.5, 3.0);
        if let Err(err) = self
            .session
            .update(cx, |s, cx| s.set_zoom(tab, clamped, cx))
        {
            self.set_error_notice(&err, false);
        }
        cx.notify();
    }

    fn toggle_reader(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active else {
            return;
        };
        let next = !self.session.read(cx).reader(tab);
        if let Err(err) = self.session.update(cx, |s, cx| s.set_reader(tab, next, cx)) {
            self.set_error_notice(&err, false);
        }
        cx.notify();
    }

    fn refresh_active(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active else {
            return;
        };
        self.tab_diagnostics.remove(&tab);
        if let Err(err) = self.session.update(cx, |s, cx| s.refresh(tab, cx)) {
            self.set_error_notice(&err, true);
        } else {
            self.notice = None;
        }
        cx.notify();
    }

    fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active else {
            return;
        };
        self.session.update(cx, |s, cx| s.copy(tab, cx));
        self.notice = Some(Notice {
            level: NoticeLevel::Info,
            message: "已将当前页面选区复制到剪贴板 / Copied selection to clipboard.".into(),
            offer_source: false,
            offer_retry: false,
        });
        cx.notify();
    }

    /// Explicit native user button handler for interactive script authorization.
    /// Web content can NEVER invoke `HtmlSession::grant`.
    fn authorize_interactive(&mut self, tab: TabId, cx: &mut Context<Self>) {
        self.tab_diagnostics.remove(&tab);
        let result = self.session.update(cx, |s, cx| {
            let grant = s.grant(tab)?;
            s.request_interactive(tab, grant, cx)
        });
        match result {
            Ok(()) => {
                self.interactive_conflict_tab = None;
                self.notice = None;
            }
            Err(HtmlError::Busy) => {
                self.interactive_conflict_tab = Some(tab);
                self.notice = Some(Notice {
                    level: NoticeLevel::Warning,
                    message: "已有其他标签运行交互会话（并发上限 1）。可保留当前交互，或停止旧会话后切换到本页 / Another interactive session is active."
                        .into(),
                    offer_source: false,
                    offer_retry: false,
                });
            }
            Err(err) => {
                self.tab_diagnostics.insert(tab, err.clone());
                self.set_error_notice(&err, false);
            }
        }
        cx.notify();
    }

    fn switch_interactive_after_stopping_other(&mut self, target: TabId, cx: &mut Context<Self>) {
        let others: Vec<TabId> = (1..=6)
            .filter(|&id| id != target && self.session.read(cx).is_interactive(id))
            .collect();
        for other in others {
            let _ = self
                .session
                .update(cx, |s, cx| s.return_to_static(other, cx));
        }
        self.interactive_conflict_tab = None;
        self.authorize_interactive(target, cx);
    }

    fn stop_interactive(&mut self, tab: TabId, cx: &mut Context<Self>) {
        self.interactive_conflict_tab = None;
        if let Err(err) = self.session.update(cx, |s, cx| s.return_to_static(tab, cx)) {
            self.set_error_notice(&err, false);
        }
        cx.notify();
    }

    fn open_in_full_browser(&mut self, cx: &mut Context<Self>) {
        if let Some(url) = self.last_external_url.clone()
            && let Ok(safe) = validate_link(&url)
            && (safe.starts_with("http://") || safe.starts_with("https://"))
        {
            cx.open_url(&safe);
            self.notice = Some(Notice {
                level: NoticeLevel::Info,
                message: format!("已通过系统浏览器打开 / Opened in system browser: {safe}").into(),
                offer_source: false,
                offer_retry: false,
            });
        } else {
            self.notice = Some(Notice {
                level: NoticeLevel::Warning,
                message: "当前为离线本地预览，未接入独立完整浏览器宿主；点击受校验的 http/https 外部链接时将调用系统浏览器打开 / No standalone full browser configured for offline local previews."
                    .into(),
                offer_source: false,
                offer_retry: false,
            });
        }
        cx.notify();
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        let next = if cx.theme().is_dark() {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        Theme::change(next, None, cx);
        cx.notify();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let primary = event.keystroke.modifiers.secondary(cx);
        if key == "escape" && self.find_open {
            self.close_find_bar(window, cx);
            cx.stop_propagation();
        } else if primary && key == "f" {
            self.open_find_bar(window, cx);
            cx.stop_propagation();
        }
    }

    // --- Rendering sections ---

    fn render_title_bar(
        &self,
        metrics: &HtmlMetricsSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_dark = cx.theme().is_dark();
        let mode_label = if self.mode.bench && self.mode.retain_all {
            "基准 · Retain-All"
        } else if self.mode.bench {
            "基准 · Bench"
        } else if self.mode.retain_all {
            "常驻 · Retain-All"
        } else {
            "静态优先 · Static-First"
        };

        TitleBar::new()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .justify_between()
                    .gap_3()
                    .pr_2()
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .child(
                                Icon::new(IconName::Globe)
                                    .xsmall()
                                    .text_color(cx.theme().primary),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground)
                                    .whitespace_nowrap()
                                    .child("GPUI HTML"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child("原生预览工作台 · Native Preview Workbench"),
                            )
                            .child(Tag::secondary().outline().small().child(mode_label)),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .mr_1()
                                    .whitespace_nowrap()
                                    .child(format!(
                                        "A:{} W:{} C:{} JS:{}",
                                        metrics.active_docs,
                                        metrics.warm_docs,
                                        metrics.cold_tabs,
                                        metrics.js_runtimes
                                    )),
                            )
                            .child(
                                Button::new("toggle-theme")
                                    .ghost()
                                    .xsmall()
                                    .compact()
                                    .icon(if is_dark {
                                        IconName::Sun
                                    } else {
                                        IconName::Moon
                                    })
                                    .label(if is_dark {
                                        "浅色 Light"
                                    } else {
                                        "深色 Dark"
                                    })
                                    .tooltip("切换明暗主题 / Toggle Light & Dark Theme")
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_theme(cx))),
                            )
                            .child(
                                Button::new("toggle-diagnostics")
                                    .ghost()
                                    .xsmall()
                                    .compact()
                                    .selected(self.show_diagnostics)
                                    .icon(IconName::Inspector)
                                    .label("诊断 Diag")
                                    .tooltip("展开/收起诊断指标面板 / Toggle Diagnostics Panel")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_diagnostics = !this.show_diagnostics;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_tab_strip(&self, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let closed_tabs: Vec<TabId> = PAGES
            .iter()
            .map(|p| p.id)
            .filter(|id| !self.open_tabs.contains(id))
            .collect();

        let tab_bar_bg = cx.theme().tab_bar;
        let tab_active_bg = cx.theme().tab_active;
        let tab_active_fg = cx.theme().tab_active_foreground;
        let tab_fg = cx.theme().tab_foreground;
        let border = cx.theme().border;
        let secondary_hover = cx.theme().secondary_hover;

        h_flex()
            .w_full()
            .min_w_0()
            .h(px(34.))
            .px_2()
            .gap_1()
            .bg(tab_bar_bg)
            .border_b_1()
            .border_color(border)
            .justify_between()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .overflow_hidden()
                    .children(self.open_tabs.iter().copied().map(|id| {
                        let selected = self.active == Some(id);
                        let state = session.state(id);
                        let interactive = session.is_interactive(id);
                        let has_err =
                            session.error(id).is_some() || self.tab_diagnostics.contains_key(&id);
                        let dot_color = state_dot_color(state, interactive, has_err, cx);
                        let spec = page_spec(id);
                        let label = spec.map_or_else(
                            || format!("Tab {id}"),
                            |s| format!("{} · {}", s.zh_title, s.en_title),
                        );

                        h_flex()
                            .id(("tab-item", id))
                            .h(px(26.))
                            .px_2()
                            .gap_1p5()
                            .rounded(cx.theme().radius)
                            .cursor_pointer()
                            .border_1()
                            .border_color(if selected {
                                border
                            } else {
                                cx.theme().transparent
                            })
                            .bg(if selected {
                                tab_active_bg
                            } else {
                                cx.theme().transparent
                            })
                            .text_color(if selected { tab_active_fg } else { tab_fg })
                            .hover(move |s| if selected { s } else { s.bg(secondary_hover) })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if let Err(err) = this.activate_tab(id, cx) {
                                    this.set_error_notice(&err, true);
                                    cx.notify();
                                }
                            }))
                            .child(
                                div()
                                    .size(px(7.))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(dot_color),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .when(selected, |d| d.font_weight(FontWeight::SEMIBOLD))
                                    .whitespace_nowrap()
                                    .child(label),
                            )
                            .when(interactive, |row| {
                                row.child(
                                    div()
                                        .px_1()
                                        .rounded(px(3.))
                                        .bg(cx.theme().warning)
                                        .text_color(cx.theme().warning_foreground)
                                        .text_xs()
                                        .child("JS"),
                                )
                            })
                            .child(
                                Button::new(("tab-close", id))
                                    .ghost()
                                    .xsmall()
                                    .compact()
                                    .icon(IconName::Close)
                                    .tooltip("关闭标签 / Close Tab")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.close_tab(id, cx);
                                    })),
                            )
                    })),
            )
            .when(!closed_tabs.is_empty(), |row| {
                row.child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .children(closed_tabs.iter().copied().take(3).map(|id| {
                            Button::new(("reopen-tab", id))
                                .ghost()
                                .xsmall()
                                .compact()
                                .icon(IconName::Plus)
                                .label(format!("{id:02}"))
                                .tooltip(format!("重新打开标签 #{id} / Reopen Tab #{id}"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.reopen_tab(id, cx);
                                }))
                        }))
                        .when(closed_tabs.len() > 1, |bar| {
                            bar.child(
                                Button::new("reopen-all-tabs")
                                    .secondary()
                                    .xsmall()
                                    .compact()
                                    .label(format!("重开全部 ({})", closed_tabs.len()))
                                    .tooltip("重新打开全部已关闭标签 / Reopen All Closed Tabs")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.reopen_all_tabs(cx);
                                    })),
                            )
                        }),
                )
            })
            .into_any_element()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let active = self.active;
        let has_tab = active.is_some();
        let zoom = active.map_or(1.0, |t| session.viewport(t).zoom);
        let reader = active.is_some_and(|t| session.reader(t));
        let interactive = active.is_some_and(|t| session.is_interactive(t));
        let state = active.and_then(|t| session.state(t));
        let can_grant = active.is_some_and(|t| {
            !interactive && state == Some(TabState::Active) && session.grant(t).is_ok()
        });
        let zoom_pct = format!("{}%", (zoom * 100.0).round() as i32);

        h_flex()
            .w_full()
            .min_w_0()
            .px_2()
            .py_1()
            .gap_1()
            .justify_between()
            .bg(cx.theme().background)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .min_w_0()
                    .gap_1()
                    .child(
                        Button::new("btn-refresh")
                            .ghost()
                            .xsmall()
                            .compact()
                            .disabled(!has_tab)
                            .icon(IconName::RefreshCw)
                            .label("刷新")
                            .tooltip("重新加载当前页 / Refresh")
                            .on_click(cx.listener(|this, _, _, cx| this.refresh_active(cx))),
                    )
                    .child(
                        Button::new("btn-copy")
                            .ghost()
                            .xsmall()
                            .compact()
                            .disabled(!has_tab)
                            .icon(IconName::Copy)
                            .label("复制")
                            .tooltip("复制选中文本 / Copy Selection (Ctrl+C)")
                            .on_click(cx.listener(|this, _, _, cx| this.copy_selection(cx))),
                    )
                    .child(Separator::vertical().h(px(16.)).mx_0p5())
                    .child(
                        Button::new("btn-zoom-out")
                            .ghost()
                            .xsmall()
                            .compact()
                            .disabled(!has_tab || zoom <= 0.51)
                            .icon(IconName::Minus)
                            .tooltip("缩小 / Zoom Out (Ctrl+-)")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_zoom(zoom - 0.1, cx);
                            })),
                    )
                    .child(
                        Button::new("btn-zoom-reset")
                            .ghost()
                            .xsmall()
                            .compact()
                            .disabled(!has_tab)
                            .label(zoom_pct)
                            .tooltip("还原 100% 缩放 / Reset Zoom (Ctrl+0)")
                            .on_click(cx.listener(|this, _, _, cx| this.set_zoom(1.0, cx))),
                    )
                    .child(
                        Button::new("btn-zoom-in")
                            .ghost()
                            .xsmall()
                            .compact()
                            .disabled(!has_tab || zoom >= 2.99)
                            .icon(IconName::Plus)
                            .tooltip("放大 / Zoom In (Ctrl++)")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_zoom(zoom + 0.1, cx);
                            })),
                    )
                    .child(Separator::vertical().h(px(16.)).mx_0p5())
                    .child(
                        Button::new("btn-reader")
                            .ghost()
                            .xsmall()
                            .compact()
                            .disabled(!has_tab)
                            .selected(reader)
                            .icon(IconName::BookOpen)
                            .label(if reader { "阅读模式" } else { "文档模式" })
                            .tooltip("切换文档样式 / 阅读模式 (Document vs Reader Mode)")
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_reader(cx))),
                    )
                    .child(
                        Button::new("btn-find")
                            .ghost()
                            .xsmall()
                            .compact()
                            .disabled(!has_tab)
                            .selected(self.find_open)
                            .icon(IconName::Search)
                            .label("查找")
                            .tooltip("页内查找 / Find in Page (Ctrl+F)")
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.find_open {
                                    this.close_find_bar(window, cx);
                                } else {
                                    this.open_find_bar(window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("btn-split")
                            .ghost().xsmall().compact()
                            .disabled(!has_tab)
                            .selected(self.split.is_some())
                            .label(if self.split.is_some() {"收起分屏"} else {"分屏"})
                            .tooltip("固定当前页的静态快照，在左侧切换标签对照")
                            .on_click(cx.listener(|this,_,_,cx|this.toggle_split(cx))),
                    )
                    .child(
                        Button::new("btn-source")
                            .ghost()
                            .xsmall()
                            .compact()
                            .disabled(!has_tab)
                            .selected(self.show_source)
                            .icon(IconName::FileText)
                            .label("源码")
                            .tooltip("查看当前页 HTML 源码 / Toggle HTML Source View")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_source = !this.show_source;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("btn-browser")
                            .ghost()
                            .xsmall()
                            .compact()
                            .icon(IconName::ExternalLink)
                            .label("完整浏览器")
                            .tooltip("用完整浏览器打开受校验外链 / Open External Link in Browser")
                            .on_click(
                                cx.listener(|this, _, _, cx| this.open_in_full_browser(cx)),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1p5()
                    .when(interactive, |bar| {
                        let tab = active.unwrap_or(1);
                        bar.child(
                            Tag::warning()
                                .small()
                                .child("交互运行中 · Interactive"),
                        )
                        .child(
                            Button::new("btn-stop-interactive")
                                .danger()
                                .xsmall()
                                .icon(IconName::Square)
                                .label("停止交互 · Stop JS")
                                .tooltip("立即撤权并终止辅助进程，返回静态预览 / Stop Script & Return to Static")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.stop_interactive(tab, cx);
                                })),
                        )
                    })
                    .when(!interactive, |bar| {
                        let tab = active.unwrap_or(1);
                        bar.child(
                            Button::new("btn-grant-interactive")
                                .primary()
                                .outline()
                                .xsmall()
                                .disabled(!can_grant)
                                .icon(IconName::Play)
                                .label("授权交互 · Enable JS")
                                .tooltip("仅由原生宿主按钮显式授权当前已就绪文档启动受控 QuickJS 辅助进程")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.authorize_interactive(tab, cx);
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_interactive_banner(
        &self,
        metrics: &HtmlMetricsSnapshot,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let session = self.session.read(cx);
        let active = self.active;
        let active_interactive = active.is_some_and(|t| session.is_interactive(t));
        let paused_tab = (1..=6).find(|&id| session.state(id) == Some(TabState::PausedScript));

        if let Some(target) = self.interactive_conflict_tab {
            return Some(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .justify_between()
                    .bg(cx.theme().warning.opacity(0.14))
                    .border_b_1()
                    .border_color(cx.theme().warning)
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .child(
                                Icon::new(IconName::TriangleAlert)
                                    .xsmall()
                                    .text_color(cx.theme().warning),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().foreground)
                                    .truncate()
                                    .child(format!(
                                        "单交互会话上限（max_sessions=1）：是否保留现有交互，或停止旧会话后在标签 #{target} 启用交互？"
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1p5()
                            .child(
                                Button::new("btn-keep-interactive")
                                    .primary()
                                    .xsmall()
                                    .label("保留当前交互")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.interactive_conflict_tab = None;
                                        this.notice = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("btn-switch-interactive")
                                    .danger()
                                    .outline()
                                    .xsmall()
                                    .label("停止后切换")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.switch_interactive_after_stopping_other(target, cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
            );
        }

        if active_interactive && let Some(tab) = active {
            let source_label = self
                .loaded
                .get(&tab)
                .map_or("inline", |p| p.source_path.as_str());
            return Some(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .justify_between()
                    .bg(cx.theme().warning.opacity(0.14))
                    .border_b_1()
                    .border_color(cx.theme().warning)
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .child(
                                Icon::new(IconName::Play)
                                    .xsmall()
                                    .text_color(cx.theme().warning),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground)
                                    .whitespace_nowrap()
                                    .child("交互预览已授权 · Interactive Mode"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(format!(
                                        "来源: {source_label} · 辅助进程: {} · 运行时: {} · 停止后将清空全部临时 JS 状态",
                                        metrics.helper_processes, metrics.js_runtimes
                                    )),
                            ),
                    )
                    .child(
                        Button::new("banner-stop-js")
                            .danger()
                            .xsmall()
                            .icon(IconName::Square)
                            .label("停止并返回静态 / Stop")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.stop_interactive(tab, cx);
                            })),
                    )
                    .into_any_element(),
            );
        }

        if let Some(tab) = paused_tab {
            let source_label = self
                .loaded
                .get(&tab)
                .map_or("inline", |p| p.source_path.as_str());
            return Some(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .justify_between()
                    .bg(cx.theme().info.opacity(0.1))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .child(
                                Icon::new(IconName::Pause)
                                    .xsmall()
                                    .text_color(cx.theme().info),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().foreground)
                                    .truncate()
                                    .child(format!(
                                        "后台标签 #{tab} ({source_label}) 处于交互暂停态（PausedScript，helper={}）",
                                        metrics.helper_processes
                                    )),
                            ),
                    )
                    .child(
                        Button::new("banner-stop-paused-js")
                            .danger()
                            .outline()
                            .xsmall()
                            .label("立即停止后台交互")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.stop_interactive(tab, cx);
                            })),
                    )
                    .into_any_element(),
            );
        }

        None
    }

    fn render_find_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.find_open {
            return None;
        }
        let (current, total) = self
            .active
            .map_or((0, 0), |id| self.session.read(cx).find_count(id));
        Some(
            h_flex()
                .w_full()
                .px_3()
                .py_1()
                .gap_2()
                .bg(cx.theme().secondary)
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div().w(px(280.)).child(
                        Input::new(&self.find_input)
                            .small()
                            .cleanable(true)
                            .prefix(IconName::Search),
                    ),
                )
                .child(format!("{current} / {total}"))
                .child(
                    Button::new("find-prev")
                        .secondary()
                        .xsmall()
                        .label("上一个 Prev")
                        .tooltip("Shift+Enter")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let query = this.find_input.read(cx).value().to_string();
                            this.run_find(&query, true, cx);
                        })),
                )
                .child(
                    Button::new("find-next")
                        .secondary()
                        .xsmall()
                        .label("下一个 Next")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let query = this.find_input.read(cx).value().to_string();
                            this.run_find(&query, false, cx);
                        })),
                )
                .child(
                    Button::new("find-close")
                        .ghost()
                        .xsmall()
                        .compact()
                        .icon(IconName::Close)
                        .tooltip("关闭查找栏 / Close Find (Esc)")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_find_bar(window, cx);
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_notice_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let active_err = self.active.and_then(|t| self.session.read(cx).error(t));
        let notice = if let Some(err) = active_err {
            let (level, offer_source, message) = describe_error(&err);
            Some(Notice {
                level,
                message: message.into(),
                offer_source,
                offer_retry: true,
            })
        } else {
            self.notice.clone()
        }?;

        let (accent, icon) = match notice.level {
            NoticeLevel::Info => (cx.theme().info, IconName::Info),
            NoticeLevel::Warning => (cx.theme().warning, IconName::TriangleAlert),
            NoticeLevel::Error => (cx.theme().danger, IconName::CircleX),
        };

        Some(
            h_flex()
                .w_full()
                .px_3()
                .py_1p5()
                .gap_2()
                .justify_between()
                .bg(accent.opacity(0.12))
                .border_b_1()
                .border_color(accent.opacity(0.5))
                .child(
                    h_flex()
                        .min_w_0()
                        .flex_1()
                        .gap_2()
                        .child(Icon::new(icon).xsmall().text_color(accent))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().foreground)
                                .truncate()
                                .child(notice.message),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .when(notice.offer_source && self.active.is_some(), |bar| {
                            bar.child(
                                Button::new("notice-view-source")
                                    .secondary()
                                    .xsmall()
                                    .label("查看源码 Source")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_source = true;
                                        cx.notify();
                                    })),
                            )
                        })
                        .when(notice.offer_retry && self.active.is_some(), |bar| {
                            bar.child(
                                Button::new("notice-retry")
                                    .secondary()
                                    .xsmall()
                                    .label("重试 Retry")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_active(cx);
                                    })),
                            )
                        })
                        .child(
                            Button::new("notice-dismiss")
                                .ghost()
                                .xsmall()
                                .compact()
                                .icon(IconName::Close)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.notice = None;
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_main_area(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(tab) = self.active else {
            return self.render_empty_state(cx);
        };

        let preview = div()
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .min_h_0()
            .min_w_0()
            .child(
                HtmlView::new(tab, self.session.clone())
                    .selectable(true)
                    .size_full(),
            );

        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .w_full()
            .child(preview)
            .when_some(self.split.as_ref(), |row, (tab, panel, _)| {
                row.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .border_l_1()
                        .child(
                            div()
                                .text_xs()
                                .px_2()
                                .py_1()
                                .child(format!("固定快照 · #{tab}")),
                        )
                        .child(
                            HtmlView::new(*tab, panel.clone())
                                .flex_1()
                                .min_h_0()
                                .w_full(),
                        ),
                )
            })
            .when(self.show_source, |row| {
                row.child(self.render_source_drawer(tab, cx))
            })
            .into_any_element()
    }

    fn render_source_drawer(&self, tab: TabId, cx: &mut Context<Self>) -> AnyElement {
        let page = self.loaded.get(&tab);
        let source_path = page.map_or("inline", |p| p.source_path.as_str());
        let html_len = page.map_or(0, |p| p.html.len());
        let excerpt: String = match page {
            Some(p) => {
                const MAX_DISPLAY: usize = 32_768;
                if p.html.len() > MAX_DISPLAY {
                    let cut = p.html.floor_char_boundary(MAX_DISPLAY);
                    format!(
                        "{}\n\n… [仅展示前 {cut} / {} 字节 / showing first {cut} bytes]",
                        &p.html[..cut],
                        p.html.len()
                    )
                } else {
                    p.html.to_string()
                }
            }
            None => "无可用源码快照 / No source snapshot available.".to_owned(),
        };

        v_flex()
            .w(px(420.))
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .border_l_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .truncate()
                            .child(format!(
                                "HTML 源码 · {source_path} ({})",
                                format_bytes(Some(html_len as u64))
                            )),
                    )
                    .child(
                        Button::new("close-source-drawer")
                            .ghost()
                            .xsmall()
                            .compact()
                            .icon(IconName::Close)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_source = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("source-drawer-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .text_color(cx.theme().foreground)
                    .child(excerpt),
            )
            .into_any_element()
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.mode.bench {
            return div()
                .flex_1()
                .size_full()
                .min_h_0()
                .min_w_0()
                .bg(cx.theme().background)
                .into_any_element();
        }

        v_flex()
            .flex_1()
            .size_full()
            .min_h_0()
            .min_w_0()
            .items_center()
            .justify_center()
            .gap_3()
            .bg(cx.theme().background)
            .child(
                Icon::new(IconName::Globe)
                    .large()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().foreground)
                    .child("暂无打开的预览标签 · No Open Preview Tabs"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("关闭标签已彻底释放文档资源；点击下方按钮按需重新载入 01–06 测试页。"),
            )
            .child(
                h_flex().gap_2().child(
                    Button::new("empty-reopen-all")
                        .primary()
                        .small()
                        .icon(IconName::Plus)
                        .label("重新打开全部 6 页 / Reopen All 6")
                        .on_click(cx.listener(|this, _, _, cx| this.reopen_all_tabs(cx))),
                ),
            )
            .child(h_flex().gap_1p5().children(PAGES.iter().map(|spec| {
                let id = spec.id;
                Button::new(("empty-open-tab", id))
                    .secondary()
                    .xsmall()
                    .label(format!("{} {}", spec.zh_title, spec.en_title))
                    .tooltip(spec.summary)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.reopen_tab(id, cx);
                    }))
            })))
            .into_any_element()
    }

    fn render_diagnostics_panel(
        &self,
        metrics: &HtmlMetricsSnapshot,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.show_diagnostics {
            return None;
        }
        let session = self.session.read(cx);
        let pending_releases = session.pending_releases();
        let active_scene = self.active.and_then(|t| session.scene(t));
        let timing = metrics.timings;
        let ms = |v: Option<u64>| v.map_or_else(|| "—".to_owned(), |n| n.to_string());
        let diagnostics_list = active_scene
            .as_ref()
            .map(|s| s.diagnostics.as_slice())
            .unwrap_or(&[]);

        Some(
            v_flex()
                .w_full()
                .px_3()
                .py_2()
                .gap_1p5()
                .bg(cx.theme().secondary)
                .border_t_1()
                .border_color(cx.theme().border)
                .text_xs()
                .child(
                    h_flex()
                        .justify_between()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().foreground)
                                .child("运行时诊断指标 · Runtime Diagnostics (诚实空值 / Honest Null)"),
                        )
                        .child(
                            div()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!(
                                    "pending_scenes={} · pending_releases={} · stale_dropped={} · readbacks={}",
                                    metrics.pending_scenes,
                                    pending_releases,
                                    metrics.stale_replies_dropped,
                                    metrics.full_viewport_readbacks
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .gap_4()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "Docs: active={} warm={} cold={}",
                            metrics.active_docs, metrics.warm_docs, metrics.cold_tabs
                        ))
                        .child(format!(
                            "JS: runtimes={} helpers={} starts={}",
                            metrics.js_runtimes, metrics.helper_processes, metrics.helper_starts
                        ))
                        .child(format!(
                            "Pipeline: layouts={} frames={} paints={}",
                            metrics.layouts, metrics.frames, metrics.paints
                        )),
                )
                .child(
                    h_flex()
                        .gap_4()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "Scene: {} · Images: {}",
                            format_bytes(metrics.scene_live_bytes),
                            format_bytes(metrics.decoded_live_bytes)
                        ))
                        .child(format!(
                            "Commit(Host/Helper): {} / {}",
                            format_bytes(metrics.host_private_commit_bytes),
                            format_bytes(metrics.helper_private_commit_bytes)
                        ))
                        .child(format!(
                            "GPU(Ded/Shr): {} / {}",
                            format_bytes(metrics.gpu_dedicated_bytes),
                            format_bytes(metrics.gpu_shared_bytes)
                        )),
                )
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "耗时（ms）  解析 {} · 布局 {} · 提取 {} · 纹理准备 {} · 绘制 {} · 首屏 {} · 可输入 {} · UI 最长 {}",
                            ms(timing.parse),
                            ms(timing.style_layout),
                            ms(timing.extract),
                            ms(timing.upload),
                            ms(timing.paint),
                            ms(timing.first_visible),
                            ms(timing.ready_for_input),
                            ms(metrics.longest_ui_task_ms),
                        )),
                )
                .when_some(metrics.pools.as_ref(), |panel, pools| {
                    panel.child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!(
                                "全局池  源 {} · 场景待显示 {} · 解码预留 {} · 解码可淘汰 {} · 临时预留 {}",
                                format_bytes(Some(pools.sources.used_bytes)),
                                format_bytes(Some(pools.scenes.reserved_bytes)),
                                format_bytes(Some(pools.decoded.reserved_bytes)),
                                format_bytes(Some(pools.decoded.evictable_bytes)),
                                format_bytes(Some(pools.scratch_reserved_bytes)),
                            )),
                    )
                })
                .when(!diagnostics_list.is_empty(), |panel| {
                    panel.child(
                        div()
                            .text_color(cx.theme().warning)
                            .truncate()
                            .child(format!("页面诊断: {}", diagnostics_list.join(" | "))),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_status_bar(
        &self,
        metrics: &HtmlMetricsSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let session = self.session.read(cx);
        let active_info = match self.active {
            Some(tab) => {
                let state = state_label(session.state(tab));
                let mode = if session.is_interactive(tab) {
                    "交互 Interactive"
                } else if session.reader(tab) {
                    "阅读 Reader"
                } else {
                    "文档 Document"
                };
                let vp = session.viewport(tab);
                let dims = session.scene(tab).map_or_else(
                    || format!("{:.0}×{:.0}", vp.width, vp.height),
                    |s| format!("{:.0}×{:.0}px", s.doc_width, s.doc_height),
                );
                let title = self
                    .titles
                    .get(&tab)
                    .map(String::as_str)
                    .or_else(|| page_spec(tab).map(|s| s.zh_title))
                    .unwrap_or("HTML");
                format!(
                    "#{tab} {title} · {state} · {mode} · 滚动 ({:.0}, {:.0}) · 文档 {dims}",
                    vp.scroll_x, vp.scroll_y
                )
            }
            None => "无活动标签 · Idle".to_owned(),
        };

        let metrics_summary = format!(
            "Docs {}/{}/{} · JS {} · L/F/P {}/{}/{} · Scene {} · Img {}",
            metrics.active_docs,
            metrics.warm_docs,
            metrics.cold_tabs,
            metrics.js_runtimes,
            metrics.layouts,
            metrics.frames,
            metrics.paints,
            format_bytes(metrics.scene_live_bytes),
            format_bytes(metrics.decoded_live_bytes),
        );

        StatusBar::new()
            .left(
                div()
                    .truncate()
                    .child(self.hovered_link.clone().unwrap_or(active_info)),
            )
            .right(div().whitespace_nowrap().child(metrics_summary))
            .into_any_element()
    }
}

impl Render for GalleryView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Keep the automation viewport fixed. Native toolbar clicks, window
        // chrome resizing and banner height changes must not drive this run.
        if self.mode.bench {
            if self.split.is_some() {
                // The normal Gallery supplies a full-height flex parent. The
                // automation host bypasses the toolbar and must supply its own.
                return div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .child(self.render_main_area(cx))
                    .into_any_element();
            }
            let panel = div()
                .relative()
                .size_full()
                .bg(cx.theme().background)
                .when_some(self.active, |el, tab| {
                    el.child(HtmlView::new(tab, self.session.clone()).size_full())
                })
                .child(div().absolute().inset_0().occlude());
            return panel.into_any_element();
        }
        let metrics = self.session.read(cx).metrics();

        v_flex()
            .id("html-gallery-root")
            .size_full()
            .min_h_0()
            .min_w_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_key_down(event, window, cx);
            }))
            .child(self.render_title_bar(&metrics, cx))
            .child(self.render_tab_strip(cx))
            .child(self.render_toolbar(cx))
            .when_some(self.render_interactive_banner(&metrics, cx), |root, el| {
                root.child(el)
            })
            .when_some(self.render_find_bar(cx), |root, el| root.child(el))
            .when_some(self.render_notice_banner(cx), |root, el| root.child(el))
            .child(self.render_main_area(cx))
            .when_some(self.render_diagnostics_panel(&metrics, cx), |root, el| {
                root.child(el)
            })
            .child(self.render_status_bar(&metrics, cx))
            .into_any_element()
    }
}

fn state_dot_color(state: Option<TabState>, interactive: bool, has_err: bool, cx: &App) -> Hsla {
    if has_err {
        return cx.theme().danger;
    }
    if interactive {
        return cx.theme().warning;
    }
    match state {
        Some(TabState::Active) => cx.theme().success,
        Some(TabState::Warm) => cx.theme().info,
        Some(TabState::Loading) => cx.theme().primary,
        Some(TabState::PausedScript) => cx.theme().warning,
        Some(TabState::Cold) | None => cx.theme().muted_foreground,
    }
}

fn state_label(state: Option<TabState>) -> &'static str {
    match state {
        Some(TabState::Active) => "活动 Active",
        Some(TabState::Warm) => "温存 Warm",
        Some(TabState::Cold) => "冷存 Cold",
        Some(TabState::Loading) => "加载 Loading",
        Some(TabState::PausedScript) => "脚本暂停 Paused",
        None => "未打开 Closed",
    }
}

fn format_bytes(bytes: Option<u64>) -> String {
    let Some(b) = bytes else {
        return "null".to_owned();
    };
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let v = b as f64;
    if v >= MIB {
        format!("{:.2} MiB", v / MIB)
    } else if v >= KIB {
        format!("{:.1} KiB", v / KIB)
    } else {
        format!("{b} B")
    }
}

fn describe_error(err: &HtmlError) -> (NoticeLevel, bool, String) {
    match err {
        HtmlError::ParseLimit(detail) => (
            NoticeLevel::Error,
            true,
            format!("解析超出限额 / Parse limit exceeded: {detail}"),
        ),
        HtmlError::ResourceLimit(detail) => (
            NoticeLevel::Warning,
            true,
            format!("资源预算触发限额 / Resource limit reached: {detail}"),
        ),
        HtmlError::ResourceDenied => (
            NoticeLevel::Warning,
            false,
            "资源或链接被安全策略拒绝（不暴露本地绝对路径）/ Resource or link denied by policy."
                .to_owned(),
        ),
        HtmlError::ScriptDenied => (
            NoticeLevel::Warning,
            false,
            "交互授权被拒绝：仅允许对活动且已就绪的静态文档显式授权 / Script grant denied."
                .to_owned(),
        ),
        HtmlError::ScriptUnavailable => (
            NoticeLevel::Warning,
            false,
            "交互辅助进程不可用（未启用 script-client 特性或缺少 gpui-html-script-host），已保持静态预览 / Interactive helper unavailable."
                .to_owned(),
        ),
        HtmlError::ScriptTimeout => (
            NoticeLevel::Error,
            false,
            "脚本执行超时，辅助进程已终止并退回静态预览（可手动重试）/ Script timed out; reverted to static."
                .to_owned(),
        ),
        HtmlError::ScriptOom => (
            NoticeLevel::Error,
            false,
            "脚本超出内存配额，辅助进程已终止并退回静态预览 / Script OOM; reverted to static."
                .to_owned(),
        ),
        HtmlError::ScriptError(detail) => (
            NoticeLevel::Error,
            true,
            format!("脚本运行异常，已退回静态预览 / Script error: {detail}"),
        ),
        HtmlError::ProtocolMismatch => (
            NoticeLevel::Error,
            false,
            "辅助进程 IPC 协议不匹配，已终止并退回静态预览 / Helper protocol mismatch."
                .to_owned(),
        ),
        HtmlError::EngineError(detail) => (
            NoticeLevel::Error,
            true,
            format!("静态渲染引擎异常 / Engine error: {detail}"),
        ),
        HtmlError::WorkerClosed => (
            NoticeLevel::Error,
            true,
            "文档工作线程已退出，请点击重试或查看源码 / Document worker closed.".to_owned(),
        ),
        HtmlError::NeedsBrowser => (
            NoticeLevel::Warning,
            false,
            "当前操作需要完整浏览器支持，请通过宿主打开原文档。 / Full browser required."
                .to_owned(),
        ),
        HtmlError::UnsupportedPaint => (
            NoticeLevel::Warning,
            false,
            "页面包含部分未支持的绘制特性，已自动降级展示 / Unsupported paint feature degraded."
                .to_owned(),
        ),
        HtmlError::FontMismatch => (
            NoticeLevel::Warning,
            false,
            "部分字体缺失，已使用系统回退字体渲染 / Font fallback applied.".to_owned(),
        ),
        HtmlError::Busy => (
            NoticeLevel::Warning,
            false,
            "预览任务繁忙或已达并发上限，请稍后重试 / Preview busy.".to_owned(),
        ),
        HtmlError::StaleReply => (
            NoticeLevel::Info,
            false,
            "已忽略过期渲染回复 / Ignored stale reply.".to_owned(),
        ),
        HtmlError::DuplicateTab => (
            NoticeLevel::Warning,
            false,
            "重复打开同一标签 ID / Duplicate tab id.".to_owned(),
        ),
        HtmlError::UnknownTab => (
            NoticeLevel::Warning,
            false,
            "目标标签不存在或已关闭 / Unknown tab id.".to_owned(),
        ),
        HtmlError::InvalidConfig(detail) => (
            NoticeLevel::Error,
            false,
            format!("配置参数无效 / Invalid config: {detail}"),
        ),
    }
}
