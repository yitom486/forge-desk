//! Authenticated local transport shared by desktop launches and detached turns.
//! Each endpoint has a separate pair of random capabilities and a typed request.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::PathBuf, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
pub(crate) struct Endpoint {
    pub(crate) id: Uuid,
    server: Uuid,
    client: Uuid,
}
#[cfg(windows)]
fn name(id: Uuid) -> String {
    format!(r"\\.\pipe\forge-desk-{id}")
}
#[cfg(unix)]
fn name(id: Uuid) -> PathBuf {
    std::env::temp_dir().join(format!("fd-{id}.sock"))
}

async fn receive(stream: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>> {
    let n = stream.read_u32().await? as usize;
    ensure!(n <= 10 * 1024 * 1024, "任务消息过长");
    let mut buf = vec![0; n];
    stream.read_exact(&mut buf).await?;
    Ok(buf)
}

async fn serve<Q: serde::de::DeserializeOwned>(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    ep: &Endpoint,
    respond: &mut impl FnMut(Q) -> Result<Vec<u8>>,
) -> Result<()> {
    stream.write_all(ep.server.as_bytes()).await?;
    let mut client = [0; 16];
    stream.read_exact(&mut client).await?;
    ensure!(client == *ep.client.as_bytes(), "无效连接");
    let query = serde_json::from_slice(&receive(&mut stream).await?)?;
    let bytes = respond(query)?;
    stream.write_u32(bytes.len().try_into()?).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await?;
    // Windows closes a pipe with unread bytes discarded.
    let _ = stream.read_u8().await;
    Ok(())
}

pub(crate) struct Listener {
    path: PathBuf,
    #[cfg(unix)]
    id: Uuid,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
        let _ = fs::remove_file(&self.path);
        #[cfg(unix)]
        let _ = fs::remove_file(name(self.id));
    }
}
impl Listener {
    pub(crate) fn bind<Q: serde::de::DeserializeOwned>(
        path: PathBuf,
        id: Uuid,
        mut respond: impl FnMut(Q) -> Result<Vec<u8>> + Send + 'static,
    ) -> Result<Self> {
        let ep = Endpoint {
            id,
            server: Uuid::new_v4(),
            client: Uuid::new_v4(),
        };
        #[cfg(windows)]
        use tokio::net::windows::named_pipe::ServerOptions;
        #[cfg(windows)]
        let mut listener = ServerOptions::new()
            .reject_remote_clients(true)
            .first_pipe_instance(true)
            .create(name(id))?;
        #[cfg(unix)]
        let listener = tokio::net::UnixListener::bind(name(id))?;
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("无任务目录")?)?;
        serde_json::to_writer(&mut tmp, &ep)?;
        tmp.persist(&path)?;
        let task = tokio::spawn(async move {
            loop {
                #[cfg(windows)]
                let stream = {
                    if listener.connect().await.is_err() {
                        break;
                    }
                    let Ok(next) = ServerOptions::new()
                        .reject_remote_clients(true)
                        .create(name(id))
                    else {
                        break;
                    };
                    std::mem::replace(&mut listener, next)
                };
                #[cfg(unix)]
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let _ =
                    tokio::time::timeout(Duration::from_secs(2), serve(stream, &ep, &mut respond))
                        .await;
            }
        });
        Ok(Self {
            path,
            task,
            #[cfg(unix)]
            id,
        })
    }
}

pub(crate) fn query<T: serde::de::DeserializeOwned>(ep: Endpoint, q: impl Serialize) -> Result<T> {
    // Each GPUI executor thread can service many snapshots. Reuse its I/O
    // driver instead of allocating a fresh event loop on every delta.
    thread_local! {
        static CLIENT:io::Result<tokio::runtime::Runtime>=tokio::runtime::Builder::new_current_thread().enable_all().build();
    }
    CLIENT.with(|runtime| {
        let rt = runtime.as_ref().map_err(|e| io::Error::from(e.kind()))?;
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), async {
                #[cfg(windows)]
                let mut stream = loop {
                    match tokio::net::windows::named_pipe::ClientOptions::new().open(name(ep.id)) {
                        Ok(pipe) => break pipe,
                        // Another window is connecting to the previous instance.
                        Err(e) if e.raw_os_error() == Some(231) => {
                            tokio::time::sleep(Duration::from_millis(5)).await
                        }
                        Err(e) => return Err(e.into()),
                    }
                };
                #[cfg(unix)]
                let mut stream = tokio::net::UnixStream::connect(name(ep.id)).await?;
                let mut server = [0; 16];
                stream.read_exact(&mut server).await?;
                ensure!(server == *ep.server.as_bytes(), "任务来源不符");
                stream.write_all(ep.client.as_bytes()).await?;
                let bytes = serde_json::to_vec(&q)?;
                stream.write_u32(bytes.len().try_into()?).await?;
                stream.write_all(&bytes).await?;
                let reply = receive(&mut stream).await?;
                let _ = stream.write_u8(1).await;
                Ok(serde_json::from_slice(&reply)?)
            })
            .await?
        })
    })
}
