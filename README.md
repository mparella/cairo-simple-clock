# cairo-simple-clock

A minimal, macOS-style clock for [Cairo-Dock](https://github.com/Cairo-Dock).

![Simple Clock in a Cairo-Dock top panel](docs/screenshot.png)

Cairo-Dock's built-in clock always draws its digital text at the heaviest
font weight and stretches it to fill the icon. Simple Clock just shows the
time, the way the macOS menu bar does: `Tue Dec 8 7:40 PM`, in the font,
weight and size you pick. Hover it to see the full date.

It is a Cairo-Dock *third-party applet*: a small Rust binary that the dock's
D-Bus plug-in starts. Once a minute it renders the time as an SVG and hands
it to the dock. It needs no extra libraries at runtime.

## Requirements

- Cairo-Dock 3.x with the D-Bus plug-in (part of `cairo-dock-plug-ins`)
- A recent stable Rust toolchain to build it

## Install

```bash
cargo build --release
dest=~/.config/cairo-dock/third-party/SimpleClock
mkdir -p "$dest"
cp applet/auto-load.conf applet/SimpleClock.conf applet/icon "$dest"/
cp target/release/SimpleClock "$dest"/
```

Restart Cairo-Dock (it only looks for new third-party applets when it starts),
then open **Configure → Add-ons** and enable **Simple Clock**.

To update, quit Cairo-Dock, copy the files again and start it again.

## Settings

Right-click the clock and choose **Configure this applet**.

| Setting | Default | Notes |
| --- | --- | --- |
| Time format | `%a %b %-d %-I:%M %p` | [strftime](https://docs.rs/chrono/latest/chrono/format/strftime/index.html) format. `%a %-I:%M %p` gives `Tue 7:40 PM`; `%H:%M` gives 24-hour time. |
| Hover label format | `%A, %B %-d, %Y` | Shown when you hover the clock. Leave empty for none. |
| Font | `Inter 10` | Its weight, style and size are used as-is. Text that would not fit is shrunk. |
| Text color | light gray | |

The applet's **Icon** settings control how much room it takes in the dock.
The default icon size is 210×60, which the dock scales to its own height.

## How it works

The dock starts `./SimpleClock <id> <bus path> <conf file> <data dir> <prog name> <dock pid>`
from the applet's folder. The applet talks to `org.cairodock.CairoDock` on the
session bus, calls `SetIcon` with an SVG it writes to `$XDG_RUNTIME_DIR`, and
calls `SetLabel` with the date. It rereads its settings on `on_reload_module`
and exits on `on_stop_module`, or when the dock process goes away.

## License

MIT
