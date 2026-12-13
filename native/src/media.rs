//! Private child process. Only the parent pipe can grant access to an open file.
//! HTTP clients can supply a capability, never a path.
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufRead, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
struct Grant {
    token: String,
    origin: String,
    path: String,
    mime: String,
}

struct Session {
    active: Mutex<Vec<Arc<Transfer>>>,
    file: File,
    size: u64,
    origin: String,
    mime: String,
}

struct Transfer {
    socket: TcpStream,
    cancelled: Mutex<Option<Instant>>,
}

impl Session {
    fn send(&self, socket: &mut TcpStream, start: u64, end: u64) -> io::Result<()> {
        let current = Arc::new(Transfer {
            socket: socket.try_clone()?,
            cancelled: Mutex::default(),
        });
        {
            let mut active = self.active.lock().unwrap();
            // Allow parallel metadata and playback reads. A newer seek takes
            // precedence over an abandoned write blocked in the kernel.
            if active.len() >= 2 {
                let old = active.remove(0);
                *old.cancelled.lock().unwrap() = Some(Instant::now());
                let _ = old.socket.shutdown(std::net::Shutdown::Both);
            }
            active.push(current.clone());
        }
        eprintln!("start");
        let mut stats = TransferStats::default();
        let result = transfer(&self.file, socket, start, end, &mut stats);
        if let Some(first) = stats.first {
            eprintln!(
                "timing {} {} {}",
                first.as_secs_f64(),
                stats.io.as_secs_f64(),
                stats.elapsed.as_secs_f64()
            );
        }
        let finished = Instant::now();
        self.active
            .lock()
            .unwrap()
            .retain(|t| !Arc::ptr_eq(t, &current));
        let cancelled = *current.cancelled.lock().unwrap();
        drop(current);
        if result.is_err() || cancelled.is_some() {
            let _ = socket.shutdown(std::net::Shutdown::Both);
            eprintln!(
                "cancel {}",
                cancelled.unwrap_or(finished).elapsed().as_secs_f64()
            );
        } else {
            eprintln!("done");
        }
        result
    }
}

type Sessions = Arc<Mutex<HashMap<String, (Instant, Arc<Session>)>>>;
const TTL: Duration = Duration::from_secs(600);
const MAX_SESSIONS: usize = 128;

fn grant(sessions: &Sessions, g: Grant) -> io::Result<()> {
    let file = File::open(g.path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let session = Session {
        active: Mutex::default(),
        file,
        size: meta.len(),
        origin: g.origin,
        mime: g.mime,
    };
    let mut map = sessions.lock().unwrap();
    map.retain(|_, (used, _)| used.elapsed() < TTL);
    if map.len() >= MAX_SESSIONS {
        let oldest = map.iter().min_by_key(|(_, (at, _))| at).unwrap().0.clone();
        map.remove(&oldest);
    }
    map.insert(g.token, (Instant::now(), Arc::new(session)));
    Ok(())
}

fn handle(mut socket: TcpStream, sessions: &Sessions) -> io::Result<()> {
    let mut buf = [0; 16384];
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut req = httparse::Request::new(&mut headers);
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut n = 0;
    loop {
        socket.set_read_timeout(Some(deadline.saturating_duration_since(Instant::now())))?;
        let count = socket.read(&mut buf[n..])?;
        if count == 0 {
            return Ok(());
        }
        n += count;
        if buf[..n].windows(4).any(|s| s == b"\r\n\r\n") {
            break;
        }
    }
    if !matches!(req.parse(&buf[..n]), Ok(httparse::Status::Complete(_))) {
        return Ok(());
    }
    let header = |key: &str| {
        req.headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(key))
            .and_then(|h| std::str::from_utf8(h.value).ok())
    };
    let token = req.path.unwrap_or("").strip_prefix('/').unwrap_or("");
    let session = {
        let mut map = sessions.lock().unwrap();
        map.get_mut(token).and_then(|(at, session)| {
            if at.elapsed() >= TTL || header("Origin") != Some(&session.origin) {
                return None;
            }
            *at = Instant::now();
            Some(session.clone())
        })
    };
    socket.set_write_timeout(Some(Duration::from_secs(15)))?;
    let Some(session) = session else {
        return socket.write_all(
            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
    };
    let cors = format!("Access-Control-Allow-Origin: {}\r\nVary: Origin\r\nConnection: close\r\nCache-Control: private, no-store\r\n",session.origin);
    match req.method {
        Some("OPTIONS") => return write!(socket,"HTTP/1.1 204 No Content\r\n{cors}Access-Control-Allow-Methods: GET, HEAD\r\nAccess-Control-Allow-Headers: Range\r\n\r\n"),
        Some("GET" | "HEAD") => (),
        _ => return write!(socket,"HTTP/1.1 405 Method Not Allowed\r\n{cors}Allow: GET, HEAD, OPTIONS\r\nContent-Length: 0\r\n\r\n")
    }
    let size = session.size;
    let (status, start, end) = match header("Range").filter(|_| header("If-Range").is_none()) {
        Some(value) if value.starts_with("bytes=") && !value.contains(',') => {
            let Some((start, end)) = byte_range(&value[6..], size) else {
                return write!(socket,"HTTP/1.1 416 Range Not Satisfiable\r\n{cors}Content-Range: bytes */{size}\r\nContent-Length: 0\r\n\r\n");
            };
            (
                format!(
                    "206 Partial Content\r\nContent-Range: bytes {start}-{}/{size}",
                    end - 1
                ),
                start,
                end,
            )
        }
        _ => ("200 OK".into(), 0, size),
    };
    write!(socket,"HTTP/1.1 {status}\r\n{cors}Accept-Ranges: bytes\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n",session.mime,end-start)?;
    if req.method == Some("GET") {
        session.send(&mut socket, start, end)?;
    }
    Ok(())
}

// Exclusive end. Only cap open-ended browser requests, preserving explicit spans.
fn byte_range(value: &str, size: u64) -> Option<(u64, u64)> {
    let (first, last) = value.split_once('-')?;
    let number = |s: &str| {
        s.bytes()
            .all(|x| x.is_ascii_digit())
            .then(|| s.parse::<u64>().ok())
            .flatten()
    };
    if first.is_empty() {
        let count = number(last)?;
        return (count > 0).then_some((size.saturating_sub(count), size));
    }
    let start = number(first)?;
    let end = if last.is_empty() {
        start.saturating_add(8 * 1024 * 1024)
    } else {
        number(last)?.saturating_add(1)
    }
    .min(size);
    (start < end).then_some((start, end))
}

// Explicit offsets keep concurrent ranges independent on the same file handle.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn send_file(file: &File, socket: &TcpStream, offset: u64, len: usize) -> io::Result<usize> {
    use std::os::fd::AsRawFd;
    let input = file.as_raw_fd();
    let output = socket.as_raw_fd();
    #[cfg(target_os = "linux")]
    {
        let mut pos = offset as libc::off_t;
        // SAFETY: live descriptors, valid offset pointer and bounded byte count.
        let n = unsafe { libc::sendfile(output, input, &mut pos, len) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n as usize)
    }
    #[cfg(target_os = "macos")]
    {
        let mut count = len as libc::off_t;
        // SAFETY: both descriptors live for this call. No header/trailer buffers.
        let result = unsafe {
            libc::sendfile(
                input,
                output,
                offset as libc::off_t,
                &mut count,
                std::ptr::null_mut(),
                0,
            )
        };
        if result != 0 && count == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(count as usize)
    }
}

#[derive(Default)]
struct TransferStats {
    first: Option<Duration>,
    io: Duration,
    elapsed: Duration,
}

fn transfer(
    file: &File,
    socket: &mut TcpStream,
    mut offset: u64,
    end: u64,
    stats: &mut TransferStats,
) -> io::Result<()> {
    let started = Instant::now();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    while offset < end {
        // Bound the first write and recheck socket errors between chunks.
        let len = (end - offset).min(if stats.first.is_none() {
            64 * 1024
        } else {
            512 * 1024
        }) as usize;
        let before = Instant::now();
        match send_file(file, socket, offset, len) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                stats.io += before.elapsed();
                stats.elapsed = started.elapsed();
                stats.first.get_or_insert(stats.elapsed);
                offset += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)
                ) =>
            {
                break
            }
            Err(e) => return Err(e),
        }
    }
    if offset == end {
        return Ok(());
    }
    let mut buf = vec![0; 256 * 1024];
    while offset < end {
        let len = (end - offset).min(buf.len() as u64) as usize;
        let before = Instant::now();
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, &mut buf[..len], offset)?;
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(file, &mut buf[..len], offset)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        stats.io += before.elapsed();
        socket.write_all(&buf[..n])?;
        stats.elapsed = started.elapsed();
        stats.first.get_or_insert(stats.elapsed);
        offset += n as u64;
    }
    Ok(())
}

pub fn serve(bind: &str) -> io::Result<()> {
    let listener = TcpListener::bind(bind)?;
    let port = listener.local_addr()?.port();
    let sessions = Sessions::default();
    let clients = sessions.clone();
    thread::spawn(move || {
        let count = Arc::new(AtomicUsize::new(0));
        for socket in listener.incoming().flatten() {
            if count.load(Ordering::Relaxed) >= 48 {
                continue;
            }
            let map = clients.clone();
            let busy = count.clone();
            count.fetch_add(1, Ordering::Relaxed);
            if thread::Builder::new()
                .spawn(move || {
                    let _ = handle(socket, &map);
                    busy.fetch_sub(1, Ordering::Relaxed);
                })
                .is_err()
            {
                count.fetch_sub(1, Ordering::Relaxed);
            }
        }
    });
    let cleanup = sessions.clone();
    thread::spawn(move || loop {
        thread::sleep(Duration::from_secs(30));
        cleanup
            .lock()
            .unwrap()
            .retain(|_, (at, _)| at.elapsed() < TTL);
    });
    println!("{port}");
    for line in io::stdin().lock().lines() {
        let g: Grant = serde_json::from_str(&line?)?;
        println!("{}", grant(&sessions, g).is_ok());
    }
    Ok(())
}
