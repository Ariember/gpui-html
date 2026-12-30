//! Test the real executable and inherited pipes, including failure exit codes.
use gpui_html_protocol::{
    HtmlConfig, HtmlError, SceneHeader, Stamp,
    ipc::{Envelope, Frame, Hello, Kind, Render, Rendered},
};
use std::{
    fs,
    io::{Cursor, Write},
    path::Path,
    process::{Command, Output, Stdio},
};

const SMOKE_INTERACTIVE: &str = include_str!("smoke_interactive.html");

fn envelope(sequence: u64) -> Envelope {
    Envelope {
        session: 42,
        sequence,
        stamp: Stamp {
            generation: 11,
            ..Default::default()
        },
    }
}
fn start(html: &str) -> Vec<u8> {
    let defaults = HtmlConfig::default().javascript;
    let hello = Hello {
        source_bytes: html.len(),
        runtime_bytes: defaults.runtime_mib * 1024 * 1024,
        stack_bytes: defaults.stack_kib * 1024,
        viewport: Default::default(),
        theme: Default::default(),
    };
    let mut input = Vec::new();
    Frame::json(envelope(1), Kind::Hello, &hello)
        .unwrap()
        .write_to(&mut input)
        .unwrap();
    Frame {
        envelope: envelope(2),
        kind: Kind::Source,
        payload: html.as_bytes().to_vec(),
    }
    .write_to(&mut input)
    .unwrap();
    Frame::empty(envelope(3), Kind::Start)
        .write_to(&mut input)
        .unwrap();
    input
}
fn execute(bytes: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_gpui-html-script-host"))
        .arg("--stdio")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn ready_render_and_stop_on_real_pipes() {
    let workspace_fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/html/06-interactive/index.html");
    if let Ok(expected) = fs::read_to_string(&workspace_fixture) {
        assert_eq!(
            SMOKE_INTERACTIVE.replace("\r\n", "\n").trim_end(),
            expected.replace("\r\n", "\n").trim_end(),
            "packaged smoke_interactive.html diverged from workspace fixture"
        );
    }
    let mut input = start(SMOKE_INTERACTIVE);
    let request = Render {
        header: SceneHeader {
            stamp: envelope(4).stamp,
            sequence: 1,
            ..Default::default()
        },
        viewport: Default::default(),
        theme: Default::default(),
        event: None,
        find: None,
        scroll: None,
        pointer: None,
        ack: None,
    };
    Frame::json(envelope(4), Kind::Render, &request)
        .unwrap()
        .write_to(&mut input)
        .unwrap();
    Frame::empty(envelope(5), Kind::Stop)
        .write_to(&mut input)
        .unwrap();
    let result = execute(&input);
    assert!(result.status.success());
    let mut responses = Cursor::new(result.stdout);
    for n in 1..=5 {
        let frame = Frame::read_from(&mut responses).unwrap();
        assert_eq!(frame.envelope, envelope(n));
        if n == 4 {
            assert_eq!(frame.kind, Kind::Scene);
            let rendered: Rendered = frame.decode().unwrap();
            assert_eq!(rendered.scene.header, request.header);
            assert!(
                rendered
                    .text
                    .unwrap()
                    .apply("")
                    .unwrap()
                    .contains("交互已启用")
            );
        } else {
            assert_eq!(frame.kind, Kind::Ack);
        }
    }
    assert_eq!(responses.position(), responses.get_ref().len() as u64);
}
#[test]
fn wrong_version_rejected_without_executing_source() {
    let mut input = start("<script>throw Error('private text')</script>");
    input[4] ^= 1;
    let output = execute(&input);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty() && output.stderr.is_empty());
}
#[test]
fn parser_warnings_cannot_corrupt_the_reply_stream() {
    // Missing doctype and a malformed closing tag both exercise parser recovery.
    let mut input = start("<main>preview</bogus></main>");
    Frame::empty(envelope(4), Kind::Stop)
        .write_to(&mut input)
        .unwrap();
    let output = execute(&input);
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let mut responses = Cursor::new(output.stdout);
    for sequence in 1..=4 {
        let reply = Frame::read_from(&mut responses).unwrap();
        assert_eq!(reply.envelope, envelope(sequence));
        assert_eq!(reply.kind, Kind::Ack);
    }
    assert_eq!(responses.position(), responses.get_ref().len() as u64);
}

#[test]
fn resource_failure_is_reported_without_echoing_private_data() {
    let output = execute(&start(
        "<script>let privateData = 'private text'; new ArrayBuffer(128*1024*1024)</script>",
    ));
    assert!(!output.status.success());
    assert!(output.stderr.is_empty());
    let mut responses = Cursor::new(output.stdout);
    for _ in 1..=2 {
        assert_eq!(Frame::read_from(&mut responses).unwrap().kind, Kind::Ack);
    }
    let err = Frame::read_from(responses).unwrap();
    assert_eq!(err.kind, Kind::Error);
    assert_eq!(err.decode::<HtmlError>().unwrap(), HtmlError::ScriptOom);
}
