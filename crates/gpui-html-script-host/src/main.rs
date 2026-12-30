//! A single document and QuickJS runtime. Only the controlling parent can
//! request a scene or deliver a timer wakeup. No background polling loop.
mod dom_bridge;
mod pipe;
mod runtime;

use gpui_html_protocol::{
    HtmlError::{self, ProtocolMismatch},
    MAX_HTML,
    ipc::{Envelope, Frame, Hello, Kind, Render, Rendered, TextChange},
};
use runtime::Page;
use std::{
    io::{self, Read, Write},
    process::ExitCode,
    sync::Arc,
};

#[derive(Default)]
struct Server {
    last: Option<Envelope>,
    hello: Option<Hello>,
    source: Vec<u8>,
    page: Option<Page>,
    text: Arc<str>,
    outstanding: Option<u64>,
}
impl Server {
    fn accept(&mut self, request: Frame) -> Result<Frame, HtmlError> {
        let env = request.envelope;
        if let Some(previous) = self.last {
            if !previous.accepts(env) {
                return Err(ProtocolMismatch);
            }
        } else if request.kind != Kind::Hello || env.sequence != 1 {
            return Err(ProtocolMismatch);
        }
        self.last = Some(env);
        match request.kind {
            Kind::Hello if self.hello.is_none() && self.page.is_none() => {
                let hello = request.decode::<Hello>()?;
                if hello.source_bytes > MAX_HTML
                    || hello.runtime_bytes == 0
                    || hello.stack_bytes == 0
                {
                    return Err(ProtocolMismatch);
                }
                self.hello = Some(hello);
            }
            Kind::Source => {
                let hello = self.hello.as_ref().ok_or(ProtocolMismatch)?;
                if request.payload.is_empty()
                    || self.source.len() + request.payload.len() > hello.source_bytes
                {
                    return Err(ProtocolMismatch);
                }
                self.source.extend_from_slice(&request.payload);
            }
            Kind::Start => {
                let hello = self.hello.take().ok_or(ProtocolMismatch)?;
                if self.source.len() != hello.source_bytes {
                    return Err(ProtocolMismatch);
                }
                let html = String::from_utf8(std::mem::take(&mut self.source))
                    .map_err(|_| ProtocolMismatch)?;
                self.page = Some(Page::new(&html, &hello)?);
            }
            Kind::Render => {
                let req = request.decode::<Render>()?;
                if req.header.stamp != env.stamp || req.ack != self.outstanding {
                    return Err(ProtocolMismatch);
                }
                let page = self.page.as_mut().ok_or(ProtocolMismatch)?;
                let (mut scene, next_ms) = page.render(req)?;
                let text = TextChange::between(&self.text, &scene.text);
                self.text = std::mem::take(&mut scene.text);
                self.outstanding = Some(env.sequence);
                return Frame::json(
                    env,
                    Kind::Scene,
                    &Rendered {
                        scene,
                        text,
                        next_ms,
                    },
                );
            }
            Kind::Pause | Kind::Resume => {
                self.page
                    .as_mut()
                    .ok_or(ProtocolMismatch)?
                    .pause(request.kind == Kind::Pause)?;
            }
            Kind::Stop => {
                self.page = None;
            }
            _ => return Err(ProtocolMismatch),
        }
        Ok(Frame::empty(env, Kind::Ack))
    }
}

fn serve(mut input: impl Read, mut output: impl Write) -> Result<(), HtmlError> {
    let mut server = Server::default();
    loop {
        let frame = Frame::read_from(&mut input)?;
        let end = frame.kind == Kind::Stop;
        let env = frame.envelope;
        match server.accept(frame) {
            Ok(response) => response.write_to(&mut output)?,
            Err(error) => {
                Frame::json(env, Kind::Error, &error)?.write_to(&mut output)?;
                if error != HtmlError::StaleReply {
                    return Err(error);
                }
            }
        }
        if end {
            return Ok(());
        }
    }
}

fn main() -> ExitCode {
    if !std::env::args_os()
        .skip(1)
        .eq([std::ffi::OsString::from("--stdio")])
    {
        return ExitCode::from(2);
    }
    let Ok(output) = pipe::take_reply_channel() else {
        return ExitCode::FAILURE;
    };
    match serve(io::stdin().lock(), output) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests;
