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
        ack: None,
    }
}
fn start(html: &str) -> Result<Page, HtmlError> {
    Page::new(html, &hello(html))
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
