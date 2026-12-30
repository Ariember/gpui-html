use crate::dom_bridge::{Dom, Shared};
use gpui_html_protocol::{
    HtmlError, NodeKey, SceneSnapshot,
    ipc::{Hello, Render, ScriptEvent},
};
use rquickjs::{Context, Ctx, Exception, Function, Object, Persistent, Runtime, qjs};
use std::{
    cell::Cell,
    collections::HashSet,
    rc::Rc,
    time::{Duration, Instant},
};

const INITIAL: Duration = Duration::from_millis(200);
const EVENT: Duration = Duration::from_millis(30);
const JOBS: Duration = Duration::from_millis(4);
const JOBS_PER_TURN: usize = 100;
const MAX_BUSY_TURNS: u8 = 3;

// Drop persistent values before the Context and the Runtime. The document is
// owned on this same thread. No QuickJS/Blitz handles leave the helper.
pub struct Page {
    hooks: Persistent<Object<'static>>,
    context: Context,
    runtime: Runtime,
    dom: Shared,
    deadline: Rc<Cell<Instant>>,
    rejected: Rc<Cell<usize>>,
    busy_turns: u8,
    targets: HashSet<NodeKey>,
    paused: bool,
}

fn script_error(reason: &str) -> HtmlError {
    HtmlError::ScriptError(reason.into())
}

// The exception object may include arbitrary page text. Only send fixed classes
// across the process boundary, never stack traces, source, or form data.
fn classify(ctx: &Ctx<'_>, error: rquickjs::Error, deadline: Instant) -> HtmlError {
    let message = if error.is_exception() {
        ctx.catch().as_exception().and_then(|e| e.message())
    } else {
        None
    };
    if Instant::now() >= deadline {
        return HtmlError::ScriptTimeout;
    }
    match message.as_deref() {
        Some("out of memory") => HtmlError::ScriptOom,
        Some("stack overflow" | "Maximum call stack size exceeded") => script_error("stack limit"),
        Some("Timer limit") => script_error("timer limit"),
        Some("Listener limit") => script_error("listener limit"),
        Some(
            "Unsupported event listener"
            | "Unsupported API"
            | "HTML injection disabled"
            | "Unsupported attribute"
            | "External style resource disabled",
        ) => script_error("unsupported DOM operation"),
        _ if matches!(error, rquickjs::Error::Allocation) => HtmlError::ScriptOom,
        _ => script_error("uncaught JavaScript exception"),
    }
}

impl Page {
    pub fn new(source: &str, settings: &Hello) -> Result<Self, HtmlError> {
        if settings.runtime_bytes == 0 || settings.stack_bytes == 0 {
            return Err(HtmlError::ProtocolMismatch);
        }
        let (dom, scripts) = Dom::parse(source, settings)?;
        let runtime = Runtime::new().map_err(|_| HtmlError::ScriptOom)?;
        runtime.set_memory_limit(settings.runtime_bytes);
        runtime.set_max_stack_size(settings.stack_bytes);
        let deadline = Rc::new(Cell::new(Instant::now() + INITIAL));
        let cutoff = deadline.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= cutoff.get())));
        let rejected = Rc::new(Cell::new(0usize));
        let count = rejected.clone();
        runtime.set_host_promise_rejection_tracker(Some(Box::new(move |_, _, _, handled| {
            count.set(if handled {
                count.get().saturating_sub(1)
            } else {
                count.get() + 1
            });
        })));
        let context = Context::full(&runtime).map_err(|_| HtmlError::ScriptOom)?;
        let bridge = dom.clone();
        let hooks = context.with(|ctx| {
            let init = || -> rquickjs::Result<_> {
                let access = Function::new(
                    ctx.clone(),
                    move |cx: Ctx<'_>, op: String, id: usize, name: String, value: String| {
                        bridge
                            .borrow_mut()
                            .call(&op, id, &name, &value)
                            .map_err(|e| Exception::throw_type(&cx, e))
                    },
                )?;
                let start = Instant::now();
                let clock =
                    Function::new(ctx.clone(), move || start.elapsed().as_secs_f64() * 1000.)?;
                let install: Function = ctx.eval(include_str!("bridge.js"))?;
                let hooks: Object = install.call((access, clock))?;
                for script in scripts {
                    ctx.eval::<(), _>(script)?;
                }
                Ok(Persistent::save(&ctx, hooks))
            };
            init().map_err(|e| classify(&ctx, e, deadline.get()))
        })?;
        if Instant::now() >= deadline.get() {
            return Err(HtmlError::ScriptTimeout);
        }
        let mut page = Self {
            hooks,
            context,
            runtime,
            dom,
            deadline,
            rejected,
            busy_turns: 0,
            targets: HashSet::new(),
            paused: false,
        };
        page.pump_jobs()?;
        Ok(page)
    }

    fn invoke<T>(
        &self,
        f: impl for<'js> FnOnce(Object<'js>) -> rquickjs::Result<T>,
    ) -> Result<T, HtmlError> {
        self.deadline.set(Instant::now() + EVENT);
        self.context.with(|ctx| {
            let result = self
                .hooks
                .clone()
                .restore(&ctx)
                .and_then(f)
                .map_err(|e| classify(&ctx, e, self.deadline.get()))?;
            if Instant::now() >= self.deadline.get() {
                return Err(HtmlError::ScriptTimeout);
            }
            Ok(result)
        })
    }

    fn pump_jobs(&mut self) -> Result<(), HtmlError> {
        let end = Instant::now() + JOBS;
        if self.runtime.is_job_pending() {
            self.deadline.set(Instant::now() + EVENT);
            self.context.with(|ctx| {
                // rquickjs 0.15 exposes an unbounded drain_jobs. Step the C API
                // while the sole context is live and its runtime lock is held.
                // SAFETY: the runtime is borrowed from this Ctx only for this call.
                let runtime = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
                for _ in 0..JOBS_PER_TURN {
                    if Instant::now() >= end {
                        break;
                    }
                    let mut active = std::ptr::null_mut();
                    // SAFETY: active points to a live out-parameter. This runtime
                    // has one context, from which any exception is cleared now.
                    match unsafe { qjs::JS_ExecutePendingJob(runtime, &mut active) } {
                        0 => break,
                        1 => {}
                        _ => {
                            return Err(classify(
                                &ctx,
                                rquickjs::Error::Exception,
                                self.deadline.get(),
                            ));
                        }
                    }
                }
                if Instant::now() >= self.deadline.get() {
                    return Err(HtmlError::ScriptTimeout);
                }
                Ok(())
            })?;
        }
        if self.runtime.is_job_pending() {
            self.busy_turns += 1;
            if self.busy_turns >= MAX_BUSY_TURNS {
                return Err(HtmlError::ScriptTimeout);
            }
        } else {
            self.busy_turns = 0;
            if self.rejected.get() > 0 {
                return Err(script_error("unhandled Promise rejection"));
            }
        }
        Ok(())
    }

    pub fn pause(&mut self, hidden: bool) -> Result<(), HtmlError> {
        if self.paused != hidden {
            self.invoke::<()>(|hooks| hooks.get::<_, Function>("pause")?.call((hidden,)))?;
            self.paused = hidden;
        }
        Ok(())
    }

    fn dispatch(&self, event: ScriptEvent) -> Result<(), HtmlError> {
        if !self.targets.contains(&event.node) {
            return Err(HtmlError::StaleReply);
        }
        let meta = event.meta.unwrap_or_default();
        self.invoke(|hooks| {
            let detail = Object::new(hooks.ctx().clone())?;
            detail.set("clientX", meta.client_x)?;
            detail.set("clientY", meta.client_y)?;
            detail.set("ctrlKey", meta.ctrl_key)?;
            detail.set("shiftKey", meta.shift_key)?;
            detail.set("altKey", meta.alt_key)?;
            detail.set("metaKey", meta.meta_key)?;
            hooks.get::<_, Function>("dispatch")?.call::<_, bool>((
                event.node.id,
                event.kind,
                event.value,
                detail,
            ))
        })?;
        Ok(())
    }

    pub fn render(&mut self, request: Render) -> Result<(SceneSnapshot, Option<u64>), HtmlError> {
        if self.paused {
            return Err(HtmlError::ScriptDenied);
        }
        {
            let mut dom = self.dom.borrow_mut();
            dom.set_viewport(request.viewport, &request.theme)?;
            let pointer = request
                .pointer
                .filter(|(node, _)| self.targets.contains(node));
            dom.document.pointer_state(pointer);
        }
        if let Some(event) = request.event {
            self.dispatch(event)?;
        }
        self.invoke::<()>(|hooks| hooks.get::<_, Function>("pump")?.call(()))?;
        self.pump_jobs()?;
        let mut dom = self.dom.borrow_mut();
        dom.flush();
        let mut viewport = request.viewport;
        if let Some(scroll) = request.scroll {
            if !self.targets.contains(&scroll.node)
                || dom.epochs.get(&scroll.node.id).copied().unwrap_or(1) != scroll.node.epoch
            {
                return Err(HtmlError::StaleReply);
            }
            dom.document.resolve(&viewport, &request.theme)?;
            // Script event keys survive ordinary reflows. Translate the validated
            // live handle into this document's current layout epoch.
            let key = NodeKey {
                epoch: dom.document.layout_epoch(),
                ..scroll.node
            };
            let (x, y) = dom.document.scroll_nested(key, scroll.dx, scroll.dy)?;
            viewport.scroll_x = (viewport.scroll_x + x).max(0.);
            viewport.scroll_y = (viewport.scroll_y + y).max(0.);
        }
        if let Some((literal, start)) = request.find {
            dom.document.resolve(&viewport, &request.theme)?;
            if let Some((range, y)) = dom.document.find(&literal, start)
                && range.start == start
            {
                viewport.scroll_y = (y - 24.).max(0.);
            }
        }
        let mut scene = dom
            .document
            .render(request.header, &viewport, &request.theme)?;
        // A text edit or timer tick does not change the identity of a live
        // control. Only detachment invalidates its queued events and focus.
        for hit in &mut scene.hits {
            hit.node.epoch = dom.epochs.get(&hit.node.id).copied().unwrap_or(1);
        }
        for thumb in &mut scene.thumbs {
            thumb.node.epoch = dom.epochs.get(&thumb.node.id).copied().unwrap_or(1);
        }
        self.targets = scene.hits.iter().map(|hit| hit.node).collect();
        drop(dom);
        let next = if self.runtime.is_job_pending() {
            Some(1)
        } else {
            self.invoke(|hooks| hooks.get::<_, Function>("next")?.call::<_, Option<u64>>(()))?
        };
        Ok((scene, next))
    }
}
