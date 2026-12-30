use super::*;
use gpui_html_protocol::{HtmlConfig, SceneHeader, Stamp, ipc::ScriptEvent};

const SMOKE: &str = include_str!("../../../fixtures/html/06-interactive/index.html");

fn hello(html: &str) -> Hello {
    let cfg = HtmlConfig::default().javascript;
    Hello {
        source_bytes: html.len(),
        runtime_bytes: cfg.runtime_mib * 1024 * 1024,
        stack_bytes: cfg.stack_kib * 1024,
        viewport: Default::default(),
        theme: Default::default(),
    }
}
fn request(sequence: u64, event: Option<ScriptEvent>) -> Render {
    Render {
        header: SceneHeader {
            stamp: Stamp {
                generation: 7,
                ..Default::default()
            },
            sequence,
            ..Default::default()
        },
        viewport: Default::default(),
        theme: Default::default(),
        event,
        find: None,
        scroll: None,
        pointer: None,
        ack: None,
    }
}
fn start(html: &str) -> Result<Page, HtmlError> {
    Page::new(html, &hello(html))
}

#[test]
fn interactive_find_reveals_the_requested_literal_in_the_existing_document() {
    let mut page = start("<p>Example</p><div style='height:1800px'></div><p>Example</p>").unwrap();
    let first = page.render(request(1, None)).unwrap().0;
    let mut next = request(2, None);
    next.find = Some(("Example".into(), first.text.rfind("Example").unwrap()));
    let last = page.render(next).unwrap().0;
    assert!(last.viewport.scroll_y > 1000.);
    assert_eq!(last.text, first.text);
}

#[test]
fn smoke_uses_real_blitz_nodes_and_discards_old_hit_keys() {
    let mut page = start(SMOKE).unwrap();
    let mut scene = page.render(request(1, None)).unwrap().0;
    assert!(scene.text.contains("交互已启用"));
    let first = scene.hits.iter().find(|h| h.id == "inc").unwrap().node;
    for n in 1..=3 {
        let node = scene
            .hits
            .iter()
            .find(|h| h.id == "inc")
            .expect("button")
            .node;
        let event = ScriptEvent {
            meta: None,
            node,
            kind: "click".into(),
            value: String::new(),
        };
        assert_eq!(node, first);
        scene = page.render(request(n + 1, Some(event))).unwrap().0;
        assert!(scene.text.contains(&n.to_string()));
    }
    assert!(
        scene
            .runs
            .iter()
            .any(|r| r.text.trim() == "3" && r.weight >= 700 && r.color == 0x147a52ff)
    );
    drop(page);
    let fresh = start(SMOKE).unwrap().render(request(1, None)).unwrap().0;
    assert!(fresh.text.contains('0'));
}

#[test]
fn reattaching_a_control_invalidates_queued_events() {
    let mut page = start(
        r#"<button id="move">move</button><script>
        const b=document.querySelector("button")
        b.addEventListener("click",()=>{b.remove();document.body.appendChild(b)})
    </script>"#,
    )
    .unwrap();
    let scene = page.render(request(1, None)).unwrap().0;
    let node = scene.hits.iter().find(|h| h.id == "move").unwrap().node;
    let event = ScriptEvent {
        meta: None,
        node,
        kind: "click".into(),
        value: String::new(),
    };
    let latest = page.render(request(2, Some(event.clone()))).unwrap().0;
    let moved = latest.hits.iter().find(|h| h.id == "move").unwrap().node;
    assert_eq!(node.id, moved.id);
    assert_ne!(node.epoch, moved.epoch);
    assert_eq!(
        page.render(request(3, Some(event))).unwrap_err(),
        HtmlError::StaleReply
    );
}

#[test]
fn promise_dom_reads_and_event_propagation() {
    let source = r#"<main><input id="field"><p id="result">before</p></main>
        <script>
        const field=document.querySelector('input')
        const out=document.getElementById('result')
        const added=document.createElement('span')
        document.body.appendChild(added)
        added.id='example'
        added.textContent='test'
        if (document.getElementById('example') !== added) throw Error('identity')
        added.remove()
        document.body.addEventListener('input', e => {
          e.preventDefault()
          Promise.resolve(e.target.value).then(name => {
            out.textContent='Hello ' + name
            out.classList.add('ok')
          })
        })
        </script>"#;
    let mut page = start(source).unwrap();
    let scene = page.render(request(1, None)).unwrap().0;
    let node = scene
        .hits
        .iter()
        .find(|hit| hit.id == "field")
        .unwrap()
        .node;
    let input = ScriptEvent {
        meta: None,
        node,
        kind: "input".into(),
        value: "世界".into(),
    };
    let scene = page.render(request(2, Some(input))).unwrap().0;
    assert!(scene.text.contains("Hello 世界"));
    assert!(!scene.text.contains("test"));
}

#[test]
fn vm_caps_real_allocations_recursion_and_execution() {
    assert_eq!(
        start("<script>while(true){}</script>").err(),
        Some(HtmlError::ScriptTimeout)
    );
    assert_eq!(
        start("<script>new ArrayBuffer(128 * 1024 * 1024)</script>").err(),
        Some(HtmlError::ScriptOom)
    );
    assert!(matches!(
        start("<script>function loop(){return 1+loop()} loop()</script>"),
        Err(HtmlError::ScriptError(_))
    ));
}
#[test]
fn timers_stop_when_hidden_and_enforce_their_cap() {
    let source = "<p id='msg'>start</p><script>setTimeout(()=>document.getElementById('msg').textContent='done',100)</script>";
    let mut page = start(source).unwrap();
    page.pause(true).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(120));
    assert_eq!(
        page.render(request(1, None)).unwrap_err(),
        HtmlError::ScriptDenied
    );
    page.pause(false).unwrap();
    let (scene, due) = page.render(request(2, None)).unwrap();
    assert!(scene.text.contains("start"));
    std::thread::sleep(std::time::Duration::from_millis(due.unwrap() + 5));
    let (scene, due) = page.render(request(3, None)).unwrap();
    assert!(scene.text.contains("done"));
    assert!(due.is_none());
    assert_eq!(
        start("<script>for(let i=0;i<65;i++) setTimeout(()=>{},100)</script>").err(),
        Some(HtmlError::ScriptError("timer limit".into()))
    );
}

#[test]
fn only_inline_classic_scripts_have_dom_access() {
    let source = r#"<p onclick="throw 1">ready</p>
        <script type="module">throw 1</script><script src="a.js">throw 2</script>
        <script>for (const name of ['fetch','XMLHttpRequest','localStorage','process','require'])
        if (name in globalThis) throw Error(name)</script>"#;
    let mut page = start(source).unwrap();
    assert!(
        page.render(request(1, None))
            .unwrap()
            .0
            .text
            .contains("ready")
    );
    assert!(start("<script>document.body.innerHTML='unsafe'</script>").is_err());
}

#[test]
fn protocol_requires_complete_source_and_scene_credit() {
    let mut server = Server::default();
    let env = |sequence| Envelope {
        session: 19,
        stamp: request(1, None).header.stamp,
        sequence,
    };
    let first = Frame::json(env(1), Kind::Hello, &hello(SMOKE)).unwrap();
    assert_eq!(server.accept(first).unwrap().kind, Kind::Ack);
    let source = Frame {
        envelope: env(2),
        kind: Kind::Source,
        payload: SMOKE.as_bytes().to_vec(),
    };
    server.accept(source).unwrap();
    server.accept(Frame::empty(env(3), Kind::Start)).unwrap();
    let render = Frame::json(env(4), Kind::Render, &request(1, None)).unwrap();
    let scene = server.accept(render).unwrap().decode::<Rendered>().unwrap();
    assert!(
        scene
            .text
            .unwrap()
            .apply("")
            .unwrap()
            .contains("交互已启用")
    );
    let replay = Frame::json(env(5), Kind::Render, &request(2, None)).unwrap();
    assert_eq!(server.accept(replay).unwrap_err(), ProtocolMismatch);
    let mut incomplete = Server::default();
    incomplete
        .accept(Frame::json(env(1), Kind::Hello, &hello(SMOKE)).unwrap())
        .unwrap();
    assert_eq!(
        incomplete
            .accept(Frame::empty(env(2), Kind::Start))
            .unwrap_err(),
        ProtocolMismatch
    );
}

#[test]
fn traversal_and_matching_follow_mutations_and_detached_subtrees() {
    let html = r#"<main>before<span class="label">a</span> gap <!--no--><b>b</b></main>
        <p></p><script>
        const root = document.querySelector("main")
        const children = root.children
        const [a, b] = children
        if (children.length !== 2 || children.item(0) !== root.firstElementChild ||
            a.nextElementSibling !== b || b.nextElementSibling !== null ||
            a.firstElementChild !== null || !a.matches("main > .label") ||
            b.matches(".label") || b.closest("b") !== b || a.closest("main") !== root ||
            a.closest("article") !== null) throw Error()
        a.remove()
        if (children.length !== 1 || children[0] !== b || children.item(1) !== null ||
            a.nextElementSibling !== null || a.closest("main") !== null) throw Error()
        const box = document.createElement("section")
        box.appendChild(a)
        if (a.closest("section") !== box || !a.matches("section > span.label")) throw Error()
        root.appendChild(box)
        if (root.children !== children || children[1] !== box) throw Error()
        root.textContent = "changed"
        if (children.length !== 0 || root.firstElementChild !== null) throw Error()
        document.querySelector("p").textContent = "traversed"
        </script>"#;
    let scene = start(html).unwrap().render(request(1, None)).unwrap().0;
    assert!(scene.text.contains("traversed"));
    assert!(start("<script>document.body.matches('[')</script>").is_err());
}

#[test]
fn dataset_reflects_attributes_and_preserves_write_limits() {
    let html = r#"<p data-item-id="42"></p><script>
        const p = document.querySelector("p"), data = p.dataset
        if (data !== p.dataset || data.itemId !== "42" || data.unknown !== undefined) throw Error()
        data.clickCount = 3
        if (!("clickCount" in data) || p.getAttribute("data-click-count") !== "3" ||
            Object.keys(data).sort().join(",") !== "clickCount,itemId") throw Error()
        p.setAttribute("data-item-id", "updated")
        p.textContent = data.itemId + data.clickCount
        delete data.itemId
        if (p.hasAttribute("data-item-id") || "itemId" in data) throw Error()
        </script>"#;
    let scene = start(html).unwrap().render(request(1, None)).unwrap().0;
    assert!(scene.text.contains("updated3"));
    for script in [
        "document.body.dataset['bad-key']='x'",
        "document.body.dataset.big='a'.repeat(65537)",
        "document.querySelector('script').dataset.value='x'",
    ] {
        assert!(start(&format!("<script>{script}</script>")).is_err());
    }
}

#[test]
fn intervals_keep_their_quota_slot_and_cancel_themselves() {
    let html = r#"<p></p><script>
        const ids = Array.from({length:63}, () => setTimeout(() => {}, 60000))
        let count = 0
        const id = setInterval(prefix => {
            let denied = false
            try { setTimeout(() => {}, 10) } catch (e) { denied = e instanceof RangeError }
            if (!denied) throw Error()
            document.querySelector("p").textContent = prefix + (++count)
            if (count === 2) {
                clearInterval(id)
                ids.forEach(clearTimeout)
            }
        }, 1, "tick")
        </script>"#;
    let mut page = start(html).unwrap();
    for n in 1..=2 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        let (scene, wake) = page.render(request(n, None)).unwrap();
        assert!(scene.text.contains(&format!("tick{n}")));
        assert_eq!(wake.is_some(), n == 1);
    }
    assert_eq!(
        start("<script>for(let i=0;i<64;i++) setInterval(()=>{},10); requestAnimationFrame(()=>{})</script>").err(),
        Some(HtmlError::ScriptError("timer limit".into()))
    );
}

fn script_event(node: gpui_html_protocol::NodeKey, kind: &str, value: &str) -> ScriptEvent {
    ScriptEvent {
        meta: None,
        node,
        kind: kind.into(),
        value: value.into(),
    }
}

fn hit_of<'a>(
    scene: &'a gpui_html_protocol::SceneSnapshot,
    id: &str,
) -> &'a gpui_html_protocol::HitRegion {
    scene
        .hits
        .iter()
        .find(|hit| hit.id == id)
        .unwrap_or_else(|| panic!("missing hit region for #{id}"))
}

fn has_checkmark_in(
    scene: &gpui_html_protocol::SceneSnapshot,
    rect: gpui_html_protocol::Rect,
) -> bool {
    scene.ops.iter().any(|op| match op {
        gpui_html_protocol::DrawOp::Path {
            commands,
            stroke_width: Some(w),
            ..
        } if *w > 0.0 && commands.len() == 3 => {
            matches!(
                commands[0],
                gpui_html_protocol::PathCmd::MoveTo(x, y) if rect.contains(x, y)
            )
        }
        _ => false,
    })
}

fn has_radio_dot_in(
    scene: &gpui_html_protocol::SceneSnapshot,
    rect: gpui_html_protocol::Rect,
) -> bool {
    let focus = gpui_html_protocol::HtmlTheme::default().focus;
    scene.ops.iter().any(|op| match op {
        gpui_html_protocol::DrawOp::FillRect {
            rect: dot, color, ..
        } => {
            *color == focus
                && dot.width < rect.width * 0.75
                && rect.contains(dot.x + dot.width * 0.5, dot.y + dot.height * 0.5)
        }
        _ => false,
    })
}

#[test]
fn script_setting_password_type_keeps_value_out_of_scene_text() {
    let mut page = start(
        r#"<input id="field" value="masked"><script>
        document.getElementById('field').setAttribute('type', 'PassWord')
    </script>"#,
    )
    .unwrap();
    let scene = page.render(request(1, None)).unwrap().0;
    let hit = scene.hits.iter().find(|hit| hit.id == "field").unwrap();
    assert!(hit.edit.as_ref().unwrap().password);
    assert!(hit.label.is_empty());
    assert!(!scene.text.contains("masked"));
    assert!(scene.runs.iter().all(|run| !run.text.contains("masked")));
    assert!(scene.ops.iter().any(|op| matches!(
        op, gpui_html_protocol::DrawOp::PlaceholderText { text, .. } if text == "••••••"
    )));
}

#[test]
fn checkbox_default_behavior_order_cancel_and_disabled() {
    let html = r#"<main>
        <input id="cb" type="checkbox">
        <input id="cb_cancel" type="checkbox">
        <input id="cb_anc" type="checkbox">
        <input id="cb_stop" type="checkbox">
        <input id="cb_dis" type="checkbox" disabled>
        <fieldset disabled>
            <legend><input id="cb_legend" type="checkbox"></legend>
            <input id="cb_fs" type="checkbox">
        </fieldset>
        <p id="out"></p>
    </main>
    <script>
        const out = document.getElementById("out")
        const log = []
        const flush = () => { out.textContent = log.join("|") }
        const watch = id => {
            const el = document.getElementById(id)
            for (const type of ["click", "input", "change"]) {
                el.addEventListener(type, e => {
                    log.push(`${id}:${type}:${el.checked}`)
                    if (id === "cb" && type === "input") e.preventDefault()
                    if (id === "cb_cancel" && type === "click") {
                        e.preventDefault()
                        Promise.resolve().then(() => {
                            log.push(`after:${id}:${el.checked}`)
                            flush()
                        })
                    }
                    if (id === "cb_stop" && type === "click") e.stopPropagation()
                    flush()
                })
            }
            return el
        }
        const cb = watch("cb")
        const cbCancel = watch("cb_cancel")
        const cbAnc = watch("cb_anc")
        const cbStop = watch("cb_stop")
        const cbDis = watch("cb_dis")
        const cbLegend = watch("cb_legend")
        const cbFs = watch("cb_fs")
        document.body.addEventListener("click", e => {
            log.push(`body:click:${e.target.id}:${e.target.checked}`)
            if (e.target === cbAnc) {
                e.preventDefault()
                Promise.resolve().then(() => {
                    log.push(`after:cb_anc:${cbAnc.checked}`)
                    flush()
                })
            }
            flush()
        })
        document.body.addEventListener("change", e => {
            log.push(`body:change:${e.target.id}:${e.target.checked}`)
            flush()
        })
        // Programmatic click on disabled controls must be a no-op.
        cbDis.click()
        cbFs.click()
        if (cbDis.checked || cbFs.checked || log.length !== 0) throw Error("disabled programmatic click")
        if (cb.value !== "on") throw Error("checkbox default value")
    </script>"#;
    let mut page = start(html).unwrap();
    let scene = page.render(request(1, None)).unwrap().0;
    assert!(!has_checkmark_in(&scene, hit_of(&scene, "cb").rect));

    // Toggle #cb on: click observes checked=true, then input (preventDefault ignored) then change.
    let cb_node = hit_of(&scene, "cb").node;
    let scene = page
        .render(request(2, Some(script_event(cb_node, "click", ""))))
        .unwrap()
        .0;
    assert!(has_checkmark_in(&scene, hit_of(&scene, "cb").rect));
    assert!(scene.text.contains(
        "cb:click:true|body:click:cb:true|cb:input:true|cb:change:true|body:change:cb:true"
    ));

    // Toggle #cb back off and verify rendered checkmark disappears.
    let scene = page
        .render(request(3, Some(script_event(cb_node, "click", ""))))
        .unwrap()
        .0;
    assert!(!has_checkmark_in(&scene, hit_of(&scene, "cb").rect));
    assert!(scene.text.contains(
        "cb:click:false|body:click:cb:false|cb:input:false|cb:change:false|body:change:cb:false"
    ));

    // preventDefault() on target click listener reverts checked and skips input/change.
    let cancel_node = hit_of(&scene, "cb_cancel").node;
    let scene = page
        .render(request(4, Some(script_event(cancel_node, "click", ""))))
        .unwrap()
        .0;
    assert!(!has_checkmark_in(&scene, hit_of(&scene, "cb_cancel").rect));
    assert!(
        scene
            .text
            .contains("cb_cancel:click:true|body:click:cb_cancel:true|after:cb_cancel:false")
    );
    assert!(!scene.text.contains("cb_cancel:input"));
    assert!(!scene.text.contains("cb_cancel:change"));

    // preventDefault() on bubbling ancestor also reverts checked and skips input/change.
    let anc_node = hit_of(&scene, "cb_anc").node;
    let scene = page
        .render(request(5, Some(script_event(anc_node, "click", ""))))
        .unwrap()
        .0;
    assert!(!has_checkmark_in(&scene, hit_of(&scene, "cb_anc").rect));
    assert!(scene.text.contains("after:cb_anc:false"));
    assert!(!scene.text.contains("cb_anc:input"));
    assert!(!scene.text.contains("cb_anc:change"));

    // stopPropagation() stops bubbling click without canceling default toggle or input/change.
    let stop_node = hit_of(&scene, "cb_stop").node;
    let scene = page
        .render(request(6, Some(script_event(stop_node, "click", ""))))
        .unwrap()
        .0;
    assert!(has_checkmark_in(&scene, hit_of(&scene, "cb_stop").rect));
    assert!(!scene.text.contains("body:click:cb_stop"));
    assert!(
        scene
            .text
            .contains("cb_stop:click:true|cb_stop:input:true|cb_stop:change:true")
    );

    // Disabled checkbox and control inside disabled fieldset ignore clicks completely.
    let dis_node = hit_of(&scene, "cb_dis").node;
    let scene = page
        .render(request(7, Some(script_event(dis_node, "click", ""))))
        .unwrap()
        .0;
    let fs_node = hit_of(&scene, "cb_fs").node;
    let scene = page
        .render(request(8, Some(script_event(fs_node, "click", ""))))
        .unwrap()
        .0;
    assert!(!has_checkmark_in(&scene, hit_of(&scene, "cb_dis").rect));
    assert!(!has_checkmark_in(&scene, hit_of(&scene, "cb_fs").rect));
    assert!(!scene.text.contains("cb_dis:"));
    assert!(!scene.text.contains("cb_fs:"));

    // Control inside the first <legend> of a disabled <fieldset> remains enabled.
    let legend_node = hit_of(&scene, "cb_legend").node;
    let scene = page
        .render(request(9, Some(script_event(legend_node, "click", ""))))
        .unwrap()
        .0;
    assert!(has_checkmark_in(&scene, hit_of(&scene, "cb_legend").rect));
    assert!(
        scene
            .text
            .contains("cb_legend:input:true|cb_legend:change:true")
    );
}

#[test]
fn radio_groups_form_isolation_cancel_disabled_and_idempotent_click() {
    let html = r#"<main>
        <input id="r1" type="radio" name="plan" value="free" checked>
        <input id="r2" type="radio" name="plan" value="pro">
        <input id="r3" type="radio" name="plan" value="ent" disabled>
        <form id="f1">
            <input id="f1a" type="radio" name="plan" value="a" checked>
            <input id="f1b" type="radio" name="plan" value="b">
        </form>
        <input id="f1c" type="radio" name="plan" value="c" form="f1">
        <form id="f2">
            <input id="f2a" type="radio" name="plan" value="x" checked>
        </form>
        <input id="u1" type="radio">
        <input id="u2" type="radio">
        <button id="prog" type="button">prog</button>
        <p id="out"></p>
    </main>
    <script>
        const by = id => document.getElementById(id)
        const out = by("out")
        const events = []
        let blockR1 = false
        const renderState = () => {
            const flags = ["r1", "r2", "r3", "f1a", "f1b", "f1c", "f2a", "u1", "u2"]
                .map(id => `${id}=${by(id).checked ? 1 : 0}`)
                .join(",")
            out.textContent = `${flags}#${events.join("|")}#v=${by("r2").value}`
        }
        for (const id of ["r1", "r2", "r3", "f1a", "f1c", "u1", "u2"]) {
            const el = by(id)
            for (const type of ["click", "input", "change"]) {
                el.addEventListener(type, e => {
                    events.push(`${id}:${type}:${el.checked}:${by("r1").checked}:${by("r2").checked}`)
                    if (id === "r1" && type === "click" && blockR1) {
                        e.preventDefault()
                        Promise.resolve().then(renderState)
                    }
                    renderState()
                })
            }
        }
        by("prog").addEventListener("click", () => {
            blockR1 = true
            by("f1b").checked = true
            renderState()
        })
        renderState()
    </script>"#;
    let mut page = start(html).unwrap();
    let scene = page.render(request(1, None)).unwrap().0;
    assert!(has_radio_dot_in(&scene, hit_of(&scene, "r1").rect));
    assert!(!has_radio_dot_in(&scene, hit_of(&scene, "r2").rect));

    // Selecting r2 unchecks r1 (same unowned group), leaves f1a/f2a intact, fires click->input->change.
    let r2 = hit_of(&scene, "r2").node;
    let scene = page
        .render(request(2, Some(script_event(r2, "click", ""))))
        .unwrap()
        .0;
    assert!(!has_radio_dot_in(&scene, hit_of(&scene, "r1").rect));
    assert!(has_radio_dot_in(&scene, hit_of(&scene, "r2").rect));
    assert!(
        scene
            .text
            .contains("r1=0,r2=1,r3=0,f1a=1,f1b=0,f1c=0,f2a=1,u1=0,u2=0")
    );
    assert!(
        scene.text.contains(
            "r2:click:true:false:true|r2:input:true:false:true|r2:change:true:false:true"
        )
    );
    assert!(scene.text.contains("#v=pro"));

    // Clicking already-checked r2 fires click only (no duplicate input/change).
    let scene = page
        .render(request(3, Some(script_event(r2, "click", ""))))
        .unwrap()
        .0;
    let text_after_repeat = scene.text.to_string();
    assert_eq!(text_after_repeat.matches("r2:click:").count(), 2);
    assert_eq!(text_after_repeat.matches("r2:input:").count(), 1);
    assert_eq!(text_after_repeat.matches("r2:change:").count(), 1);

    // Enable preventDefault on r1 and test programmatic f1b.checked = true (no input/change).
    let prog = hit_of(&scene, "prog").node;
    let scene = page
        .render(request(4, Some(script_event(prog, "click", ""))))
        .unwrap()
        .0;
    assert!(scene.text.contains("f1a=0,f1b=1,f1c=0,f2a=1"));

    // Clicking r1 with preventDefault restores r1=false AND r2=true, skipping input/change.
    let r1 = hit_of(&scene, "r1").node;
    let scene = page
        .render(request(5, Some(script_event(r1, "click", ""))))
        .unwrap()
        .0;
    assert!(!has_radio_dot_in(&scene, hit_of(&scene, "r1").rect));
    assert!(has_radio_dot_in(&scene, hit_of(&scene, "r2").rect));
    assert!(scene.text.contains("r1=0,r2=1"));
    assert!(scene.text.contains("r1:click:true:true:false"));
    assert!(!scene.text.contains("r1:input:"));
    assert!(!scene.text.contains("r1:change:"));

    // Disabled r3 ignores click completely.
    let r3 = hit_of(&scene, "r3").node;
    let scene = page
        .render(request(6, Some(script_event(r3, "click", ""))))
        .unwrap()
        .0;
    assert!(scene.text.contains("r1=0,r2=1,r3=0"));
    assert!(!scene.text.contains("r3:"));

    // form="f1" links f1c to form f1, unchecking f1b while leaving r2 and f2a checked.
    let f1c = hit_of(&scene, "f1c").node;
    let scene = page
        .render(request(7, Some(script_event(f1c, "click", ""))))
        .unwrap()
        .0;
    assert!(
        scene
            .text
            .contains("r1=0,r2=1,r3=0,f1a=0,f1b=0,f1c=1,f2a=1")
    );

    // Unnamed radios are independent and do not uncheck one another.
    let u1 = hit_of(&scene, "u1").node;
    let u2 = hit_of(&scene, "u2").node;
    let scene = page
        .render(request(8, Some(script_event(u1, "click", ""))))
        .unwrap()
        .0;
    assert!(scene.text.contains("u1=1,u2=0"));
    let scene = page
        .render(request(9, Some(script_event(u2, "click", ""))))
        .unwrap()
        .0;
    assert!(scene.text.contains("u1=1,u2=1"));
}

#[test]
fn select_event_syncs_dom_paint_and_respects_disabled() {
    let html = r#"<main>
        <select id="city">
            <option value="bj">北京</option>
            <option value="sh" disabled>上海</option>
            <option value="sz">深圳</option>
            <option>  广州   南站 </option>
        </select>
        <select id="grouped">
            <option value="a">A</option>
            <optgroup label="G" disabled>
                <option value="b">B</option>
            </optgroup>
            <option value="c">C</option>
        </select>
        <select id="locked" disabled>
            <option value="x">X</option>
            <option value="y">Y</option>
        </select>
        <select id="all_dis">
            <option disabled>Only</option>
        </select>
        <button id="sync" type="button">sync</button>
        <p id="out"></p>
    </main>
    <script>
        const city = document.getElementById("city")
        const grouped = document.getElementById("grouped")
        const locked = document.getElementById("locked")
        const allDis = document.getElementById("all_dis")
        const out = document.getElementById("out")
        const log = []
        if (city.value !== "bj" || city.selectedIndex !== 0 || city.options.length !== 4 ||
            !city.options[0].selected || city.hasAttribute("data-gpui-no-selection")) {
            throw Error("initial select state")
        }
        if (allDis.selectedIndex !== -1 || allDis.value !== "" ||
            !allDis.hasAttribute("data-gpui-no-selection")) {
            throw Error("all-disabled select should mark data-gpui-no-selection")
        }
        const write = () => {
            out.textContent = `${city.value}@${city.selectedIndex}:${grouped.value}@${grouped.selectedIndex}:${locked.value}#${log.join("|")}`
        }
        for (const el of [city, grouped, locked]) {
            for (const type of ["input", "change"]) {
                el.addEventListener(type, () => {
                    log.push(`${el.id}:${type}:${el.value}:${el.selectedIndex}`)
                    write()
                })
            }
        }
        document.getElementById("sync").addEventListener("click", () => {
            city.value = "bj"
            if (city.selectedIndex !== 0 || !city.options[0].selected ||
                city.hasAttribute("data-gpui-no-selection")) throw Error("set value")
            city.selectedIndex = -1
            if (city.selectedIndex !== -1 || city.value !== "" ||
                !city.hasAttribute("data-gpui-no-selection")) throw Error("deselect")
            city.options[2].selected = true
            if (city.value !== "sz" || city.selectedIndex !== 2 ||
                city.hasAttribute("data-gpui-no-selection")) throw Error("option.selected")
            city.value = "missing"
            if (city.selectedIndex !== -1 || city.value !== "" ||
                !city.hasAttribute("data-gpui-no-selection")) throw Error("unmatched value")
            city.value = "sz"
            if (city.selectedIndex !== 2 || city.hasAttribute("data-gpui-no-selection")) {
                throw Error("reselect")
            }
            write()
        })
        write()
    </script>"#;
    let mut page = start(html).unwrap();
    let scene = page.render(request(1, None)).unwrap().0;
    let has_placeholder = |s: &gpui_html_protocol::SceneSnapshot, label: &str| {
        s.ops.iter().any(|op| {
            matches!(
                op,
                gpui_html_protocol::DrawOp::PlaceholderText { text, .. } if text == label
            )
        })
    };
    assert!(has_placeholder(&scene, "北京"));
    assert_eq!(hit_of(&scene, "city").label, "北京");
    assert!(hit_of(&scene, "city").choices[0].selected);
    assert!(hit_of(&scene, "city").choices[1].disabled);

    let city = hit_of(&scene, "city").node;
    let grouped = hit_of(&scene, "grouped").node;
    let locked = hit_of(&scene, "locked").node;
    let sync_btn = hit_of(&scene, "sync").node;

    // Index 1 is a disabled <option>: ignored, no state change, no input/change.
    let scene = page
        .render(request(2, Some(script_event(city, "select", "1"))))
        .unwrap()
        .0;
    assert!(has_placeholder(&scene, "北京"));
    assert!(scene.text.contains("bj@0:a@0:x#"));
    assert!(!scene.text.contains("city:input"));

    // Index 2 selects 深圳 (value="sz"), repaints placeholder, updates hit label, fires input->change.
    let scene = page
        .render(request(3, Some(script_event(city, "select", "2"))))
        .unwrap()
        .0;
    assert!(has_placeholder(&scene, "深圳"));
    assert_eq!(hit_of(&scene, "city").label, "深圳");
    assert!(!hit_of(&scene, "city").choices[0].selected);
    assert!(hit_of(&scene, "city").choices[2].selected);
    assert!(
        scene
            .text
            .contains("sz@2:a@0:x#city:input:sz:2|city:change:sz:2")
    );

    // Re-selecting the same index 2 emits no duplicate input/change.
    let scene = page
        .render(request(4, Some(script_event(city, "select", "2"))))
        .unwrap()
        .0;
    assert_eq!(scene.text.matches("city:change:").count(), 1);

    // Option without value attribute uses ASCII-whitespace-collapsed text.
    let scene = page
        .render(request(5, Some(script_event(city, "select", "3"))))
        .unwrap()
        .0;
    assert!(scene.text.contains("广州 南站@3"));
    assert!(
        scene
            .text
            .contains("city:input:广州 南站:3|city:change:广州 南站:3")
    );

    // Out-of-range index is ignored safely without crashing the session.
    let scene = page
        .render(request(6, Some(script_event(city, "select", "99"))))
        .unwrap()
        .0;
    assert!(scene.text.contains("广州 南站@3"));
    assert_eq!(scene.text.matches("city:change:").count(), 2);

    // Index 1 in #grouped is inside <optgroup disabled>; index 2 is enabled.
    let scene = page
        .render(request(7, Some(script_event(grouped, "select", "1"))))
        .unwrap()
        .0;
    assert!(!scene.text.contains("grouped:input"));
    let scene = page
        .render(request(8, Some(script_event(grouped, "select", "2"))))
        .unwrap()
        .0;
    assert!(scene.text.contains("c@2"));
    assert!(scene.text.contains("grouped:input:c:2|grouped:change:c:2"));

    // Disabled <select> ignores selection events completely.
    let scene = page
        .render(request(9, Some(script_event(locked, "select", "1"))))
        .unwrap()
        .0;
    assert!(!scene.text.contains("locked:input"));

    // Programmatic value / selectedIndex / option.selected sync DOM and paint without firing events.
    let scene = page
        .render(request(10, Some(script_event(sync_btn, "click", ""))))
        .unwrap()
        .0;
    assert!(has_placeholder(&scene, "深圳"));
    assert_eq!(scene.text.matches("city:change:").count(), 2);

    // Malformed decimal index or non-select target fails explicitly.
    assert!(matches!(
        page.render(request(11, Some(script_event(city, "select", "abc")))),
        Err(HtmlError::ScriptError(_))
    ));
    assert!(matches!(
        page.render(request(12, Some(script_event(city, "select", "-1")))),
        Err(HtmlError::ScriptError(_))
    ));
    assert!(matches!(
        page.render(request(13, Some(script_event(sync_btn, "select", "0")))),
        Err(HtmlError::ScriptError(_))
    ));
}

#[test]
fn insert_before_and_replace_children_preserve_order_epochs_and_limits() {
    let html = r#"<main id="host">lead<button id="a">A</button><button id="b">B</button></main>
    <p id="out"></p>
    <script>
        const host = document.getElementById("host")
        const a = document.getElementById("a")
        const b = document.getElementById("b")
        const out = document.getElementById("out")
        const children = host.children

        // Same-parent insertBefore must move b before a without losing the node.
        if (host.insertBefore(b, a) !== b) throw Error("return value")
        if (children.length !== 2 || children[0] !== b || children[1] !== a) throw Error("same-parent move")

        // Self-reference insertBefore is a no-op.
        host.insertBefore(b, b)
        if (children.length !== 2 || children[0] !== b || children[1] !== a) throw Error("self ref")

        // insertBefore with null appends at end.
        const c = document.createElement("span")
        c.id = "c"
        c.textContent = "C"
        host.insertBefore(c, null)
        if (children.length !== 3 || children[2] !== c) throw Error("append null")

        // Invalid reference node throws without mutating children.
        let threw = false
        try { host.insertBefore(c, out) } catch { threw = true }
        if (!threw || children.length !== 3) throw Error("bad ref")

        // replaceChildren deduplicates repeated elements keeping their last position and accepts strings.
        host.replaceChildren(b, " - ", a, b)
        if (children.length !== 2 || children[0] !== a || children[1] !== b) throw Error("dedup order")
        if (host.textContent !== " - AB") throw Error("text order: " + host.textContent)

        // Atomicity on invalid replaceChildren (cycle / non-movable / bad arg) leaves children intact.
        for (const fn of [
            () => a.replaceChildren(host),
            () => host.replaceChildren(a, document.body),
            () => host.replaceChildren(a, {}),
            () => document.querySelector("head").replaceChildren(),
        ]) {
            let failed = false
            try { fn() } catch { failed = true }
            if (!failed) throw Error("expected failure")
        }
        if (children.length !== 2 || children[0] !== a || children[1] !== b) throw Error("atomicity")

        b.addEventListener("click", () => {
            host.insertBefore(b, a)
            out.textContent = host.textContent
        })
        a.addEventListener("click", () => {
            host.replaceChildren("empty")
            out.textContent = host.textContent
        })
        out.textContent = "ready:" + host.textContent
    </script>"#;
    let mut page = start(html).unwrap();
    let scene = page.render(request(1, None)).unwrap().0;
    assert!(scene.text.contains("ready: - AB"));

    // Clicking #b moves #b before #a via insertBefore and bumps #b's NodeKey epoch.
    let old_b = hit_of(&scene, "b").node;
    let scene = page
        .render(request(2, Some(script_event(old_b, "click", ""))))
        .unwrap()
        .0;
    let new_b = hit_of(&scene, "b").node;
    assert_eq!(old_b.id, new_b.id);
    assert_ne!(old_b.epoch, new_b.epoch);
    assert_eq!(
        page.render(request(3, Some(script_event(old_b, "click", ""))))
            .unwrap_err(),
        HtmlError::StaleReply
    );

    // Clicking #a runs host.replaceChildren("empty"), detaching #a and #b and clearing controls.
    let old_a = hit_of(&scene, "a").node;
    let scene = page
        .render(request(4, Some(script_event(old_a, "click", ""))))
        .unwrap()
        .0;
    assert!(scene.text.contains("empty"));
    assert!(scene.hits.iter().all(|h| h.id != "a" && h.id != "b"));
}

#[test]
fn get_element_by_id_index_tracks_duplicates_moves_and_invalidation() {
    let html = r#"<main id="root">
        <div id="">blank</div>
        <div id="dup">first</div>
        <span id="dup">second</span>
        <p id="Case">upper</p>
    </main>
    <p id="out"></p>
    <script>
        const root = document.getElementById("root")
        const [blank, first, second, upper] = root.children
        if (document.getElementById("") !== null) throw Error("empty id")
        if (document.getElementById("case") !== null || document.getElementById("Case") !== upper) {
            throw Error("case sensitivity")
        }
        if (document.getElementById("dup") !== first) throw Error("initial first")

        // Removing first exposes second.
        first.remove()
        if (document.getElementById("dup") !== second) throw Error("after remove")

        // Reinserting first before second restores first as winner.
        root.insertBefore(first, second)
        if (document.getElementById("dup") !== first) throw Error("insertBefore restores first")

        // Moving connected second before first flips winner to second.
        root.insertBefore(second, first)
        if (document.getElementById("dup") !== second) throw Error("connected reorder")

        // Renaming second hands #dup back to first.
        second.id = "renamed"
        if (document.getElementById("dup") !== first || document.getElementById("renamed") !== second) {
            throw Error("rename")
        }
        first.removeAttribute("id")
        if (document.getElementById("dup") !== null) throw Error("clear id")

        // Detached subtree IDs stay invisible until attached, and vanish on replaceChildren / textContent.
        const wrap = document.createElement("section")
        const inner = document.createElement("span")
        inner.id = "deep"
        wrap.appendChild(inner)
        if (document.getElementById("deep") !== null) throw Error("detached visible")
        root.appendChild(wrap)
        if (document.getElementById("deep") !== inner) throw Error("attached subtree")
        root.replaceChildren(blank)
        if (document.getElementById("deep") !== null || document.getElementById("renamed") !== null) {
            throw Error("replaceChildren invalidation")
        }
        root.replaceChildren(wrap)
        if (document.getElementById("deep") !== inner) throw Error("reattached via replaceChildren")
        root.textContent = "wiped"
        if (document.getElementById("deep") !== null) throw Error("textContent invalidation")

        // Many nodes with unique IDs resolve accurately through the index.
        const list = document.createElement("div")
        for (let i = 0; i < 200; i++) {
            const item = document.createElement("span")
            item.id = "n" + i
            list.appendChild(item)
        }
        root.appendChild(list)
        if (document.getElementById("n0").id !== "n0" || document.getElementById("n199").id !== "n199") {
            throw Error("indexed lookup")
        }
        document.getElementById("out").textContent = "id-index-ok"
    </script>"#;
    let scene = start(html).unwrap().render(request(1, None)).unwrap().0;
    assert!(scene.text.contains("id-index-ok"));
}

#[test]
fn get_bounding_client_rect_tracks_mutations_inline_hidden_scroll_and_budget() {
    let html = r#"<style>
        body { margin: 0; }
        #box { position: absolute; left: 30px; top: 50px; width: 120px; height: 40px; }
        #vis { position: absolute; left: 10px; top: 10px; width: 50px; height: 20px; visibility: hidden; }
        #para { position: absolute; left: 20px; top: 110px; margin: 0; font-size: 16px; }
        #scroller { position: absolute; left: 20px; top: 160px; width: 200px; height: 80px; overflow: auto; }
        .spacer { height: 120px; }
        #inner { height: 30px; }
    </style>
    <div id="box"></div>
    <div id="vis"></div>
    <p id="para">Hello <span id="inline">world</span></p>
    <div id="scroller"><div class="spacer"></div><div id="inner">inner</div><div class="spacer"></div></div>
    <button id="probe" type="button">probe</button>
    <p id="out"></p>
    <script>
        const approx = (a, b) => Math.abs(a - b) < 1.0
        const box = document.getElementById("box")
        const r0 = box.getBoundingClientRect()
        if (!approx(r0.x, 30) || !approx(r0.y, 50) || !approx(r0.width, 120) || !approx(r0.height, 40) ||
            !approx(r0.left, 30) || !approx(r0.top, 50) || !approx(r0.right, 150) || !approx(r0.bottom, 90)) {
            throw Error("initial box rect: " + JSON.stringify(r0))
        }

        // Synchronous mutation followed immediately by getBoundingClientRect forces layout refresh.
        box.style.left = "45px"
        box.style.width = "200px"
        const r1 = box.getBoundingClientRect()
        if (!approx(r1.x, 45) || !approx(r1.width, 200) || !approx(r1.right, 245)) {
            throw Error("mutated rect: " + JSON.stringify(r1))
        }

        // Repeated reads without mutation do not consume forced-relayout budget.
        for (let i = 0; i < 150; i++) {
            const rr = box.getBoundingClientRect()
            if (!approx(rr.width, 200)) throw Error("cached read")
        }

        // visibility:hidden still reports its layout rect; display:none and detached report zeros.
        const vis = document.getElementById("vis").getBoundingClientRect()
        if (!approx(vis.width, 50) || !approx(vis.height, 20)) throw Error("visibility hidden rect")

        const detached = document.createElement("div")
        detached.style.width = "80px"
        detached.style.height = "25px"
        const d0 = detached.getBoundingClientRect()
        if (d0.width !== 0 || d0.height !== 0 || d0.x !== 0 || d0.y !== 0) throw Error("detached rect")
        document.body.appendChild(detached)
        const d1 = detached.getBoundingClientRect()
        if (!approx(d1.width, 80) || !approx(d1.height, 25)) throw Error("attached rect")
        detached.style.display = "none"
        const d2 = detached.getBoundingClientRect()
        if (d2.width !== 0 || d2.height !== 0) throw Error("display none rect")
        detached.remove()

        // Inline <span> inside paragraph reports non-zero rect offset past leading text.
        const pRect = document.getElementById("para").getBoundingClientRect()
        const sRect = document.getElementById("inline").getBoundingClientRect()
        if (!(sRect.width > 10 && sRect.height > 8 && sRect.x > pRect.x + 10)) {
            throw Error("inline rect: " + JSON.stringify({ pRect, sRect }))
        }

        const scroller = document.getElementById("scroller")
        const inner = document.getElementById("inner")
        const scrollerBefore = scroller.getBoundingClientRect().y
        const innerBefore = inner.getBoundingClientRect().y
        document.getElementById("probe").addEventListener("click", () => {
            const scrollerAfter = scroller.getBoundingClientRect().y
            const innerAfter = inner.getBoundingClientRect().y
            document.getElementById("out").textContent =
                `ok:${Math.round(scrollerAfter - scrollerBefore)}:${Math.round(innerBefore - innerAfter)}`
        })
    </script>"#;
    let mut page = start(html).unwrap();
    let scene = page.render(request(1, None)).unwrap().0;
    let box_hit = hit_of(&scene, "box").rect;
    assert!((box_hit.x - 45.0).abs() < 1.0 && (box_hit.width - 200.0).abs() < 1.0);

    // Nested scroll moves #inner up by 100px while keeping #scroller's own rect fixed.
    let scroller = hit_of(&scene, "scroller").node;
    let mut scroll_req = request(2, None);
    scroll_req.scroll = Some(gpui_html_protocol::ipc::NestedScroll {
        node: scroller,
        dx: 0.0,
        dy: 100.0,
    });
    let scene = page.render(scroll_req).unwrap().0;
    let probe = hit_of(&scene, "probe").node;
    let scene = page
        .render(request(3, Some(script_event(probe, "click", ""))))
        .unwrap()
        .0;
    assert!(scene.text.contains("ok:0:100"));

    // Pathological forced-relayout loop hits explicit layout budget instead of hanging.
    let thrash = r#"<div id="d"></div><script>
        const d = document.getElementById("d")
        for (let i = 0; i < 80; i++) {
            d.style.width = i + "px"
            d.getBoundingClientRect()
        }
    </script>"#;
    assert!(matches!(start(thrash), Err(HtmlError::ScriptError(_))));
}

#[test]
fn scroll_and_event_metadata_cross_the_interactive_render_boundary() {
    let html = r#"<div id=box style="overflow:auto;width:180px;height:70px">
        <div style="height:300px">Scrollable</div></div>
        <button id=b>Set</button><p id=o></p>
        <script>document.getElementById('b').addEventListener('click', e => {
            document.getElementById('o').textContent=[e.clientX,e.clientY,e.ctrlKey,e.shiftKey,e.altKey,e.metaKey].join('|')
        })</script>"#;
    let mut page = start(html).unwrap();
    let before = page.render(request(1, None)).unwrap().0;
    let thumb = before.thumbs.iter().find(|t| t.vertical).unwrap();
    let mut turn = request(2, None);
    turn.scroll = Some(gpui_html_protocol::ipc::NestedScroll {
        node: thumb.node,
        dx: 0.,
        dy: 60.,
    });
    let after = page.render(turn).unwrap().0;
    assert_eq!(
        after.thumbs.iter().find(|t| t.vertical).unwrap().offset,
        60.
    );
    assert_eq!(after.viewport.scroll_y, 0.);
    let hit = after.hits.iter().find(|h| h.id == "b").unwrap();
    let event = ScriptEvent {
        node: hit.node,
        kind: "click".into(),
        value: String::new(),
        meta: Some(gpui_html_protocol::ipc::EventContext {
            client_x: 45.,
            client_y: 70.,
            ctrl_key: true,
            shift_key: false,
            alt_key: true,
            meta_key: false,
        }),
    };
    let result = page.render(request(3, Some(event))).unwrap().0;
    assert!(
        result.text.contains("45|70|true|false|true|false"),
        "{}",
        result.text
    );
}

#[test]
fn get_bounding_client_rect_tracks_multi_render_root_scroll_resize_and_transforms() {
    let html = r#"<style>
        html, body { margin: 0; padding: 0; }
        #probe { position: fixed; left: 0; top: 0; width: 40px; height: 20px; }
        #fixed { position: fixed; left: 16px; top: 12px; width: 80px; height: 24px; }
        #fluid { width: 50%; height: 30px; }
        #flow { position: absolute; left: 40px; top: 300px; width: 100px; height: 50px; }
        #tx_move { position: absolute; left: 40px; top: 100px; width: 100px; height: 40px; transform: translate(25px, -15px); }
        #tx_scale { position: absolute; left: 100px; top: 100px; width: 100px; height: 40px; transform: scale(2); }
        #tx_rot { position: absolute; left: 100px; top: 200px; width: 120px; height: 40px; transform: rotate(90deg); }
        #tx_3d { position: absolute; left: 40px; top: 400px; width: 100px; height: 40px; transform: translate3d(12px, 8px, 0px); }
        #tx_parent { position: absolute; left: 20px; top: 20px; width: 100px; height: 100px; transform: translate(30px, 10px); }
        #tx_child { position: relative; left: 10px; top: 15px; width: 40px; height: 20px; transform: translate(5px, 5px); }
        #tall { width: 1600px; height: 2000px; }
    </style>
    <button id="probe" type="button">probe</button>
    <div id="fixed"></div>
    <div id="fluid"></div>
    <div id="flow"></div>
    <div id="tx_move"></div>
    <div id="tx_scale"></div>
    <div id="tx_rot"></div>
    <div id="tx_3d"></div>
    <div id="tx_parent"><div id="tx_child"></div></div>
    <div id="tall"></div>
    <p id="out" style="position:fixed; left:0; top:30px;"></p>
    <script>
        const approx = (a, b) => Math.abs(a - b) < 1.0
        const rect = id => document.getElementById(id).getBoundingClientRect()
        const check = (name, r, x, y, w, h) => {
            if (!approx(r.x, x) || !approx(r.y, y) || !approx(r.width, w) || !approx(r.height, h)) {
                throw Error(`${name}: got ${JSON.stringify(r)} expected [${x},${y},${w},${h}]`)
            }
        }
        check("flow0", rect("flow"), 40, 300, 100, 50)
        check("fluid0", rect("fluid"), 0, 0, 480, 30)
        check("fixed0", rect("fixed"), 16, 12, 80, 24)
        check("tx_move", rect("tx_move"), 65, 85, 100, 40)
        check("tx_scale", rect("tx_scale"), 50, 80, 200, 80)
        check("tx_rot", rect("tx_rot"), 140, 160, 40, 120)
        check("tx_3d", rect("tx_3d"), 52, 408, 100, 40)
        check("tx_child", rect("tx_child"), 65, 50, 40, 20)

        document.getElementById("probe").addEventListener("click", () => {
            const f = rect("flow")
            const fl = rect("fluid")
            const fx = rect("fixed")
            const tm = rect("tx_move")
            document.getElementById("out").textContent = [
                Math.round(f.x),
                Math.round(f.y),
                Math.round(fl.width),
                Math.round(fx.x),
                Math.round(fx.y),
                Math.round(tm.x),
                Math.round(tm.y),
            ].join(",")
        })
    </script>"#;
    let mut page = start(html).unwrap();
    let scene = page.render(request(1, None)).unwrap().0;
    let probe = hit_of(&scene, "probe").node;

    // Turn 2: root scroll (30, 180) shifts flow and transformed boxes, leaving fixed stationary.
    let mut turn2 = request(2, Some(script_event(probe, "click", "")));
    turn2.viewport.scroll_x = 30.0;
    turn2.viewport.scroll_y = 180.0;
    let scene = page.render(turn2).unwrap().0;
    assert!(
        scene.text.contains("10,120,480,16,12,35,-95"),
        "{}",
        scene.text
    );

    // Turn 3: resize viewport width to 400 with scroll_y = 50 forces reflow of percentage #fluid.
    let probe = hit_of(&scene, "probe").node;
    let mut turn3 = request(3, Some(script_event(probe, "click", "")));
    turn3.viewport.width = 400.0;
    turn3.viewport.height = 300.0;
    turn3.viewport.scroll_x = 0.0;
    turn3.viewport.scroll_y = 50.0;
    let scene = page.render(turn3).unwrap().0;
    assert!(
        scene.text.contains("40,250,200,16,12,65,35"),
        "{}",
        scene.text
    );

    // Turn 4: scroll back to origin while keeping resized 400px viewport.
    let probe = hit_of(&scene, "probe").node;
    let mut turn4 = request(4, Some(script_event(probe, "click", "")));
    turn4.viewport.width = 400.0;
    turn4.viewport.height = 300.0;
    let scene = page.render(turn4).unwrap().0;
    assert!(
        scene.text.contains("40,300,200,16,12,65,85"),
        "{}",
        scene.text
    );

    // Turn 5: invalid viewport is explicitly rejected before mutating layout.
    let mut bad = request(5, None);
    bad.viewport.width = 0.0;
    assert!(matches!(page.render(bad), Err(HtmlError::InvalidConfig(_))));
}
