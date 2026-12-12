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
    file: File,
    size: u64,
    origin: String,
    mime: String,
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
    write!(
        socket,
        "HTTP/1.1 200 OK\r\n{cors}Content-Type: {}\r\nContent-Length: {}\r\n\r\n",
        session.mime, session.size
    )?;
    if req.method == Some("GET") {
        transfer(&session.file, &mut socket, 0, session.size)?;
    }
    Ok(())
}

fn transfer(file: &File, socket: &mut TcpStream, mut offset: u64, end: u64) -> io::Result<()> {
    let mut buf = vec![0; 256 * 1024];
    while offset < end {
        let len = (end - offset).min(buf.len() as u64) as usize;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, &mut buf[..len], offset)?;
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(file, &mut buf[..len], offset)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        socket.write_all(&buf[..n])?;
        offset += n as u64;
    }
    Ok(())
}

pub fn serve() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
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
