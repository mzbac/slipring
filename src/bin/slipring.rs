use slipring_core::align::{self, Aligner};
use slipring_core::browser::{self, Browser};
use slipring_core::capture::{CVPixelBufferRelease, CameraCapture};
use slipring_core::pool::OutputPool;
use slipring_core::effect::{Shot, Teleport};
use slipring_core::feed::FrameFeed;
use slipring_core::hud::{ask, create_stealth_hud};
use slipring_core::matting::Matting;
use slipring_core::metal::MetalCompositor;
use slipring_core::msg_send;
use slipring_core::objc::{cls, nsstring, sel, AutoreleasePool, Id};
use slipring_core::room::{sample, RoomCapture, Verdict, COLS, ROWS};
use slipring_core::sounds::Sounds;
use slipring_core::vision::{CVPixelBufferRef, Gesture, VisionEngine};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const SOCK_PATH: &str = "/tmp/slipring.sock";
const OUT_WIDTH: usize = 1280;
const OUT_HEIGHT: usize = 720;
static RUNNING: AtomicBool = AtomicBool::new(true);

extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

extern "C" fn on_sigint(_sig: i32) {
    RUNNING.store(false, Ordering::Release);
}

fn config_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let dir = PathBuf::from(home).join(".config").join("slipring");
    let _ = fs::create_dir_all(&dir);
    // Holds the browser you are signed in with, so it is closed to other accounts on this Mac.
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    dir
}

fn browser_profile() -> PathBuf {
    config_dir().join("browser")
}

unsafe fn pump_appkit(app: Id) {
    let distant_past: Id = msg_send![cls("NSDate"), sel("distantPast") => Id];
    let default_mode = nsstring("kCFRunLoopDefaultMode");
    loop {
        let ev: Id = msg_send![
            app,
            sel("nextEventMatchingMask:untilDate:inMode:dequeue:"),
            usize::MAX : usize,
            distant_past : Id,
            default_mode : Id,
            true : bool => Id
        ];
        if ev.is_null() { break; }
        let _: () = msg_send![app, sel("sendEvent:"), ev : Id => ()];
    }
}

unsafe fn set_hud(label: Id, text: &str) {
    let _: () = msg_send![label, sel("setStringValue:"), nsstring(text) : Id => ()];
}

/// Asks you whether a site may use the camera, as browsers do.
fn may_use_camera(site: &str) -> bool {
    println!("[slipring] {site} wants to use your camera. Answer the question on your screen.");
    let yes = ask(
        &format!("Let {site} use your Slipring camera?"),
        "Allow only sites you want to have a call on. Slipring remembers your answer until you quit it.",
        0.0,
    );
    println!("[slipring] {site} {}.", if yes { "can see your Slipring camera" } else { "cannot see your camera" });
    yes
}

enum Phase {
    /// Waiting for you to step out, to take the picture of the empty room.
    Capturing(RoomCapture),
    Active,
}

unsafe fn run_daemon(url: Option<&str>) -> Result<(), String> {
    signal(2, on_sigint);  // SIGINT
    signal(15, on_sigint); // SIGTERM

    let _ = fs::remove_file(SOCK_PATH);
    let listener = UnixListener::bind(SOCK_PATH).map_err(|_| "Failed to bind /tmp/slipring.sock")?;
    listener.set_nonblocking(true).ok();

    let app: Id = msg_send![cls("NSApplication"), sel("sharedApplication") => Id];
    // NSApplicationActivationPolicyAccessory = 1 (no Dock icon, no focus steal)
    let _: bool = msg_send![app, sel("setActivationPolicy:"), 1isize : isize => bool];

    let mut cam = CameraCapture::start()?;
    let (_panel, hud_label) = create_stealth_hud();
    let mut vision = VisionEngine::new();
    let matting = std::thread::spawn(Matting::load);
    let compositor = MetalCompositor::new(OUT_WIDTH, OUT_HEIGHT);
    let feed = FrameFeed::start(OUT_WIDTH, OUT_HEIGHT).map_err(|e| format!("could not start the video feed: {e}"))?;
    let feed = Arc::new(feed);
    let mut browser = Browser::launch(url, &feed, &browser_profile(), may_use_camera, &[])
        .map_err(|e| format!("could not open the browser: {e}"))?;
    let sounds = Sounds::start();

    println!("[slipring] Browser open. On any site there, your camera is \"Slipring\" (black until step 3).");
    println!("[slipring] Need to sign in? Google blocks it in this window: run `slipring quit`, then `slipring login`.");
    println!("[slipring] Settling the camera...");
    set_hud(hud_label, "⏳ SETTLING CAMERA");
    let settle_until = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < settle_until && RUNNING.load(Ordering::Acquire) {
        let _p = AutoreleasePool::new();
        if let Some(f) = cam.next_frame(Duration::from_millis(100)) {
            // Loads the models now rather than mid-call.
            vision.detect_gesture(f);
            for mask in [vision.person_matte(f), vision.rough_matte(f)].into_iter().flatten() {
                CVPixelBufferRelease(mask);
            }
            CVPixelBufferRelease(f);
        }
        pump_appkit(app);
    }
    cam.lock_optics();
    let mut matting = matting.join().unwrap_or_else(|_| Err("it crashed".into()))
        .map_err(|e| eprintln!("[slipring] Could not load the matting model, continuing without it: {e}"))
        .ok();

    println!("[slipring] 1. Step out of the picture.");
    println!("[slipring] 2. Wait for the beep.");
    println!("[slipring] 3. Step back in. The call will only see the empty room.");
    set_hud(hud_label, "👉 STEP OUT OF THE PICTURE");
    let mut phase = Phase::Capturing(RoomCapture::new(OUT_WIDTH, OUT_HEIGHT, Instant::now()));
    let mut has_room = false;
    let mut photo = OutputPool::new(OUT_WIDTH, OUT_HEIGHT);
    let mut hinted = Instant::now();
    let mut welcome_until = Instant::now();

    let mut teleport = Teleport::new(true); // Start invisible, like the original
    let mut frames = 0u32;
    let mut aligner: Option<Aligner> = None;

    while RUNNING.load(Ordering::Acquire) {
        let _pool = AutoreleasePool::new();
        if browser.has_exited() {
            println!("[slipring] Browser closed, stopping.");
            break;
        }

        // 1. Poll CLI Unix socket commands
        if let Ok((mut stream, _)) = listener.accept() {
            // Accepted sockets inherit O_NONBLOCK on macOS, which would race the client's write.
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
            let mut line = String::new();
            let _ = BufReader::new(&stream).read_line(&mut line);
            match line.trim() {
                "toggle" if !matches!(phase, Phase::Active) => {
                    let _ = writeln!(stream, "step out of the picture first, and wait for the beep");
                }
                "toggle" => {
                    let reply = match (teleport.toggle(), teleport.vanished()) {
                        (false, _) => "already on it",
                        (true, true) => "toggling -> vanished",
                        (true, false) => "toggling -> visible",
                    };
                    let _ = writeln!(stream, "{reply}");
                }
                "retake" => {
                    teleport.cut();
                    phase = Phase::Capturing(RoomCapture::new(OUT_WIDTH, OUT_HEIGHT, Instant::now()));
                    hinted = Instant::now();
                    set_hud(hud_label, "👉 STEP OUT OF THE PICTURE");
                    let _ = writeln!(stream, "step out of the picture, wait for the beep, then step back in");
                }
                "status" => {
                    let p_str = match phase {
                        Phase::Capturing(_) => "waiting for you to step out",
                        Phase::Active => if teleport.vanished() { "vanished" } else { "visible" },
                    };
                    let _ = writeln!(
                        stream,
                        "state={p_str} live={}%",
                        if teleport.vanished() { compositor.live_percent() } else { 100 }
                    );
                }
                "quit" => {
                    let _ = writeln!(stream, "stopping slipring");
                    RUNNING.store(false, Ordering::Release);
                    break;
                }
                _ => { let _ = writeln!(stream, "unknown command"); }
            }
        }

        // 2. Grab physical webcam frame
        let Some(live_buf) = cam.next_frame(Duration::from_millis(80)) else {
            pump_appkit(app);
            continue;
        };

        // 3. Run only the Vision models this phase needs; they are most of the frame time
        match &mut phase {
            Phase::Capturing(capture) => {
                // During a retake the call goes on as it was.
                if has_room {
                    if let Some(frame) = compositor.render(live_buf, None, &[], teleport.step().0) {
                        feed.publish(frame);
                    }
                }
                let now = Instant::now();
                let picture = sample::<4>(live_buf, OUT_WIDTH, OUT_HEIGHT);
                let verdict = match vision.person_present(live_buf) {
                    Some(person) if !picture.is_empty() => capture.update(person, &picture, now),
                    _ => Verdict::Wait,
                };
                let waiting = capture.waiting(now);
                // Not forever, in case a coat on the wall looks like a sleeve.
                let verdict = match verdict {
                    // Looks at the finished picture, as noise can pass for a sleeve.
                    Verdict::Ready(ref pixels)
                        if waiting < Duration::from_secs(30) && vision.sliver_at_edge(photo.filled(pixels)) =>
                    {
                        capture.update(true, &picture, now)
                    }
                    other => other,
                };
                match verdict {
                    Verdict::Ready(pixels) => {
                        compositor.set_room(&pixels, OUT_WIDTH, OUT_HEIGHT);
                        if let Some(matting) = &mut matting {
                            matting.set_room(&pixels, OUT_WIDTH, OUT_HEIGHT);
                        }
                        aligner = Some(Aligner::start(pixels, OUT_WIDTH, OUT_HEIGHT));
                        sounds.play_beep();
                        has_room = true;
                        phase = Phase::Active;
                        welcome_until = now + Duration::from_secs(5);
                        println!("[slipring] Got the empty room. Step back in.");
                        println!("[slipring] Hold two fingers to your forehead to appear, and again to vanish.");
                    }
                    Verdict::Person if has_room && waiting >= Duration::from_secs(30) => {
                        println!("[slipring] You did not step out. Keeping the old picture of the room.");
                        phase = Phase::Active;
                    }
                    Verdict::Wait => set_hud(hud_label, "✋ STAY OUT — WAIT FOR THE BEEP"),
                    Verdict::Person => {
                        set_hud(hud_label, "👉 STEP OUT OF THE PICTURE");
                        if waiting >= Duration::from_secs(8) && now - hinted >= Duration::from_secs(8) {
                            hinted = now;
                            println!("[slipring] I still see someone. Step out completely, arms and shoulders too.");
                        }
                    }
                    Verdict::Moving => {
                        set_hud(hud_label, "✋ STAY OUT — SOMETHING IS MOVING");
                        if now - hinted >= Duration::from_secs(8) {
                            hinted = now;
                            println!("[slipring] Something is moving or the light is changing. Waiting for the room to be still.");
                        }
                    }
                }
            }
            Phase::Active => {
                if let Some(pixels) = aligner.as_ref().and_then(Aligner::take) {
                    println!("[slipring] The camera moved. Adjusted the picture of the room.");
                    compositor.set_room(&pixels, OUT_WIDTH, OUT_HEIGHT);
                    if let Some(matting) = &mut matting {
                        matting.set_room(&pixels, OUT_WIDTH, OUT_HEIGHT);
                    }
                }
                let (mut shot, sound) = teleport.step();
                if sound {
                    sounds.play_teleport();
                }
                let (mask, foreground) = match shot {
                    Shot::Live => (None, Vec::new()),
                    _ => std::thread::scope(|s| {
                        // A pointer cannot cross threads, an address can. The frame outlives the scope.
                        let frame = live_buf as usize;
                        let foreground = matting.as_mut().map(|m| s.spawn(move || m.foreground(frame as CVPixelBufferRef)));
                        // Only the flash shows the outline itself, so elsewhere a rough one will do.
                        let mask = if shot.is_flash() { vision.person_matte(live_buf) } else { vision.rough_matte(live_buf) };
                        (mask, foreground.and_then(|f| f.join().ok()).unwrap_or_default())
                    }),
                };
                if shot.is_flash() && mask.is_none() {
                    shot = teleport.cut();
                }
                if let Some(frame) = compositor.render(live_buf, mask, &foreground, shot) {
                    feed.publish(frame);
                }
                // The flash starts on the next frame: this one already spent its time on the gesture.
                // While you are hidden, finding you takes up half of every frame's time, so the gesture
                // gets every other frame.
                frames = frames.wrapping_add(1);
                if !shot.is_flash() && teleport.ready() && (shot == Shot::Live || frames % 2 == 0) {
                    match vision.detect_gesture(live_buf) {
                        Some(Gesture::Started) => sounds.play_hum(),
                        Some(Gesture::Abandoned) => sounds.stop_hum(),
                        Some(Gesture::Fired) => {
                            sounds.stop_hum();
                            teleport.toggle();
                            println!("[slipring] Gesture seen: {}", if teleport.vanished() { "vanishing" } else { "appearing" });
                        }
                        None => {}
                    }
                }
                // Once a second, check that the camera has not moved. You must not count.
                let mask = if frames % 30 == 1 && !shot.is_flash() {
                    let mask = mask.or_else(|| vision.rough_matte(live_buf));
                    if let (Some(aligner), Some(mask)) = (&aligner, mask) {
                        aligner.look(sample::<4>(live_buf, align::W, align::H), sample::<1>(mask, COLS, ROWS));
                    }
                    mask
                } else {
                    mask
                };
                if let Some(mask) = mask {
                    CVPixelBufferRelease(mask);
                }

                let badge = match teleport.vanished() {
                    true if Instant::now() < welcome_until => "✅ GOT IT — STEP BACK IN".into(),
                    true => format!("● VANISHED — ROOM {}% LIVE", compositor.live_percent()),
                    false => "◯ ON CAMERA".into(),
                };
                set_hud(hud_label, &badge);
            }
        }

        CVPixelBufferRelease(live_buf);
        pump_appkit(app);
    }

    cam.stop();
    let _ = fs::remove_file(SOCK_PATH);
    Ok(())
}

fn send_ipc(cmd: &str) {
    match UnixStream::connect(SOCK_PATH) {
        Ok(mut s) => {
            let _ = writeln!(s, "{cmd}");
            let mut reply = String::new();
            let _ = BufReader::new(&s).read_line(&mut reply);
            print!("{reply}");
        }
        Err(_) => {
            eprintln!("slipring daemon is not running (start with `slipring run`).");
            std::process::exit(1);
        }
    }
}

fn main() {
    let mut args = std::env::args().skip(1).peekable();
    // `slipring <link>` is shorthand for `slipring run <link>`. Commands never contain a dot.
    let cmd = match args.peek() {
        Some(arg) if !arg.contains(['.', ':']) => args.next().unwrap(),
        _ => "run".into(),
    };
    let link = args.next().map(|l| if l.contains("://") { l } else { format!("https://{l}") });
    match cmd.as_str() {
        "run" => {
            if let Err(e) = unsafe { run_daemon(link.as_deref()) } {
                eprintln!("[slipring] fatal: {e}");
                let _ = fs::remove_file(SOCK_PATH);
                std::process::exit(1);
            }
        }
        "login" => {
            // A second launch would only open a tab in the running window, where Google refuses sign-in.
            if UnixStream::connect(SOCK_PATH).is_ok() {
                eprintln!("Slipring is running. Run `slipring quit` first, then `slipring login`.");
                std::process::exit(1);
            }
            println!("Sign in to the sites you use for calls, then quit this browser (Cmd-Q). It will remember them.");
            if let Err(e) = browser::sign_in(&browser_profile(), link.as_deref()) {
                eprintln!("[slipring] fatal: {e}");
                std::process::exit(1);
            }
        }
        "toggle" | "retake" | "status" | "quit" => send_ipc(&cmd),
        _ => {
            eprintln!(
                "Usage: slipring [command]\n\n  \
                 [link]      open any meeting link, or an empty tab, with Slipring as your camera\n  \
                 login       optional: sign in to meeting sites once, in Slipring's own browser\n  \
                 toggle      vanish or reappear (or hold two fingers to your forehead)\n  \
                 retake      take a new picture of the empty room: step out, wait for the beep, step back in\n  \
                 status      show the current state\n  \
                 quit        stop"
            );
            std::process::exit(2);
        }
    }
}
