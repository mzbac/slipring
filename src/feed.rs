//! Serves the composited video to the browser as raw I420 frames over loopback HTTP.

use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

struct Latest {
    seq: u64,
    frame: Arc<Vec<u8>>,
}

struct Shared {
    latest: Mutex<Latest>,
    changed: Condvar,
    /// Sites that may watch.
    allowed: Mutex<HashSet<String>>,
}

pub struct FrameFeed {
    shared: Arc<Shared>,
    url: String,
    width: usize,
    height: usize,
}

impl FrameFeed {
    /// Starts serving a black frame. `width` and `height` must be even.
    pub fn start(width: usize, height: usize) -> io::Result<Self> {
        let mut black = vec![16u8; width * height];
        black.resize(width * height * 3 / 2, 128);
        let shared = Arc::new(Shared {
            latest: Mutex::new(Latest { seq: 1, frame: Arc::new(black) }),
            changed: Condvar::new(),
            allowed: Mutex::default(),
        });

        // The path is a secret so other local programs cannot watch the feed. A site that opens the
        // camera can learn it, so sites must be allowed as well.
        let mut secret = [0u8; 16];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut secret)?;
        let path: String = std::iter::once("/".to_string()).chain(secret.map(|b| format!("{b:02x}"))).collect();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let url = format!("http://{}{path}", listener.local_addr()?);
        let server = shared.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (shared, path) = (server.clone(), path.clone());
                std::thread::spawn(move || {
                    let _ = serve(stream, &shared, &path); // an error just means the page went away
                });
            }
        });
        Ok(Self { shared, url, width, height })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// Lets a site, such as `https://calls.example.com`, watch the feed.
    pub fn allow(&self, origin: &str) {
        self.shared.allowed.lock().unwrap().insert(origin.to_string());
    }

    /// Makes `frame`, I420 of the feed's size, the current picture. Slow readers skip frames
    /// instead of lagging behind.
    pub fn publish(&self, frame: Vec<u8>) {
        assert_eq!(frame.len(), self.width * self.height * 3 / 2, "frame does not match the feed size");
        let mut latest = self.shared.latest.lock().unwrap();
        latest.seq += 1;
        latest.frame = Arc::new(frame);
        self.shared.changed.notify_all();
    }
}

fn serve(mut stream: TcpStream, shared: &Shared, path: &str) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.set_nodelay(true)?;

    let mut lines = BufReader::new(stream.try_clone()?.take(8192)).lines();
    let request = lines.next().transpose()?.unwrap_or_default();
    // Browsers always name the site here, and pages cannot change it.
    let mut origin = String::new();
    for line in lines {
        let line = line?;
        match line.split_once(':') {
            Some((name, value)) if name.eq_ignore_ascii_case("origin") => origin = value.trim().to_string(),
            _ if line.is_empty() => break,
            _ => {}
        }
    }
    let mut parts = request.split_whitespace();
    if parts.next() != Some("GET") || parts.next() != Some(path) {
        return stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
    if !shared.allowed.lock().unwrap().contains(&origin) {
        return stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nCache-Control: no-store\r\n\
         Access-Control-Allow-Origin: {origin}\r\nConnection: close\r\n\r\n",
    )?;

    let mut seen = 0;
    loop {
        let frame = {
            let guard = shared.latest.lock().unwrap();
            // Repeat a still picture once a second so late viewers are never left without one.
            let (guard, _) = shared
                .changed
                .wait_timeout_while(guard, Duration::from_secs(1), |l| l.seq == seen)
                .unwrap();
            seen = guard.seq;
            guard.frame.clone()
        };
        stream.write_all(&frame)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The status line of the reply to a request for `path` from a page on `origin`.
    fn ask(feed: &FrameFeed, path: &str, origin: &str) -> String {
        let addr = feed.url().trim_start_matches("http://").split('/').next().unwrap();
        let mut stream = TcpStream::connect(addr).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\nHost: {addr}\r\norigin: {origin}\r\n\r\n").unwrap();
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply).unwrap();
        reply
    }

    #[test]
    fn only_allowed_sites_with_the_secret_path_may_watch() {
        let feed = FrameFeed::start(4, 4).unwrap();
        let secret = format!("/{}", feed.url().rsplit('/').next().unwrap());
        feed.allow("https://good.example");
        assert!(ask(&feed, &secret, "https://good.example").contains("200"));
        assert!(ask(&feed, &secret, "https://evil.example").contains("403"));
        assert!(ask(&feed, &secret, "").contains("403"));
        assert!(ask(&feed, "/", "https://good.example").contains("404"));
    }
}
