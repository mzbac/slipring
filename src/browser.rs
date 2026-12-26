//! Opens Chrome with a "Slipring" camera added to every page.
//!
//! macOS only accepts new system-wide cameras from Apple-approved apps, so the camera is added
//! inside the browser instead. Chrome runs with its own profile and is driven over a private pair
//! of pipes, not a debugging port, so no other program can take control of it.

use crate::feed::FrameFeed;
use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, BufReader, PipeReader, PipeWriter, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

extern "C" {
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
}
const F_SETFD: i32 = 2;

const BROWSERS: [&str; 3] = [
    "Google Chrome.app/Contents/MacOS/Google Chrome",
    "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "Brave Browser.app/Contents/MacOS/Brave Browser",
];

const NEW_TAB: &str = "chrome://newtab/";

/// Runs in every page before the site's own code. Browsers only run JavaScript, so this part
/// cannot be Rust. It never opens the real webcam.
const CAMERA_SCRIPT: &str = r#"
(() => {
  // Taken away before the page can find it, whatever kind of page it is.
  const announce = window.slipringOpened;
  delete window.slipringOpened;

  const FEED = "$FEED", W = $W, H = $H, FPS = 30, ID = "slipring", LABEL = "Slipring";
  if (!navigator.mediaDevices || !window.MediaStreamTrackGenerator) return;
  const media = MediaDevices.prototype;
  const realGetUserMedia = media.getUserMedia;
  const realEnumerate = media.enumerateDevices;
  const realQuery = Permissions.prototype.query;
  // Chrome can run this twice on one page: once immediately and once as the page loads.
  if (realGetUserMedia.slipring) return;

  // Chrome's permission to reach this computer doubles as the permission to use Slipring: Slipring
  // sets it to your answer. Null in browsers without it, where the feed itself turns sites away.
  const permission = () => realQuery.call(navigator.permissions, { name: "loopback-network" }).catch(() => null);
  const origin = self.origin;
  // Only the site you are visiting may ask, not the ads and other sites embedded in it. Chrome would
  // extend your answer to them.
  const visited = origin !== "null" && [...location.ancestorOrigins].every((o) => o === origin);

  // Waits until you have allowed this site to use the camera.
  async function allowed() {
    const refuse = () => { throw new DOMException("Permission denied", "NotAllowedError"); };
    if (!visited) refuse();
    let status = await permission();
    if (!status || status.state !== "denied") announce(origin);
    while (status && status.state === "prompt") {
      await new Promise((r) => setTimeout(r, 50));
      status = await permission();
    }
    if (status && status.state === "denied") refuse();
  }

  let source = null, writer = null, pumping = false;
  const live = new Set();
  const inUse = () => {
    for (const t of live) if (t.readyState === "ended") live.delete(t);
    return live.size > 0;
  };

  function emit(bytes) {
    if (writer.desiredSize <= 0) return;
    writer.write(new VideoFrame(bytes, {
      format: "I420", codedWidth: W, codedHeight: H, timestamp: Math.round(performance.now() * 1000),
      colorSpace: { primaries: "bt709", transfer: "bt709", matrix: "bt709", fullRange: false },
    })).catch(() => {});
  }

  async function pump() {
    if (pumping) return;
    pumping = true;
    const frame = new Uint8Array(W * H * 3 / 2);
    while (inUse()) {
      try {
        const reader = (await fetch(FEED)).body.getReader();
        let filled = 0;
        while (inUse()) {
          const { done, value } = await reader.read();
          if (done) break;
          for (let at = 0; at < value.length;) {
            const part = value.subarray(at, at + frame.length - filled);
            frame.set(part, filled);
            filled += part.length;
            at += part.length;
            if (filled === frame.length) { emit(frame); filled = 0; }
          }
        }
        reader.cancel().catch(() => {});
      } catch (e) {
        console.warn("[slipring] video feed unavailable, retrying", e);
      }
      if (inUse()) await new Promise((r) => setTimeout(r, 500));
    }
    pumping = false;
  }

  function dress(track, constraints) {
    const clone = track.clone.bind(track);
    const set = (name, value) => Object.defineProperty(track, name, { value, configurable: true });
    Object.defineProperty(track, "label", { get: () => LABEL, configurable: true });
    set("getSettings", () => ({
      deviceId: ID, groupId: ID, width: W, height: H, frameRate: FPS, aspectRatio: W / H, resizeMode: "none",
    }));
    set("getCapabilities", () => ({
      deviceId: ID, groupId: ID, width: { min: 1, max: W }, height: { min: 1, max: H },
      frameRate: { min: 1, max: FPS }, aspectRatio: { min: 1 / H, max: W }, facingMode: [], resizeMode: ["none"],
    }));
    set("getConstraints", () => constraints);
    set("applyConstraints", async (c) => { constraints = c || {}; });
    set("clone", () => dress(clone(), constraints));
    live.add(track);
    pump();
    return track;
  }

  function openCamera(constraints) {
    if (!source) {
      source = new MediaStreamTrackGenerator({ kind: "video" });
      writer = source.writable.getWriter();
    }
    return dress(source.clone(), typeof constraints === "object" ? constraints : {});
  }

  // A page that names no camera gets Slipring, so the real webcam is never used by accident.
  function wantsSlipring(video) {
    const id = video === true ? undefined : video.deviceId;
    if (id === undefined || id === null || id === "") return true;
    const named = typeof id === "object" && !Array.isArray(id) ? [id.exact, id.ideal] : [id];
    const ids = named.flat().filter(Boolean);
    return ids.length === 0 || ids.includes(ID);
  }

  media.getUserMedia = async function getUserMedia(constraints) {
    if (!constraints || !constraints.video || !wantsSlipring(constraints.video)) {
      return realGetUserMedia.call(this, constraints);
    }
    await allowed();
    const stream = constraints.audio
      ? await realGetUserMedia.call(this, { audio: constraints.audio })
      : new MediaStream();
    stream.addTrack(openCamera(constraints.video));
    return stream;
  };

  media.getUserMedia.slipring = true;

  media.enumerateDevices = async function enumerateDevices() {
    // As with any camera, sites only learn its name once you have allowed them to use it.
    const status = await permission();
    const known = visited && (!status || status.state === "granted");
    const [id, label] = known ? [ID, LABEL] : ["", ""];
    const info = { deviceId: id, groupId: id, kind: "videoinput", label };
    const camera = Object.create(InputDeviceInfo.prototype);
    for (const key in info) Object.defineProperty(camera, key, { value: info[key], enumerable: true });
    Object.defineProperty(camera, "toJSON", { value: () => info });
    Object.defineProperty(camera, "getCapabilities", { value: () => (id ? { deviceId: id, groupId: id } : {}) });
    // Chrome reports cameras it has no permission for as blank entries; drop those.
    const real = (await realEnumerate.call(this)).filter((d) => d.kind !== "videoinput" || d.deviceId);
    return [camera, ...real];
  };

  Permissions.prototype.query = async function query(descriptor) {
    const status = visited && descriptor && descriptor.name === "camera" ? await permission() : null;
    if (!status) return realQuery.call(this, descriptor);
    return Object.defineProperty(status, "name", { value: "camera", configurable: true });
  };
})();
"#;

pub fn find_browser() -> Option<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    let roots = [PathBuf::from("/Applications"), Path::new(&home).join("Applications")];
    BROWSERS.iter().flat_map(|b| roots.iter().map(move |r| r.join(b))).find(|p| p.exists())
}

fn command(exe: &Path, profile: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.arg(format!("--user-data-dir={}", profile.display()))
        .args(["--no-first-run", "--no-default-browser-check"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

/// Opens Slipring's browser profile without the camera, for signing in to sites, and waits until
/// it quits.
pub fn sign_in(profile: &Path, url: Option<&str>) -> io::Result<()> {
    let exe = find_browser().ok_or_else(|| io::Error::other("Google Chrome is not installed"))?;
    fs::create_dir_all(profile)?;
    command(&exe, profile).arg(url.unwrap_or(NEW_TAB)).spawn()?.wait().map(|_| ())
}

pub struct Browser {
    child: Child,
    commands: Arc<Mutex<PipeWriter>>,
}

/// Decides which sites may use the camera. Each is asked about once.
struct Door {
    ask: Mutex<Box<dyn Fn(&str) -> bool + Send>>,
    known: Mutex<HashSet<String>>,
    feed: Arc<FrameFeed>,
    commands: Arc<Mutex<PipeWriter>>,
}

impl Door {
    /// Asks in the background, since you may take a while and other pages need to load.
    fn knock(self: &Arc<Self>, origin: &str) {
        if self.known.lock().unwrap().insert(origin.to_string()) {
            let (door, origin) = (self.clone(), origin.to_string());
            std::thread::spawn(move || {
                let yes = (door.ask.lock().unwrap())(&origin);
                let _ = door.answer(&origin, yes); // an error just means the browser is gone
            });
        }
    }

    fn answer(&self, origin: &str, yes: bool) -> io::Result<()> {
        self.known.lock().unwrap().insert(origin.to_string());
        if yes {
            self.feed.allow(origin);
        }
        send(&self.commands, None, "Browser.setPermission", &format!(
            r#"{{"permission":{{"name":"loopback-network"}},"setting":"{}","origin":{}}}"#,
            if yes { "granted" } else { "denied" }, quote(origin),
        ))
    }
}

impl Browser {
    /// Opens `url`, or an empty tab, with the Slipring camera showing `feed`. The site of `url` may
    /// use it. For every other site, `ask` is given its origin and decides.
    pub fn launch(
        url: Option<&str>,
        feed: &Arc<FrameFeed>,
        profile: &Path,
        ask: impl Fn(&str) -> bool + Send + 'static,
        extra_args: &[&str],
    ) -> io::Result<Self> {
        let exe = find_browser().ok_or_else(|| io::Error::other("Google Chrome is not installed"))?;
        fs::create_dir_all(profile)?;

        // Chrome reads commands from fd 3 and writes events to fd 4. The shell moves our pipes
        // there, which avoids clobbering descriptors that std uses while spawning.
        let (child_in, commands) = io::pipe()?;
        let (events, child_out) = io::pipe()?;
        let (r, w) = (child_in.as_raw_fd(), child_out.as_raw_fd());
        unsafe {
            fcntl(r, F_SETFD, 0);
            fcntl(w, F_SETFD, 0);
        }
        let chrome = command(&exe, profile);
        let child = Command::new("/bin/bash")
            .arg("-c")
            .arg(format!("exec \"$@\" 3<&{r} 4>&{w}"))
            .arg("slipring")
            .arg(chrome.get_program())
            .args(chrome.get_args())
            .arg("--remote-debugging-pipe")
            .args(extra_args)
            .arg(if url.is_some() { "about:blank" } else { NEW_TAB })
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        drop((child_in, child_out));

        let (width, height) = feed.size();
        let script = CAMERA_SCRIPT
            .replace("$FEED", feed.url())
            .replace("$W", &width.to_string())
            .replace("$H", &height.to_string());

        let commands = Arc::new(Mutex::new(commands));
        let door = Arc::new(Door {
            ask: Mutex::new(Box::new(ask)),
            known: Mutex::default(),
            feed: feed.clone(),
            commands: commands.clone(),
        });
        if let Some(origin) = url.and_then(origin_of) {
            door.answer(origin, true)?;
        }
        send(&commands, None, "Target.setAutoAttach", AUTO_ATTACH)?;

        let url = url.map(str::to_string);
        std::thread::spawn(move || {
            let _ = drive(events, &door, &script, url); // ends when Chrome closes its pipe
        });
        Ok(Self { child, commands })
    }

    pub fn has_exited(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = send(&self.commands, None, "Browser.close", "{}");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.has_exited() {
            if Instant::now() > deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

// New pages stay paused until the camera script is in place.
const AUTO_ATTACH: &str = r#"{"autoAttach":true,"waitForDebuggerOnStart":true,"flatten":true}"#;

fn send(pipe: &Mutex<PipeWriter>, session: Option<&str>, method: &str, params: &str) -> io::Result<()> {
    let session = session.map(|s| format!(r#","sessionId":{}"#, quote(s))).unwrap_or_default();
    static NEXT_ID: AtomicU32 = AtomicU32::new(1);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let msg = format!("{{\"id\":{id},\"method\":\"{method}\",\"params\":{params}{session}}}\0");
    pipe.lock().unwrap().write_all(msg.as_bytes())
}

fn drive(events: PipeReader, door: &Arc<Door>, script: &str, mut url: Option<String>) -> io::Result<()> {
    let pipe = &door.commands;
    let mut events = BufReader::new(events);
    let mut raw = Vec::new();
    while events.read_until(0, &mut raw)? > 0 {
        let msg = String::from_utf8_lossy(&raw).into_owned();
        raw.clear();
        if let Some(error) = msg.split_once(r#""error":{"#) {
            if msg.starts_with(r#"{"id":"#) {
                eprintln!("[browser] {}", field(error.1, "message").unwrap_or("command failed"));
            }
            continue;
        }
        if msg.starts_with(r#"{"method":"Runtime.bindingCalled""#) {
            if let Some(origin) = field(&msg, "payload").filter(|o| is_origin(o)) {
                door.knock(origin);
            }
            continue;
        }
        if !msg.starts_with(r#"{"method":"Target.attachedToTarget""#) {
            continue;
        }
        let (Some(session), Some(kind)) = (field(&msg, "sessionId"), field(&msg, "type")) else { continue };
        let session = Some(session);
        if kind == "page" || kind == "iframe" {
            send(pipe, session, "Page.enable", "{}")?;
            send(pipe, session, "Runtime.enable", "{}")?;
            send(pipe, session, "Runtime.addBinding", r#"{"name":"slipringOpened"}"#)?;
            let source = format!(r#"{{"source":{},"runImmediately":true}}"#, quote(script));
            send(pipe, session, "Page.addScriptToEvaluateOnNewDocument", &source)?;
            send(pipe, session, "Target.setAutoAttach", AUTO_ATTACH)?;
        }
        send(pipe, session, "Runtime.runIfWaitingForDebugger", "{}")?;
        if kind == "page" {
            if let Some(url) = url.take() {
                send(pipe, session, "Page.navigate", &format!(r#"{{"url":{}}}"#, quote(&url)))?;
            }
        }
    }
    Ok(())
}

/// First string value of `"key":"..."`. Quotes inside JSON strings are escaped, so page-controlled
/// text such as titles can never match the unescaped pattern.
fn field<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let start = json.find(&format!("\"{key}\":\""))? + key.len() + 4;
    json[start..].split('"').next()
}

fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The value comes from the page, so accept nothing but a plain web origin.
fn is_origin(s: &str) -> bool {
    let host = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://"));
    host.is_some_and(|h| !h.is_empty() && h.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c)))
}

/// The site a link leads to. None if the link is unusual, so that you are asked instead.
fn origin_of(url: &str) -> Option<&str> {
    let host = url.find("://")? + 3;
    let end = url[host..].find(['/', '?', '#']).map_or(url.len(), |i| host + i);
    Some(&url[..end]).filter(|o| is_origin(o))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_quotes_json() {
        let msg = r#"{"method":"Target.attachedToTarget","params":{"sessionId":"AB","targetInfo":{"title":"\"type\":\"x\"","type":"page"}}}"#;
        assert_eq!(field(msg, "sessionId"), Some("AB"));
        assert_eq!(field(msg, "type"), Some("page"));
        assert_eq!(quote("a\"b\\c\n"), r#""a\"b\\c\u000a""#);
        assert!(is_origin("https://calls.example.com") && is_origin("http://127.0.0.1:8080"));
        assert!(!is_origin("null") && !is_origin("https://a/b") && !is_origin("chrome://settings"));
        assert_eq!(origin_of("https://calls.example.com/abc?x=1"), Some("https://calls.example.com"));
        assert_eq!(origin_of("http://127.0.0.1:8080"), Some("http://127.0.0.1:8080"));
        assert_eq!(origin_of("https://calls.example.com@evil.example/"), None);
    }
}
