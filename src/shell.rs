use std::path::Path;
use std::{
    io::{Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    thread,
    time::Duration,
};
use tokio::sync::mpsc::{Receiver, Sender, channel, error::TrySendError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PtySize {
    pub rows: u16,
    pub cols: u16,
}

impl Default for PtySize {
    fn default() -> Self {
        Self { rows: 24, cols: 80 }
    }
}

enum Input {
    Keys(Vec<u8>),
    Resize(PtySize),
}

pub(crate) enum Output {
    Bytes(Vec<u8>),
    ResizeFailed,
}

#[cfg(unix)]
pub(crate) struct Shell {
    child: std::process::Child,
    input: Option<SyncSender<Input>>,
    closing: Arc<AtomicBool>,
}

#[cfg(windows)]
pub(crate) struct Shell {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    input: SyncSender<Input>,
    closing: Arc<AtomicBool>,
}

fn deliver_output(out: &mut Option<Sender<Output>>, closing: &AtomicBool, mut msg: Output) {
    loop {
        if closing.load(Ordering::Acquire) {
            *out = None;
            return;
        }
        let Some(tx) = out.as_ref() else {
            return;
        };
        match tx.try_send(msg) {
            Ok(()) => return,
            Err(TrySendError::Closed(_)) => {
                *out = None;
                return;
            }
            Err(TrySendError::Full(returned)) => {
                msg = returned;
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

impl Shell {
    pub(crate) fn send(&self, bytes: Vec<u8>) -> bool {
        #[cfg(unix)]
        let sender = self.input.as_ref();
        #[cfg(windows)]
        let sender = Some(&self.input);
        sender.is_some_and(|tx| tx.try_send(Input::Keys(bytes)).is_ok())
    }

    // Serialize resizes with keystrokes off the GPUI thread. ConPTY may block
    // while flushing a full command's output during ResizePseudoConsole.
    pub(crate) fn resize(&self, size: PtySize) -> bool {
        #[cfg(unix)]
        let sender = self.input.as_ref();
        #[cfg(windows)]
        let sender = Some(&self.input);
        sender.is_some_and(|tx| tx.try_send(Input::Resize(size)).is_ok())
    }

    #[cfg(unix)]
    pub(crate) fn start(
        root: &Path,
        size: PtySize,
        env: &crate::project_env::Env,
    ) -> anyhow::Result<(Self, Receiver<Output>)> {
        use std::sync::Mutex;

        // Serialize Unix PTY fork/exec calls so concurrent spawns on macOS do
        // not race on std's exec-status pipe close-on-exec window.
        static UNIX_SPAWN_LOCK: Mutex<()> = Mutex::new(());

        let (pty, pts) = pty_process::blocking::open()?;
        pty.resize(pty_process::Size::new(size.rows, size.cols))?;

        let shell_path = default_unix_shell(env);
        let basename = Path::new(&shell_path)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("sh");
        let mut cmd = pty_process::blocking::Command::new(&shell_path)
            .arg0(format!("-{basename}"))
            .current_dir(dunce::simplified(root));
        for (k, v) in env {
            cmd = cmd.env(k, v);
        }
        cmd = cmd
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor");

        // Spawn the child before creating pump threads so no newly created
        // thread is bootstrapping during fork(). `pty-process` keeps pre_exec
        // strictly async-signal-safe (only setsid + TIOCSCTTY).
        let child = {
            let _guard = UNIX_SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            cmd.spawn(pts)?
        };

        let pty = Arc::new(pty);
        let reader_pty = Arc::clone(&pty);
        let closing = Arc::new(AtomicBool::new(false));
        let reader_closing = Arc::clone(&closing);
        let (out, rx) = channel(32);
        let errors = out.downgrade();
        let (keys, input) = sync_channel(128);

        thread::Builder::new()
            .name("pty-output".into())
            .spawn(move || {
                let mut reader = &*reader_pty;
                let mut out = Some(out);
                let mut bytes = [0; 8192];
                loop {
                    match reader.read(&mut bytes) {
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            // Keep draining the PTY master until EOF/EIO even
                            // after the UI receiver closes: on macOS XNU,
                            // `ttyclose()`/`ttywait()` blocks child exit until
                            // the kernel output queue drains or master closes.
                            deliver_output(
                                &mut out,
                                &reader_closing,
                                Output::Bytes(bytes[..n].to_vec()),
                            );
                        }
                    }
                }
            })?;
        thread::Builder::new()
            .name("pty-input".into())
            .spawn(move || {
                let mut writer = &*pty;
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
                            if pty
                                .resize(pty_process::Size::new(size.rows, size.cols))
                                .is_err()
                                && let Some(out) = errors.upgrade()
                            {
                                let _ = out.try_send(Output::ResizeFailed);
                            }
                        }
                    }
                }
            })?;

        Ok((
            Self {
                child,
                input: Some(keys),
                closing,
            },
            rx,
        ))
    }

    #[cfg(windows)]
    pub(crate) fn start(
        root: &Path,
        size: PtySize,
        env: &crate::project_env::Env,
    ) -> anyhow::Result<(Self, Receiver<Output>)> {
        use portable_pty::{CommandBuilder, PtySize as WinPtySize, native_pty_system};

        let pair = native_pty_system().openpty(WinPtySize {
            rows: size.rows,
            cols: size.cols,
            ..Default::default()
        })?;
        let mut cmd = CommandBuilder::new_default_prog();
        cmd.cwd(dunce::simplified(root));
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;
        let closing = Arc::new(AtomicBool::new(false));
        let reader_closing = Arc::clone(&closing);
        let (out, rx) = channel(32);
        let errors = out.downgrade();
        let (keys, input) = sync_channel(128);
        // ConPTY can ask for the initial cursor position during CreateProcess.
        // Start both pumps before spawning and keep keystrokes behind that reply.
        let (startup, handshake) = sync_channel(1);
        thread::Builder::new()
            .name("pty-output".into())
            .spawn(move || {
                let mut query = Some(CursorQuery {
                    matched: 0,
                    startup,
                });
                let mut out = Some(out);
                let mut bytes = [0; 8192];
                loop {
                    match reader.read(&mut bytes) {
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Some(pending) = query.as_mut()
                                && pending.observe(&bytes[..n])
                            {
                                query = None;
                            }
                            deliver_output(
                                &mut out,
                                &reader_closing,
                                Output::Bytes(bytes[..n].to_vec()),
                            );
                        }
                    }
                }
            })?;
        thread::Builder::new()
            .name("pty-input".into())
            .spawn(move || {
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
                            if pair
                                .master
                                .resize(WinPtySize {
                                    rows: size.rows,
                                    cols: size.cols,
                                    ..Default::default()
                                })
                                .is_err()
                                && let Some(out) = errors.upgrade()
                            {
                                let _ = out.try_send(Output::ResizeFailed);
                            }
                        }
                    }
                }
            })?;
        let shell = Self {
            child: pair.slave.spawn_command(cmd)?,
            input: keys,
            closing,
        };
        drop(pair.slave);
        Ok((shell, rx))
    }
}

#[cfg(unix)]
fn default_unix_shell(env: &crate::project_env::Env) -> String {
    if let Some(shell) = env.get("SHELL")
        && !shell.is_empty()
        && Path::new(shell).is_file()
    {
        return shell.clone();
    }
    if let Ok(shell) = std::env::var("SHELL")
        && !shell.is_empty()
        && Path::new(&shell).is_file()
    {
        return shell;
    }
    let fallbacks: &[&str] = if cfg!(target_os = "macos") {
        &["/bin/zsh", "/bin/bash", "/bin/sh"]
    } else {
        &["/bin/bash", "/bin/sh"]
    };
    for candidate in fallbacks {
        if Path::new(candidate).is_file() {
            return (*candidate).to_owned();
        }
    }
    "/bin/sh".to_owned()
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Release);
        #[cfg(unix)]
        {
            self.input = None;
        }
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

    #[test]
    fn multiple_shells_start_and_reap_concurrently() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let handles: Vec<_> = (0..3)
            .map(|idx| {
                let root = root.clone();
                thread::spawn(move || {
                    let marker = format!("CONCURRENT_{idx}");
                    let file = format!("shell-{idx}.txt");
                    let (shell, mut output) = Shell::start(
                        &root,
                        PtySize::default(),
                        &[("FORGE_PTY_MARKER".into(), marker.clone())].into(),
                    )
                    .unwrap();
                    let command = if cfg!(windows) {
                        format!("echo %FORGE_PTY_MARKER% > {file}\r")
                    } else {
                        format!("printf \"$FORGE_PTY_MARKER\" > {file}\r")
                    };
                    let mut sent = false;
                    let mut screen = vt100::Parser::default();
                    let start = std::time::Instant::now();
                    loop {
                        while let Ok(Output::Bytes(bytes)) = output.try_recv() {
                            screen.process(&bytes);
                        }
                        if !sent
                            && (!cfg!(windows) || !screen.screen().contents().trim().is_empty())
                        {
                            assert!(shell.send(command.as_bytes().to_vec()));
                            sent = true;
                        }
                        if std::fs::read_to_string(root.join(&file))
                            .is_ok_and(|s| s.contains(&marker))
                        {
                            break;
                        }
                        assert!(
                            start.elapsed() < Duration::from_secs(10),
                            "concurrent shell {idx} timed out"
                        );
                        thread::sleep(Duration::from_millis(25));
                    }
                    drop(shell);
                    while !output.is_closed() {
                        while output.try_recv().is_ok() {}
                        assert!(
                            start.elapsed() < Duration::from_secs(14),
                            "concurrent shell {idx} did not shut down"
                        );
                        thread::sleep(Duration::from_millis(25));
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
    }

    #[test]
    fn drop_shell_after_closing_output_receiver_never_hangs() {
        let tmp = tempfile::tempdir().unwrap();
        let (shell, output) = Shell::start(
            &tmp.path().canonicalize().unwrap(),
            PtySize::default(),
            &Default::default(),
        )
        .unwrap();
        let cmd = if cfg!(windows) {
            "for /L %i in (1,1,400) do @echo line-%i\r"
        } else {
            "i=0; while [ $i -lt 400 ]; do echo line-$i; i=$((i+1)); done\r"
        };
        assert!(shell.send(cmd.as_bytes().to_vec()));
        thread::sleep(Duration::from_millis(150));
        drop(output);
        let start = std::time::Instant::now();
        drop(shell);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "dropping shell after receiver closed took {:?}",
            start.elapsed()
        );
    }
}
