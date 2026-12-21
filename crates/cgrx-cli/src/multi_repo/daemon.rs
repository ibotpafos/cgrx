//! One graph owner, bounded socket readers, sequential MCP dispatch.
use super::{configured, idle_wait, maintain, read_frames};
use serde_json::json;
use std::fs::{self, File};
use std::io::{self, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::Duration;
mod core;

fn private(path: &Path) -> io::Result<()> {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: geteuid has no arguments or preconditions.
    let uid = unsafe { geteuid() };
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let dir = parent.symlink_metadata()?;
    if !path.is_absolute() || !dir.is_dir() || dir.uid() != uid || dir.mode() & 0o077 != 0 {
        return Err(io::Error::other(
            "use an absolute socket in your own 0700 directory",
        ));
    }
    match path.symlink_metadata() {
        Ok(meta) if meta.file_type().is_socket() && meta.uid() == uid => Ok(()),
        Ok(_) => Err(io::Error::other("refusing non-socket or foreign endpoint")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub(in crate::multi_repo) fn client(path: &Path) -> io::Result<()> {
    private(path)?;
    let mut socket = UnixStream::connect(path)?;
    let mut writer = socket.try_clone()?;
    std::thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut writer);
        let _ = writer.shutdown(Shutdown::Write);
    });
    io::copy(&mut socket, &mut io::stdout().lock())?;
    Ok(())
}

pub(crate) fn connect(path: &str) -> Result<(), String> {
    client(Path::new(path)).map_err(|e| e.to_string())
}

struct Request {
    client: u64,
    line: String,
    reply: mpsc::SyncSender<String>,
}

enum Event {
    Frame(Request),
    Wake,
    Stopped,
}

fn handle(mut stream: UnixStream, client: u64, tx: mpsc::SyncSender<Event>) -> io::Result<()> {
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let reader = BufReader::new(stream.try_clone()?);
    read_frames(reader, |frame| {
        let response = match frame {
            Err(message) => {
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":message}})
                    .to_string()
            }
            Ok(line) if line.trim().is_empty() => return true,
            Ok(line) => {
                let (reply, rx) = mpsc::sync_channel(1);
                if tx
                    .send(Event::Frame(Request {
                        client,
                        line,
                        reply,
                    }))
                    .is_err()
                {
                    return false;
                }
                let Ok(answer) = rx.recv() else {
                    return false;
                };
                answer
            }
        };
        response.is_empty() || writeln!(stream, "{response}").is_ok()
    });
    Ok(())
}

fn bind(path: &Path) -> io::Result<(UnixListener, File)> {
    private(path)?;
    let lock = File::open(path.parent().unwrap())?;
    lock.try_lock()
        .map_err(|_| io::Error::other("daemon directory already in use"))?;
    if path.exists() {
        match UnixStream::connect(path) {
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => fs::remove_file(path)?,
            _ => return Err(io::Error::other("socket already in use")),
        }
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok((listener, lock))
}

pub(crate) fn daemon(path: &str, args: &[String]) -> Result<(), String> {
    let (registry, options) = core::arguments(args)?;
    let mut router = configured(&options, true)?;
    let (tx, rx) = mpsc::sync_channel::<Event>(8);
    let mut core = core::Core::new(registry, &router, &tx)?;
    let (listener, _lock) = bind(Path::new(path)).map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        let slots = Arc::new(());
        for (id, stream) in (1..=u64::MAX).zip(listener.incoming()) {
            let Ok(stream) = stream else {
                break;
            };
            if Arc::strong_count(&slots) > 16 {
                continue;
            }
            let slot = slots.clone();
            let send = tx.clone();
            std::thread::spawn(move || {
                let _guard = slot;
                let _ = handle(stream, id, send);
            });
        }
        let _ = tx.send(Event::Stopped);
    });
    println!("ready");
    io::stdout().flush().map_err(|e| e.to_string())?;
    loop {
        router.reap_idle();
        let wait = idle_wait(&router).into_iter().chain(core.wait()).min();
        let event = match wait {
            Some(wait) => rx.recv_timeout(wait),
            None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        match event {
            Ok(Event::Wake) => continue,
            Ok(Event::Frame(request)) => {
                router.client = request.client;
                let response = core
                    .inspect(&request.line, &router)
                    .unwrap_or_else(|| router.dispatch(&request.line));
                router.complete_response();
                let _ = request.reply.send(response);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if idle_wait(&router).is_some_and(|t| t.is_zero()) {
                    maintain(&mut router);
                } else {
                    core.run_one(&mut router);
                }
            }
            Ok(Event::Stopped) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("daemon listener stopped".into());
            }
        }
    }
}
