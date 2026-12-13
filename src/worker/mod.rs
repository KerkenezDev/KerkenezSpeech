pub mod client;
pub mod process;
pub mod sherpa_ffi;

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerInitConfig {
    pub model_dir: String,
    pub model_type: String,
    pub num_threads: i32,
    pub provider: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParentToWorker {
    Init(WorkerInitConfig),
    StartSession { language: String },
    Audio { sample_rate: i32, samples: Vec<f32> },
    EndSession,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WorkerToParent {
    Ready,
    SessionStarted,
    Interim(String),
    Final(String),
    SessionEnded,
    Error(String),
}

const TAG_INIT: u8 = 1;
const TAG_START_SESSION: u8 = 2;
const TAG_AUDIO: u8 = 3;
const TAG_END_SESSION: u8 = 4;
const TAG_SHUTDOWN: u8 = 5;

const TAG_READY: u8 = 11;
const TAG_SESSION_STARTED: u8 = 12;
const TAG_INTERIM: u8 = 13;
const TAG_FINAL: u8 = 14;
const TAG_SESSION_ENDED: u8 = 15;
const TAG_ERROR: u8 = 16;

const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

fn write_frame<W: Write>(w: &mut W, tag: u8, payload: &[u8]) -> io::Result<()> {
    let mut header = [0u8; 5];
    header[0] = tag;
    header[1..5].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    w.write_all(&header)?;
    if !payload.is_empty() {
        w.write_all(payload)?;
    }
    w.flush()
}

fn read_frame<R: Read>(r: &mut R) -> io::Result<(u8, Vec<u8>)> {
    let mut header = [0u8; 5];
    r.read_exact(&mut header)?;
    let tag = header[0];
    let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Worker pipe frame too large: {len}"),
        ));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        r.read_exact(&mut payload)?;
    }
    Ok((tag, payload))
}

impl ParentToWorker {
    pub fn write_to<W: Write>(&self, w: &mut W) -> io::Result<()> {
        match self {
            ParentToWorker::Init(cfg) => {
                let bytes = serde_json::to_vec(cfg)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                write_frame(w, TAG_INIT, &bytes)
            }
            ParentToWorker::StartSession { language } => {
                write_frame(w, TAG_START_SESSION, language.as_bytes())
            }
            ParentToWorker::Audio {
                sample_rate,
                samples,
            } => {
                let mut buf = Vec::with_capacity(4 + samples.len() * 4);
                buf.extend_from_slice(&sample_rate.to_le_bytes());
                for &s in samples {
                    buf.extend_from_slice(&s.to_le_bytes());
                }
                write_frame(w, TAG_AUDIO, &buf)
            }
            ParentToWorker::EndSession => write_frame(w, TAG_END_SESSION, &[]),
            ParentToWorker::Shutdown => write_frame(w, TAG_SHUTDOWN, &[]),
        }
    }

    pub fn read_from<R: Read>(r: &mut R) -> io::Result<Self> {
        let (tag, payload) = read_frame(r)?;
        match tag {
            TAG_INIT => {
                let cfg: WorkerInitConfig = serde_json::from_slice(&payload)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                Ok(ParentToWorker::Init(cfg))
            }
            TAG_START_SESSION => {
                let language = String::from_utf8(payload)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                Ok(ParentToWorker::StartSession { language })
            }
            TAG_AUDIO => {
                if payload.len() < 4 || (payload.len() - 4) % 4 != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Malformed audio payload",
                    ));
                }
                let sample_rate =
                    i32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
                let mut samples = Vec::with_capacity((payload.len() - 4) / 4);
                for c in payload[4..].chunks_exact(4) {
                    samples.push(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
                }
                Ok(ParentToWorker::Audio {
                    sample_rate,
                    samples,
                })
            }
            TAG_END_SESSION => Ok(ParentToWorker::EndSession),
            TAG_SHUTDOWN => Ok(ParentToWorker::Shutdown),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Unknown ParentToWorker tag: {tag}"),
            )),
        }
    }
}

impl WorkerToParent {
    pub fn write_to<W: Write>(&self, w: &mut W) -> io::Result<()> {
        match self {
            WorkerToParent::Ready => write_frame(w, TAG_READY, &[]),
            WorkerToParent::SessionStarted => write_frame(w, TAG_SESSION_STARTED, &[]),
            WorkerToParent::Interim(t) => write_frame(w, TAG_INTERIM, t.as_bytes()),
            WorkerToParent::Final(t) => write_frame(w, TAG_FINAL, t.as_bytes()),
            WorkerToParent::SessionEnded => write_frame(w, TAG_SESSION_ENDED, &[]),
            WorkerToParent::Error(e) => write_frame(w, TAG_ERROR, e.as_bytes()),
        }
    }

    pub fn read_from<R: Read>(r: &mut R) -> io::Result<Self> {
        let (tag, payload) = read_frame(r)?;
        let decode_str = |p: Vec<u8>| -> io::Result<String> {
            String::from_utf8(p).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
        };
        match tag {
            TAG_READY => Ok(WorkerToParent::Ready),
            TAG_SESSION_STARTED => Ok(WorkerToParent::SessionStarted),
            TAG_INTERIM => Ok(WorkerToParent::Interim(decode_str(payload)?)),
            TAG_FINAL => Ok(WorkerToParent::Final(decode_str(payload)?)),
            TAG_SESSION_ENDED => Ok(WorkerToParent::SessionEnded),
            TAG_ERROR => Ok(WorkerToParent::Error(decode_str(payload)?)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Unknown WorkerToParent tag: {tag}"),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn binary_protocol_round_trip() {
        let msgs = vec![
            ParentToWorker::Init(WorkerInitConfig {
                model_dir: "C:\\models\\nemotron".to_string(),
                model_type: "nemotron".to_string(),
                num_threads: 4,
                provider: "cpu".to_string(),
            }),
            ParentToWorker::StartSession {
                language: "tr-TR".to_string(),
            },
            ParentToWorker::Audio {
                sample_rate: 16000,
                samples: vec![0.25, -0.5, 0.125],
            },
            ParentToWorker::EndSession,
            ParentToWorker::Shutdown,
        ];

        let mut buf = Vec::new();
        for m in &msgs {
            m.write_to(&mut buf).unwrap();
        }
        let mut cursor = Cursor::new(buf);
        for m in &msgs {
            let decoded = ParentToWorker::read_from(&mut cursor).unwrap();
            assert_eq!(format!("{decoded:?}"), format!("{m:?}"));
        }

        let replies = vec![
            WorkerToParent::Ready,
            WorkerToParent::SessionStarted,
            WorkerToParent::Interim("merhaba".to_string()),
            WorkerToParent::Final("merhaba dünya".to_string()),
            WorkerToParent::SessionEnded,
            WorkerToParent::Error("boom".to_string()),
        ];

        let mut rbuf = Vec::new();
        for r in &replies {
            r.write_to(&mut rbuf).unwrap();
        }
        let mut rcursor = Cursor::new(rbuf);
        for r in &replies {
            let decoded = WorkerToParent::read_from(&mut rcursor).unwrap();
            assert_eq!(&decoded, r);
        }
    }
}
