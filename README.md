# Slipring for Mac

**Teleport out of your video calls.** Hold two fingers to your forehead and you vanish in a flash,
leaving a live picture of your empty room. Do it again to come back.

A Rust command line program with no other crates and no accounts. It runs on your own Mac.

This is a separate Mac program inspired by [AhsanAyaz/slipring](https://github.com/AhsanAyaz/slipring),
which is for Linux. See [Licence and credits](#licence-and-credits).

## What you need
- A Mac with macOS 13 or later. It has only been tested on one, with Apple silicon.
- Google Chrome, Microsoft Edge or Brave. Only Chrome has been tested.
- [Rust](https://rustup.rs) 1.87 or later.

## Install
In a copy of this folder:

    cargo install --path .

## Use
    slipring https://your-meeting-link

1. A browser opens with a camera called **Slipring**. Join your call there.
2. Step out of the picture and wait for the beep. Slipring takes a picture of the empty room.
3. Step back in. **You start invisible.** Hold two fingers to your forehead to appear, and again to vanish.

| Command | |
|---|---|
| `slipring [link]` | Open a meeting link, or an empty tab |
| `slipring login` | Sign in to meeting sites once, in Slipring's own browser |
| `slipring toggle` | Vanish or appear without the gesture |
| `slipring retake` | Take a new picture of the empty room |
| `slipring status` | Show the current state |
| `slipring quit` | Stop |

## Before you rely on it
- **Vanishing does not mute you.** Use the call's own mute button.
- **It can go wrong and show you.** It is a fun effect, not protection. If you must not be seen, turn
  the camera off.
- Things you hold or touch, other people, and anything new at the left, right or bottom edge are
  hidden with you. The rest of the room stays live.
- The camera only exists in the browser that Slipring opens, not in apps such as Zoom's.
- Calls embedded in another website cannot use it.

## Privacy
- All video is processed on your Mac. Slipring sends it nowhere except to the sites you allow.
- The site in the link you open may use the camera. Slipring asks you about any other site, once each
  time you run it. Ads and other sites embedded in a page are refused.
- Room pictures and video are never saved to disk.
- Slipring's browser keeps its own sign-ins and history in `~/.config/slipring`. Delete that folder to
  remove them.
- Sites you allow can see that the camera is called "Slipring".

## Licence and credits
Copyright (C) 2026 the Slipring for Mac authors. Free software under the
[GNU General Public License](LICENSE), version 3 or later (`GPL-3.0-or-later`). It comes with no warranty.

You can also use Anchen Li’s independently reusable original code and documentation under
[MITNC-1.0](LICENSE-MITNC). This option excludes third-party material and the bundled model.
The complete program remains available under GPL-3.0-or-later.

- [Slipring](https://github.com/AhsanAyaz/slipring), Copyright (C) 2026 Muhammad Ahsan Ayaz,
  `GPL-3.0-or-later`: the idea, the gesture and the teleport effect. This version was written for macOS
  in Rust in December 2026 and works differently inside.
- [Background Matting V2](https://github.com/PeterL1n/BackgroundMattingV2), Copyright (c) 2020 University
  of Washington, [MIT](models/bgmv2-LICENSE.txt): the model in `models/`, cut down and converted by
  `scripts/convert_model.py`.
