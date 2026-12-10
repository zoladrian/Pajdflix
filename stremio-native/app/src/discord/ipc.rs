use serde_json::{Value, json};
use std::{io, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const HANDSHAKE: u32 = 0;
const FRAME: u32 = 1;
const CLOSE: u32 = 2;
const PING: u32 = 3;
const PONG: u32 = 4;
const MAX_FRAME_SIZE: u32 = 64 * 1024;
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(4);

#[cfg(windows)]
type DesktopSocket = tokio::net::windows::named_pipe::NamedPipeClient;
#[cfg(unix)]
type DesktopSocket = tokio::net::UnixStream;

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("Discord IPC I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("invalid Discord IPC JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Discord did not answer in time")]
    Timeout(#[from] tokio::time::error::Elapsed),
    #[error("Discord rejected the request (code {0:?})")]
    Rejected(Option<i64>),
    #[error("Discord closed the connection (code {0:?})")]
    Closed(Option<i64>),
    #[error("unexpected Discord IPC response")]
    UnexpectedResponse,
}

pub(super) struct Connection<S = DesktopSocket> {
    stream: S,
}

impl Connection {
    pub(super) async fn open(app_id: &str) -> Result<Self, Error> {
        tokio::time::timeout(RESPONSE_TIMEOUT, async {
            let mut connection = Self {
                stream: open_desktop_socket().await?,
            };
            connection.handshake(app_id).await?;
            Ok(connection)
        })
        .await?
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Connection<S> {
    async fn handshake(&mut self, app_id: &str) -> Result<(), Error> {
        self.write(HANDSHAKE, &json!({ "v": 1, "client_id": app_id }))
            .await?;
        let response = self.read_response().await?;
        if response["cmd"] == "DISPATCH" && response["evt"] == "READY" {
            Ok(())
        } else if response["evt"] == "ERROR" {
            Err(Error::Rejected(response["data"]["code"].as_i64()))
        } else {
            Err(Error::UnexpectedResponse)
        }
    }

    pub(super) async fn set_activity(
        &mut self,
        activity: Option<&discord_rich_presence::activity::Activity<'_>>,
    ) -> Result<(), Error> {
        let nonce = uuid::Uuid::new_v4().to_string();
        let request = json!({
            "cmd": "SET_ACTIVITY",
            "args": { "pid": std::process::id(), "activity": activity },
            "nonce": nonce,
        });
        tokio::time::timeout(RESPONSE_TIMEOUT, async {
            self.write(FRAME, &request).await?;
            loop {
                let response = self.read_response().await?;
                if response["nonce"] != nonce {
                    continue;
                }
                if response["evt"] == "ERROR" {
                    return Err(Error::Rejected(response["data"]["code"].as_i64()));
                }
                return if response["cmd"] == "SET_ACTIVITY" {
                    Ok(())
                } else {
                    Err(Error::UnexpectedResponse)
                };
            }
        })
        .await?
    }

    async fn read_response(&mut self) -> Result<Value, Error> {
        loop {
            let opcode = self.stream.read_u32_le().await?;
            let size = self.stream.read_u32_le().await?;
            if size > MAX_FRAME_SIZE {
                return Err(Error::UnexpectedResponse);
            }
            let mut payload = vec![0; size as usize];
            self.stream.read_exact(&mut payload).await?;
            let value: Value = serde_json::from_slice(&payload)?;
            match opcode {
                FRAME => return Ok(value),
                CLOSE => return Err(Error::Closed(value["code"].as_i64())),
                PING => self.write(PONG, &value).await?,
                _ => return Err(Error::UnexpectedResponse),
            }
        }
    }

    async fn write(&mut self, opcode: u32, value: &Value) -> Result<(), Error> {
        let bytes = serde_json::to_vec(value)?;
        let mut packet = Vec::with_capacity(8 + bytes.len());
        packet.extend(opcode.to_le_bytes());
        packet.extend((bytes.len() as u32).to_le_bytes());
        packet.extend(bytes);
        self.stream.write_all(&packet).await?;
        Ok(())
    }
}

#[cfg(windows)]
async fn open_desktop_socket() -> io::Result<DesktopSocket> {
    use std::os::windows::{fs::OpenOptionsExt, io::IntoRawHandle};

    const FILE_READ_DATA: u32 = 0x0001;
    const FILE_WRITE_DATA: u32 = 0x0002;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;

    let mut last_error = io::Error::new(
        io::ErrorKind::NotFound,
        "Discord desktop pipe was not found",
    );
    for index in 0..10 {
        match std::fs::OpenOptions::new()
            .access_mode(FILE_READ_DATA | FILE_WRITE_DATA)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            .open(format!(r"\\.\pipe\discord-ipc-{index}"))
        {
            Ok(pipe) => {
                // SAFETY: this overlapped pipe handle is transferred and has no other owner.
                return unsafe { DesktopSocket::from_raw_handle(pipe.into_raw_handle()) };
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => last_error = error,
            Err(_) => {}
        }
    }
    Err(last_error)
}

#[cfg(unix)]
async fn open_desktop_socket() -> io::Result<DesktopSocket> {
    let snap = std::env::var_os("SNAP").is_some();
    let directories = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
        .into_iter()
        .filter_map(|key| {
            let path = std::path::PathBuf::from(std::env::var_os(key)?);
            if snap && key == "XDG_RUNTIME_DIR" {
                Some(
                    path.parent()
                        .map(std::path::Path::to_path_buf)
                        .unwrap_or(path),
                )
            } else {
                Some(path)
            }
        })
        .chain([std::env::temp_dir()]);
    let subdirectories = [
        "",
        "app/com.discordapp.Discord",
        "app/dev.vencord.Vesktop",
        ".flatpak/com.discordapp.Discord/xdg-run",
        ".flatpak/dev.vencord.Vesktop/xdg-run",
        "snap.discord-canary",
        "snap.discord",
    ];
    for directory in directories {
        for subdirectory in subdirectories {
            for index in 0..10 {
                let socket = directory
                    .join(subdirectory)
                    .join(format!("discord-ipc-{index}"));
                if let Ok(stream) = DesktopSocket::connect(socket).await {
                    return Ok(stream);
                }
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Discord desktop socket was not found",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn activity_requires_acknowledgment_of_the_matching_request() {
        let (client, server) = tokio::io::duplex(4096);
        let mut connection = Connection { stream: client };
        let reply = async {
            let mut peer = Connection { stream: server };
            let request = peer.read_response().await.unwrap();
            assert_eq!(request["args"]["activity"]["status_display_type"], 2);
            assert_eq!(request["args"]["activity"]["details"], "Serial (S02E03)");
            peer.write(
                FRAME,
                &json!({"cmd":"SET_ACTIVITY","nonce":"older-request"}),
            )
            .await
            .unwrap();
            peer.write(
                FRAME,
                &json!({
                    "cmd": "SET_ACTIVITY",
                    "nonce": request["nonce"],
                    "evt": "ERROR",
                    "data": { "code": 4000 }
                }),
            )
            .await
            .unwrap();
        };
        let payload = super::super::ActivityState {
            state: "Watching".into(),
            details: "Serial (S02E03)".into(),
            large_image: None,
            start_timestamp: None,
            end_timestamp: None,
        };
        let activity = payload.payload(false);
        let (result, ()) = tokio::join!(connection.set_activity(Some(&activity)), reply);
        assert!(matches!(result, Err(Error::Rejected(Some(4000)))));
    }

    #[tokio::test]
    async fn handshake_must_be_ready() {
        let (client, server) = tokio::io::duplex(4096);
        let mut connection = Connection { stream: client };
        let reply = async {
            let mut peer = Connection { stream: server };
            assert_eq!(peer.stream.read_u32_le().await.unwrap(), HANDSHAKE);
            let size = peer.stream.read_u32_le().await.unwrap() as usize;
            let mut bytes = vec![0; size];
            peer.stream.read_exact(&mut bytes).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap()["client_id"],
                "test-app"
            );
            peer.write(CLOSE, &json!({"code": 4000})).await.unwrap();
        };
        let (result, ()) = tokio::join!(connection.handshake("test-app"), reply);
        assert!(matches!(result, Err(Error::Closed(Some(4000)))));
    }

    #[tokio::test]
    async fn clear_activity_handles_ping_and_waits_for_confirmation() {
        let (client, server) = tokio::io::duplex(4096);
        let mut connection = Connection { stream: client };
        let reply = async {
            let mut peer = Connection { stream: server };
            let request = peer.read_response().await.unwrap();
            assert!(request["args"]["activity"].is_null());
            peer.write(PING, &json!({"ping": 1})).await.unwrap();
            assert_eq!(peer.stream.read_u32_le().await.unwrap(), PONG);
            let size = peer.stream.read_u32_le().await.unwrap() as usize;
            let mut bytes = vec![0; size];
            peer.stream.read_exact(&mut bytes).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({"ping": 1})
            );
            peer.write(
                FRAME,
                &json!({"cmd":"SET_ACTIVITY", "nonce": request["nonce"], "evt": null}),
            )
            .await
            .unwrap();
        };
        let (result, ()) = tokio::join!(connection.set_activity(None), reply);
        assert!(result.is_ok());
    }
}
