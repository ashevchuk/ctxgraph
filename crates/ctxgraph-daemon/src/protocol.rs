//! Messages between a hook and the daemon: frames of a 4-byte little-endian
//! length and a body. An envelope is a JSON frame; a hook request's payload
//! follows it as a frame of raw bytes, so a large tool output is not escaped
//! into a JSON string and parsed out of it again.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Changes whenever a message changes shape.
pub const PROTOCOL_VERSION: u32 = 2;

/// Larger frames are refused: a hook payload is the tool output Claude Code
/// sends, which it caps far below this.
pub const MAX_FRAME_BYTES: usize = 256 << 20;

/// Environment variables configuration reads; a hook forwards them so the
/// daemon loads the configuration the hook would have.
const FORWARDED_PREFIX: &str = "CTXGRAPH_";
const FORWARDED_NAMES: &[&str] = &["CLAUDE_PROJECT_DIR", "CLAUDE_CONFIG_DIR"];

/// Which build of ctxgraph sent a message: a rebuilt or upgraded binary
/// differs in size or modification time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryIdentity {
    pub path: PathBuf,
    pub size: u64,
    /// Modification time as nanoseconds since the Unix epoch, in decimal.
    pub modified: String,
}

impl BinaryIdentity {
    pub fn of(path: &std::path::Path) -> io::Result<Self> {
        let path = std::fs::canonicalize(path)?;
        let metadata = std::fs::metadata(&path)?;
        let modified = metadata
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map_or_else(|_| String::new(), |d| d.as_nanos().to_string());
        Ok(Self {
            path,
            size: metadata.len(),
            modified,
        })
    }

    /// The running executable's identity.
    pub fn current() -> io::Result<Self> {
        Self::of(&std::env::current_exe()?)
    }
}

/// The environment entries a hook forwards to the daemon: what
/// configuration reads, and the variables granted to plugins (`granted`),
/// so a plugin sees the same values whichever process runs it.
pub fn forwarded_env(env: &[(String, String)], granted: &[&str]) -> Vec<(String, String)> {
    env.iter()
        .filter(|(key, _)| {
            key.starts_with(FORWARDED_PREFIX)
                || FORWARDED_NAMES.contains(&key.as_str())
                || granted.contains(&key.as_str())
        })
        .cloned()
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub protocol: u32,
    pub identity: BinaryIdentity,
    pub request: Request,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Hook(HookRequest),
    Status,
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookRequest {
    pub host: String,
    /// `post-tool-use`, `pre-tool-use` or `session-start`.
    pub event: String,
    /// Sent as its own frame after the envelope.
    #[serde(skip)]
    pub payload: Vec<u8>,
    /// The hook's `--project` argument.
    pub project: Option<PathBuf>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    /// The text the hook prints; `None` lets the tool output pass.
    Hook {
        output: Option<String>,
    },
    Status(DaemonStatus),
    Stopping,
    /// The daemon will not answer this client (another build or protocol);
    /// the hook does the work itself.
    Refused {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub pid: u32,
    pub identity: BinaryIdentity,
    pub started_unix_ms: u64,
    pub requests: u64,
    pub projects: Vec<PathBuf>,
}

fn frame_length(body: usize) -> io::Result<[u8; 4]> {
    if body > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("message of {body} bytes exceeds {MAX_FRAME_BYTES}"),
        ));
    }
    Ok(u32::try_from(body)
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?
        .to_le_bytes())
}

fn checked_length(header: [u8; 4]) -> io::Result<usize> {
    let length = u32::from_le_bytes(header) as usize;
    if length > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("message of {length} bytes exceeds {MAX_FRAME_BYTES}"),
        ));
    }
    Ok(length)
}

fn decode<T: DeserializeOwned>(body: &[u8]) -> io::Result<T> {
    serde_json::from_slice(body).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

fn write_frame(writer: &mut impl Write, body: &[u8]) -> io::Result<()> {
    writer.write_all(&frame_length(body.len())?)?;
    writer.write_all(body)
}

fn read_frame(reader: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    let mut body = vec![0; checked_length(header)?];
    reader.read_exact(&mut body)?;
    Ok(body)
}

pub fn write_message(writer: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    write_frame(
        writer,
        &serde_json::to_vec(message).map_err(io::Error::other)?,
    )?;
    writer.flush()
}

pub fn read_message<T: DeserializeOwned>(reader: &mut impl Read) -> io::Result<T> {
    decode(&read_frame(reader)?)
}

/// An envelope and, for a hook request, its payload frame.
pub fn write_envelope(writer: &mut impl Write, envelope: &Envelope) -> io::Result<()> {
    write_frame(
        writer,
        &serde_json::to_vec(envelope).map_err(io::Error::other)?,
    )?;
    if let Request::Hook(hook) = &envelope.request {
        write_frame(writer, &hook.payload)?;
    }
    writer.flush()
}

pub fn read_envelope(reader: &mut impl Read) -> io::Result<Envelope> {
    let mut envelope: Envelope = decode(&read_frame(reader)?)?;
    if let Request::Hook(hook) = &mut envelope.request {
        hook.payload = read_frame(reader)?;
    }
    Ok(envelope)
}

pub async fn write_message_async(
    writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    message: &impl Serialize,
) -> io::Result<()> {
    use tokio::io::AsyncWriteExt as _;
    let body = serde_json::to_vec(message).map_err(io::Error::other)?;
    writer.write_all(&frame_length(body.len())?).await?;
    writer.write_all(&body).await?;
    writer.flush().await
}

async fn read_frame_async(reader: &mut (impl tokio::io::AsyncRead + Unpin)) -> io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;
    let mut header = [0; 4];
    reader.read_exact(&mut header).await?;
    let mut body = vec![0; checked_length(header)?];
    reader.read_exact(&mut body).await?;
    Ok(body)
}

pub async fn read_envelope_async(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
) -> io::Result<Envelope> {
    let mut envelope: Envelope = decode(&read_frame_async(reader).await?)?;
    if let Request::Hook(hook) = &mut envelope.request {
        hook.payload = read_frame_async(reader).await?;
    }
    Ok(envelope)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_a_round_trip() {
        let envelope = Envelope {
            protocol: PROTOCOL_VERSION,
            identity: BinaryIdentity {
                path: PathBuf::from("/bin/ctxgraph"),
                size: 7,
                modified: "1".into(),
            },
            request: Request::Hook(HookRequest {
                host: "claude-code".into(),
                event: "post-tool-use".into(),
                payload: "{\"a\": \"é\"}".as_bytes().to_vec(),
                project: None,
                cwd: PathBuf::from("/p"),
                env: vec![("CTXGRAPH_X".into(), "1".into())],
            }),
        };
        let mut bytes = Vec::new();
        write_envelope(&mut bytes, &envelope).unwrap();
        assert_eq!(read_envelope(&mut bytes.as_slice()).unwrap(), envelope);
        // The payload is raw bytes after the JSON, not inside it.
        assert!(!String::from_utf8_lossy(&bytes).contains("payload"));
    }

    #[test]
    fn oversized_and_truncated_frames_are_errors() {
        let header = u32::try_from(MAX_FRAME_BYTES + 1).unwrap().to_le_bytes();
        let err = read_message::<Response>(&mut header.as_slice()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        let mut cut = Vec::new();
        write_message(&mut cut, &Response::Stopping).unwrap();
        cut.pop();
        let err = read_message::<Response>(&mut cut.as_slice()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn only_configuration_variables_are_forwarded() {
        let env = [
            ("CTXGRAPH_HOOK__DEADLINE_MS", "5"),
            ("CLAUDE_PROJECT_DIR", "/p"),
            ("HOME", "/home/u"),
            ("AWS_SECRET_ACCESS_KEY", "x"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()));
        let forwarded = |granted: &[&str]| -> Vec<String> {
            forwarded_env(&env, granted)
                .into_iter()
                .map(|(k, _)| k)
                .collect()
        };
        assert_eq!(
            forwarded(&[]),
            ["CTXGRAPH_HOOK__DEADLINE_MS", "CLAUDE_PROJECT_DIR"]
        );
        // A variable granted to a plugin goes along, so the daemon runs the
        // plugin with the hook's value.
        assert_eq!(
            forwarded(&["HOME"]),
            ["CTXGRAPH_HOOK__DEADLINE_MS", "CLAUDE_PROJECT_DIR", "HOME"]
        );
    }
}
