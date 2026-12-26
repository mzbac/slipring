//! End to end: real (headless) Chrome joins a call on a fake meeting site served from this machine,
//! and the far end of the call must see our frames. No outside site, camera or mic is used.
//! Skipped when no supported browser is installed.

use slipring_core::browser::{find_browser, Browser};
use slipring_core::feed::FrameFeed;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const PAGE: &str = include_str!("fake_meeting.html");
// The rules that matter on real meeting sites: nonce-only scripts and trusted types.
const POLICY: &str = "script-src 'nonce-slipring' 'strict-dynamic'; object-src 'none'; \
                      base-uri 'self'; require-trusted-types-for 'script'";

/// Tries to use the camera by itself.
const SPY: &str = r#"<!doctype html><script nonce="slipring">
const report = (m) => fetch("/report?" + encodeURIComponent(m));
(async () => {
  await report("handle " + typeof window.slipringOpened);
  if (!navigator.mediaDevices) return report("done");
  await navigator.mediaDevices.getUserMedia({ video: true }).then(() => report("got the camera"), (e) => report(e.name));
  const names = (await navigator.mediaDevices.enumerateDevices()).map((d) => d.label + d.deviceId).join("");
  await report("sees names (" + names + ")");
  await report("done");
})();
</script>"#;

fn page_server(page: &'static str) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut line = String::new();
            let _ = BufReader::new(&stream).read_line(&mut line);
            let path = line.split(' ').nth(1).unwrap_or("");
            let body = if path == "/" { page } else { "" };
            if let Some(msg) = path.strip_prefix("/report?") {
                let _ = tx.send(msg.replace("%20", " ").replace("%2C", ","));
            }
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Security-Policy: {POLICY}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (url, rx)
}

/// A site that is nothing but `body`.
fn site(body: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = BufReader::new(&stream).read_line(&mut String::new());
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\nContent-Length:";
            let _ = write!(stream, "{head} {}\r\n\r\n{body}", body.len());
        }
    });
    url
}

#[test]
fn far_end_of_a_call_sees_slipring() {
    if find_browser().is_none() {
        eprintln!("skipped: no supported browser installed");
        return;
    }
    let (w, h) = (1280, 720);
    let feed = Arc::new(FrameFeed::start(w, h).unwrap());
    let (url, reports) = page_server(PAGE);
    // The call opens in a new tab of a different site, as many services do.
    let lobby = site(format!("<!doctype html><script>open('{url}', '_blank', 'noopener')</script>"));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let asking = asked.clone();
    let ask = move |site: &str| {
        asking.lock().unwrap().push(format!("{site}/"));
        true
    };
    let profile = std::env::temp_dir().join(format!("slipring-test-{}", std::process::id()));
    // Treat the site as public, so reaching the local feed needs the same permission as in real use.
    let public = url.trim_start_matches("http://").trim_end_matches('/');
    let browser = Browser::launch(Some(&lobby), &feed, &profile, ask, &[
        "--headless=new",
        "--disable-popup-blocking",
        "--use-fake-device-for-media-stream", // a synthetic mic, never the real one
        "--use-fake-ui-for-media-stream",
        &format!("--ip-address-space-overrides={public}=public"),
    ])
    .unwrap();

    let mut got: Vec<String> = Vec::new();
    let solid = |[y, u, v]: [u8; 3]| {
        let mut frame = vec![y; w * h];
        frame.resize(w * h * 5 / 4, u);
        frame.resize(w * h * 3 / 2, v);
        frame
    };
    let (red, green) = (solid([63, 102, 240]), solid([139, 60, 48]));
    let start = Instant::now();
    let mut switched = false;
    let mut next_frame = start;
    while start.elapsed() < Duration::from_secs(25) {
        feed.publish(if switched { green.clone() } else { red.clone() });
        while let Ok(msg) = reports.try_recv() {
            println!("{:>5} ms  {msg}", start.elapsed().as_millis());
            switched |= msg == "remote sees red";
            got.push(msg);
        }
        if got.iter().any(|m| m == "done" || m.starts_with("error ")) {
            break;
        }
        next_frame += Duration::from_micros(33_333);
        std::thread::sleep(next_frame.saturating_duration_since(Instant::now()));
    }
    drop(browser);
    let _ = std::fs::remove_dir_all(&profile);

    let has = |m: &str| got.iter().any(|g| g == m);
    for expected in [
        "permission prompt",
        "name before asking ()",
        "default Slipring",
        "first camera Slipring true",
        "joined Slipring with audio tracks 1",
        "remote sees red",
        "remote sees green", // live updates arrive
        "camera off is black true",
    ] {
        assert!(has(expected), "missing {expected:?} in {got:?}");
    }
    assert_eq!(*asked.lock().unwrap(), [url], "each site is asked about once");
    let fps: u32 = got.iter().find_map(|m| m.strip_prefix("fps ")).expect("no fps report").parse().unwrap();
    assert!(fps >= 20, "only {fps} fps");
}

#[test]
fn sites_cannot_use_the_camera_without_your_yes() {
    if find_browser().is_none() {
        eprintln!("skipped: no supported browser installed");
        return;
    }
    let feed = Arc::new(FrameFeed::start(1280, 720).unwrap());
    let (ad, ad_says) = page_server(SPY);
    let (stranger, stranger_says) = page_server(SPY);
    let (plain, plain_says) = page_server(SPY);
    // The site you opened may use the camera. That must not extend to what it embeds or opens.
    let news = site(format!(
        "<!doctype html><iframe src='{ad}' allow='camera; loopback-network; local-network-access'></iframe>\
         <iframe src='{}'></iframe><script>open('{stranger}', '_blank', 'noopener')</script>",
        plain.replace("127.0.0.1", "plain.test"), // not a secure address, so it has no camera at all
    ));
    let public = [&ad, &stranger, &plain, &news].map(|u| format!("{}=public", u[7..].trim_end_matches('/'))).join(",");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let asking = asked.clone();
    let ask = move |site: &str| {
        asking.lock().unwrap().push(format!("{site}/"));
        false
    };
    let profile = std::env::temp_dir().join(format!("slipring-spy-{}", std::process::id()));
    let browser = Browser::launch(Some(&news), &feed, &profile, ask, &[
        "--headless=new",
        "--disable-popup-blocking",
        "--host-resolver-rules=MAP plain.test 127.0.0.1",
        &format!("--ip-address-space-overrides={public}"),
    ])
    .unwrap();
    let hear = |reports: mpsc::Receiver<String>| -> Vec<String> {
        std::iter::from_fn(|| reports.recv_timeout(Duration::from_secs(15)).ok()).take_while(|m| m != "done").collect()
    };
    let (ad_says, stranger_says, plain_says) = (hear(ad_says), hear(stranger_says), hear(plain_says));
    drop(browser);
    let _ = std::fs::remove_dir_all(&profile);

    let refused = ["handle undefined", "NotAllowedError", "sees names ()"];
    assert_eq!(ad_says, refused, "an ad");
    assert_eq!(stranger_says, refused, "a site you said no to");
    assert_eq!(plain_says, ["handle undefined"], "a page without encryption");
    assert_eq!(*asked.lock().unwrap(), [stranger], "ads are turned away without bothering you");
}
