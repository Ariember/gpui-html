//! Private, request/reply wire format. One outstanding call is also the scene credit.
//! Both endpoints increment the call number only after accepting the previous reply.
use crate::HtmlError::{ProtocolMismatch, ScriptUnavailable};
use crate::{HtmlError, HtmlTheme, MAX_HTML, NodeKey, SceneHeader, SceneSnapshot, Stamp, Viewport};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io::{Read, Write};
use std::sync::Arc;

pub const CHUNK: usize = 256 * 1024;
const CONTROL: usize = 64 * 1024;
const SCENE: usize = 4 * 1024 * 1024;
const MAGIC: [u8; 8] = *b"GPHT\x01\x00\x00\x00"; // protocol 1.0
const HEADER: usize = 72;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventContext {
    pub client_x: f32,
    pub client_y: f32,
    pub ctrl_key: bool,
    pub shift_key: bool,
    pub alt_key: bool,
    pub meta_key: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NestedScroll {
    pub node: NodeKey,
    pub dx: f32,
    pub dy: f32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<EventContext>,
    pub node: NodeKey,
    pub kind: String,
    pub value: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub source_bytes: usize,
    pub runtime_bytes: usize,
    pub stack_bytes: usize,
    pub viewport: Viewport,
    pub theme: HtmlTheme,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Render {
    pub header: SceneHeader,
    pub viewport: Viewport,
    pub theme: HtmlTheme,
    pub event: Option<ScriptEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub find: Option<(String, usize)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll: Option<NestedScroll>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer: Option<(NodeKey, bool)>,
    pub ack: Option<u64>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rendered {
    pub scene: SceneSnapshot,
    pub text: Option<TextChange>,
    pub next_ms: Option<u64>,
}

// The visible runs travel in each complete scene. Document-order text is cached
// between calls. A delta always applies to the last acknowledged scene only.
#[derive(Serialize, Deserialize)]
pub struct TextChange {
    start: usize,
    end: usize,
    insert: String,
}
impl TextChange {
    pub fn between(old: &str, new: &str) -> Option<Self> {
        if old == new {
            return None;
        }
        let mut start = old
            .bytes()
            .zip(new.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
            start -= 1;
        }
        let mut same = old[start..]
            .bytes()
            .rev()
            .zip(new[start..].bytes().rev())
            .take_while(|(a, b)| a == b)
            .count();
        while !old.is_char_boundary(old.len() - same) || !new.is_char_boundary(new.len() - same) {
            same -= 1;
        }
        Some(Self {
            start,
            end: old.len() - same,
            insert: new[start..new.len() - same].into(),
        })
    }
    pub fn apply(self, old: &str) -> Result<Arc<str>, HtmlError> {
        if self.start > self.end
            || !old.is_char_boundary(self.start)
            || !old.is_char_boundary(self.end)
            || self
                .insert
                .len()
                .saturating_add(old.len() - (self.end - self.start))
                > MAX_HTML * 2
        {
            return Err(ProtocolMismatch);
        }
        Ok(format!("{}{}{}", &old[..self.start], self.insert, &old[self.end..]).into())
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Hello = 1,
    Source,
    Start,
    Render,
    Pause,
    Resume,
    Stop,
    Ack,
    Scene,
    Error,
}
impl Kind {
    fn limit(self) -> usize {
        match self {
            Self::Source => CHUNK,
            Self::Scene => SCENE,
            Self::Ack | Self::Start | Self::Pause | Self::Resume | Self::Stop => 0,
            _ => CONTROL,
        }
    }
    fn parse(tag: u8) -> Result<Self, HtmlError> {
        use Kind::*;
        [
            Hello, Source, Start, Render, Pause, Resume, Stop, Ack, Scene, Error,
        ]
        .into_iter()
        .find(|k| *k as u8 == tag)
        .ok_or(ProtocolMismatch)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Envelope {
    pub session: u64,
    pub stamp: Stamp,
    pub sequence: u64,
}
impl Envelope {
    pub fn accepts(&self, next: Self) -> bool {
        self.session == next.session
            && self.sequence.checked_add(1) == Some(next.sequence)
            && self.stamp.layout <= next.stamp.layout
            && Stamp {
                layout: next.stamp.layout,
                ..self.stamp
            } == next.stamp
    }
}

#[derive(Debug)]
pub struct Frame {
    pub envelope: Envelope,
    pub kind: Kind,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn empty(envelope: Envelope, kind: Kind) -> Self {
        Self {
            envelope,
            kind,
            payload: Vec::new(),
        }
    }
    pub fn json(envelope: Envelope, kind: Kind, value: &impl Serialize) -> Result<Self, HtmlError> {
        // A pathological scene must not force an unbounded temporary allocation.
        struct Capped(Vec<u8>, usize);
        impl Write for Capped {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                if b.len() > self.1 - self.0.len() {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
                self.0.extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut out = Capped(Vec::new(), kind.limit());
        serde_json::to_writer(&mut out, value).map_err(|_| {
            HtmlError::ResourceLimit(format!("IPC payload > {} bytes", kind.limit()))
        })?;
        Ok(Self {
            envelope,
            kind,
            payload: out.0,
        })
    }
    pub fn decode<T: DeserializeOwned>(&self) -> Result<T, HtmlError> {
        // Reject deeply nested/container-heavy payloads before constructing any
        // application collections. Serde still checks syntax and field types.
        let (mut depth, mut elements, mut string, mut escape) = (0usize, 0usize, false, false);
        for &b in &self.payload {
            if string {
                if escape {
                    escape = false;
                } else if b == b'\\' {
                    escape = true;
                } else if b == b'"' {
                    string = false;
                }
            } else {
                match b {
                    b'"' => string = true,
                    b'[' | b'{' => {
                        depth += 1;
                        elements += 1;
                    }
                    b']' | b'}' => depth = depth.checked_sub(1).ok_or(ProtocolMismatch)?,
                    b',' => elements += 1,
                    _ => {}
                }
                if depth > 24 || elements > 500_000 {
                    return Err(ProtocolMismatch);
                }
            }
        }
        serde_json::from_slice(&self.payload).map_err(|_| ProtocolMismatch)
    }
    pub fn write_to(&self, mut w: impl Write) -> Result<(), HtmlError> {
        if self.payload.len() > self.kind.limit() {
            return Err(ProtocolMismatch);
        }
        let Envelope {
            session,
            stamp,
            sequence,
        } = self.envelope;
        let mut head = [0; HEADER];
        head[..8].copy_from_slice(&MAGIC);
        head[8] = self.kind as u8;
        head[12..16].copy_from_slice(&(self.payload.len() as u32).to_le_bytes());
        for (chunk, n) in head[16..].as_chunks_mut::<8>().0.iter_mut().zip([
            session,
            stamp.session,
            stamp.tab,
            stamp.generation,
            stamp.revision,
            stamp.layout,
            sequence,
        ]) {
            chunk.copy_from_slice(&n.to_le_bytes());
        }
        w.write_all(&head)
            .and_then(|_| w.write_all(&self.payload))
            .and_then(|_| w.flush())
            .map_err(|_| ScriptUnavailable)
    }
    pub fn read_from(mut r: impl Read) -> Result<Self, HtmlError> {
        let mut head = [0; HEADER];
        r.read_exact(&mut head).map_err(|e| {
            if e.kind() == std::io::ErrorKind::UnexpectedEof {
                ScriptUnavailable
            } else {
                ProtocolMismatch
            }
        })?;
        if head[..8] != MAGIC || head[9..12] != [0; 3] {
            return Err(ProtocolMismatch);
        }
        let kind = Kind::parse(head[8])?;
        let size = u32::from_le_bytes(head[12..16].try_into().unwrap()) as usize;
        if size > kind.limit() {
            return Err(ProtocolMismatch);
        }
        let num = |i: usize| u64::from_le_bytes(head[i..i + 8].try_into().unwrap());
        let stamp = Stamp {
            session: num(24),
            tab: num(32),
            generation: num(40),
            revision: num(48),
            layout: num(56),
        };
        let envelope = Envelope {
            session: num(16),
            stamp,
            sequence: num(64),
        };
        if envelope.session == 0 || envelope.sequence == 0 {
            return Err(ProtocolMismatch);
        }
        let mut payload = vec![0; size];
        r.read_exact(&mut payload).map_err(|_| ProtocolMismatch)?;
        Ok(Self {
            envelope,
            kind,
            payload,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_forged_headers_before_payload_read() {
        let env = Envelope {
            session: 1,
            stamp: Stamp::default(),
            sequence: 2,
        };
        let mut raw = Vec::new();
        Frame::empty(env, Kind::Ack).write_to(&mut raw).unwrap();
        assert_eq!(Frame::read_from(&raw[..]).unwrap().envelope, env);
        for offset in [4usize, 6, 8, 11, 15] {
            let mut bad = raw.clone();
            bad[offset] = 255;
            assert_eq!(Frame::read_from(&bad[..]).unwrap_err(), ProtocolMismatch);
        }
        assert!(!env.accepts(env));
        assert!(!env.accepts(Envelope {
            sequence: 3,
            stamp: Stamp {
                revision: 2,
                ..env.stamp
            },
            ..env
        }));
    }
    #[test]
    fn changes_respect_multibyte_boundaries() {
        for (a, b) in [
            ("数值零✨", "数值一✨"),
            ("🙂", "🙃"),
            ("", "中"),
            ("a", ""),
        ] {
            assert_eq!(&*TextChange::between(a, b).unwrap().apply(a).unwrap(), b);
        }
        assert!(
            TextChange {
                start: 1,
                end: 2,
                insert: String::new()
            }
            .apply("中文")
            .is_err()
        );
    }
    #[test]
    fn reject_excessive_nesting() {
        let bytes = format!("{}0{}", "[".repeat(25), "]".repeat(25));
        let frame = Frame {
            kind: Kind::Render,
            envelope: Envelope {
                session: 1,
                sequence: 1,
                stamp: Stamp::default(),
            },
            payload: bytes.into_bytes(),
        };
        assert_eq!(frame.decode::<serde_json::Value>(), Err(ProtocolMismatch));
    }
}
