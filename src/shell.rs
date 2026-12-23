use portable_pty::{Child, CommandBuilder, PtySize, native_pty_system};
use std::path::Path;
use std::{
    io::{Read, Write},
    sync::mpsc::{SyncSender, sync_channel},
    thread,
};
use tokio::sync::mpsc::{Receiver, channel};

enum Input {
    Keys(Vec<u8>),
    Resize(PtySize),
}

pub(crate) enum Output {
    Bytes(Vec<u8>),
    ResizeFailed,
}

pub(crate) struct Shell {
    child: Box<dyn Child + Send + Sync>,
    input: SyncSender<Input>,
}
impl Shell {
    pub(crate) fn send(&self, bytes: Vec<u8>) -> bool {
        self.input.try_send(Input::Keys(bytes)).is_ok()
    }

    // Serialize resizes with keystrokes off the GPUI thread. ConPTY may block
    // while flushing a full command's output during ResizePseudoConsole.
    pub(crate) fn resize(&self, size: PtySize) -> bool {
        self.input.try_send(Input::Resize(size)).is_ok()
    }

    pub(crate) fn start(
        root: &Path,
        size: PtySize,
        env: &crate::project_env::Env,
    ) -> anyhow::Result<(Self, Receiver<Output>)> {
        let pair = native_pty_system().openpty(size)?;
        let mut cmd = CommandBuilder::new_default_prog();
        cmd.cwd(dunce::simplified(root));
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;
        let (out, rx) = channel(32);
        let errors = out.downgrade();
        let (keys, input) = sync_channel(128);
        // ConPTY can ask for the initial cursor position during CreateProcess.
        // Start both pumps before spawning and keep keystrokes behind that reply.
        #[cfg(windows)]
        let (startup, handshake) = sync_channel(1);
        thread::Builder::new()
            .name("pty-output".into())
            .spawn(move || {
                #[cfg(windows)]
                let mut query = Some(CursorQuery {
                    matched: 0,
                    startup,
                });
                let mut bytes = [0; 8192];
                loop {
                    match reader.read(&mut bytes) {
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            #[cfg(windows)]
                            if let Some(pending) = query.as_mut()
                                && pending.observe(&bytes[..n])
                            {
                                query = None;
                            }
                            if out
                                .blocking_send(Output::Bytes(bytes[..n].to_vec()))
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            })?;
        thread::Builder::new()
            .name("pty-input".into())
            .spawn(move || {
                #[cfg(windows)]
                if matches!(
                    handshake.recv_timeout(std::time::Duration::from_secs(2)),
                    Ok(true)
                ) && writer.write_all(b"\x1b[1;1R").is_err()
                {
                    return;
                }
                for message in input {
                    match message {
                        Input::Keys(bytes) => {
                            if writer
                                .write_all(&bytes)
                                .and_then(|_| writer.flush())
                                .is_err()
                            {
                                break;
                            }
                        }
                        Input::Resize(size) => {
                            if pair.master.resize(size).is_err()
                                && let Some(out) = errors.upgrade()
                            {
                                let _ = out.blocking_send(Output::ResizeFailed);
                            }
                        }
                    }
                }
            })?;
        let shell = Self {
            child: pair.slave.spawn_command(cmd)?,
            input: keys,
        };
        drop(pair.slave);
        Ok((shell, rx))
    }
}
impl Drop for Shell {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

// Only answer the startup sequence. The new screen is empty at row 1, column 1.
#[cfg(any(windows, test))]
struct CursorQuery {
    matched: usize,
    startup: SyncSender<bool>,
}
#[cfg(any(windows, test))]
impl CursorQuery {
    fn observe(&mut self, chunk: &[u8]) -> bool {
        const QUERY: &[u8] = b"\x1b[6n";
        for &byte in chunk {
            if byte != QUERY[self.matched] {
                let _ = self.startup.send(false);
                return true;
            }
            self.matched += 1;
            if self.matched == QUERY.len() {
                let _ = self.startup.send(true);
                return true;
            }
        }
        false
    }
}
#[cfg(test)]
mod tests {
    use super::{CursorQuery, Output, PtySize, Shell, sync_channel, thread};
    use std::time::Duration;

    #[test]
    fn startup_query_can_span_reads_and_only_matches_at_start() {
        for (tail, expected) in [
            (b"6nextra".as_slice(), true),
            (b"2J\x1b[6n".as_slice(), false),
        ] {
            let (startup, rx) = sync_channel(1);
            let mut query = CursorQuery {
                matched: 0,
                startup,
            };
            assert!(!query.observe(b"\x1b["));
            assert!(rx.try_recv().is_err());
            assert!(query.observe(tail));
            assert_eq!(rx.try_recv(), Ok(expected));
        }
    }

    #[test]
    fn interactive_shell_accepts_input_and_is_reaped() {
        let tmp = tempfile::tempdir().unwrap();
        let (shell, mut output) = Shell::start(
            &tmp.path().canonicalize().unwrap(),
            PtySize::default(),
            &[("FORGE_PTY_MARKER".into(), "FORGE_CHECK".into())].into(),
        )
        .unwrap();
        let command = if cfg!(windows) {
            "echo %FORGE_PTY_MARKER% > shell-check.txt\r"
        } else {
            "printf \"$FORGE_PTY_MARKER\" > shell-check.txt\r"
        };
        let mut sent = false;
        let mut screen = vt100::Parser::default();
        let start = std::time::Instant::now();
        loop {
            while let Ok(Output::Bytes(bytes)) = output.try_recv() {
                screen.process(&bytes);
            }
            if !sent && (!cfg!(windows) || !screen.screen().contents().trim().is_empty()) {
                assert!(shell.send(command.as_bytes().to_vec()));
                sent = true;
            }
            if std::fs::read_to_string(tmp.path().join("shell-check.txt"))
                .is_ok_and(|s| s.contains("FORGE_CHECK"))
            {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "no shell output file (sent={sent}, closed={}, cursor={:?})",
                output.is_closed(),
                screen.screen().cursor_position()
            );
            thread::sleep(Duration::from_millis(25));
        }
        drop(shell);
        while !output.is_closed() {
            while output.try_recv().is_ok() {}
            assert!(
                start.elapsed() < Duration::from_secs(12),
                "terminal did not shut down"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }
}
