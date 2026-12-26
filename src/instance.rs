use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

pub const LOCK_FILE: &str = "app.lock";
pub const SOCKET_FILE: &str = "app.sock";
const SHOW: &[u8] = b"show\n";
const QUIT: &[u8] = b"quit\n";
const CONNECT_TRIES: u32 = 20;
const CONNECT_PAUSE: Duration = Duration::from_millis(100);
const READ_TIMEOUT: Duration = Duration::from_secs(1);
const QUIT_POLL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message {
    Show,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    Quit,
    NotRunning,
}

pub enum Claim {
    First(Instance),
    Running,
}

pub struct Instance {
    _lock: File,
    listener: UnixListener,
    socket: PathBuf,
}

pub fn claim(dir: &Path) -> io::Result<Claim> {
    fs::create_dir_all(dir)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join(LOCK_FILE))?;
    if !try_lock(&lock)? {
        return Ok(Claim::Running);
    }
    let socket = dir.join(SOCKET_FILE);
    match fs::remove_file(&socket) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    Ok(Claim::First(Instance {
        _lock: lock,
        listener,
        socket,
    }))
}

impl Instance {
    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn serve(&self, on_message: impl Fn(Message) + Send + 'static) -> io::Result<()> {
        let listener = self.listener.try_clone()?;
        thread::Builder::new()
            .name("instance".to_string())
            .spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else {
                        continue;
                    };
                    if let Some(message) = read_message(&mut stream) {
                        on_message(message);
                    }
                }
            })
            .map(drop)
    }
}

fn read_message(stream: &mut UnixStream) -> Option<Message> {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let mut buffer = [0_u8; 16];
    let mut filled = 0;
    while filled < buffer.len() {
        match stream.read(&mut buffer[filled..]) {
            Ok(0) | Err(_) => break,
            Ok(read) => filled += read,
        }
        if buffer[..filled].ends_with(b"\n") {
            break;
        }
    }
    match &buffer[..filled] {
        SHOW => Some(Message::Show),
        QUIT => Some(Message::Quit),
        _ => None,
    }
}

pub fn show_running(dir: &Path) -> io::Result<()> {
    send(dir, SHOW)
}

pub fn quit_running(dir: &Path, wait: Duration) -> io::Result<Stopped> {
    if !is_running(dir)? {
        return Ok(Stopped::NotRunning);
    }
    send(dir, QUIT)?;
    let started = Instant::now();
    while is_running(dir)? {
        if started.elapsed() >= wait {
            return Err(io::Error::from(io::ErrorKind::TimedOut));
        }
        thread::sleep(QUIT_POLL);
    }
    Ok(Stopped::Quit)
}

fn is_running(dir: &Path) -> io::Result<bool> {
    let lock = match File::open(dir.join(LOCK_FILE)) {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    try_lock(&lock).map(|locked| !locked)
}

fn try_lock(lock: &File) -> io::Result<bool> {
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock {
        Ok(false)
    } else {
        Err(error)
    }
}

fn send(dir: &Path, message: &[u8]) -> io::Result<()> {
    let socket = dir.join(SOCKET_FILE);
    let mut last_error = None;
    for _ in 0..CONNECT_TRIES {
        match UnixStream::connect(&socket) {
            Ok(mut stream) => return stream.write_all(message),
            Err(error) => {
                last_error = Some(error);
                thread::sleep(CONNECT_PAUSE);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::from(io::ErrorKind::NotConnected)))
}
