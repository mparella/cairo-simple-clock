//! SimpleClock: a minimal macOS-style clock for Cairo-Dock.
//!
//! It is a Cairo-Dock "third-party" applet: the dock's D-Bus plug-in starts
//! `./SimpleClock <id> <bus path> <conf file> <data dir> <prog name> <dock pid>`
//! from the applet's folder. Once a minute we render the time as a small SVG
//! (in the font chosen in the settings, at its own weight and size) and hand
//! it to the dock with
//! `SetIcon`. The full date goes in the hover label.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;
use std::{env, fs, process, thread};

use chrono::{Local, Timelike};
use zbus::blocking::{Connection, Proxy, proxy::Builder};
use zbus::proxy::CacheProperties;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

const DOCK_BUS_NAME: &str = "org.cairodock.CairoDock";
const APPLET_IFACE: &str = "org.cairodock.CairoDock.applet";

#[derive(Clone, Debug)]
struct Config {
    format: String,
    label_format: String,
    font: Font,
    /// RGBA, 0..1 each.
    color: [f64; 4],
}

impl Default for Config {
    fn default() -> Self {
        Config {
            format: "%a %b %-d %-I:%M %p".into(),
            label_format: "%A, %B %-d, %Y".into(),
            font: Font::parse("Inter 10"),
            color: [0.94, 0.94, 0.94, 1.0],
        }
    }
}

/// A font as Cairo-Dock's font selector writes it: a Pango font description
/// such as "Inter Medium Italic 10" (families, then style words, then size).
#[derive(Clone, Debug, PartialEq)]
struct Font {
    family: String,
    weight: u32,
    italic: bool,
    stretch: Option<&'static str>,
    /// Text size in pixels.
    px: f64,
}

impl Font {
    const DEFAULT_PT: f64 = 10.0;

    fn parse(desc: &str) -> Font {
        let mut words: Vec<&str> = desc.split_whitespace().collect();
        let mut px = Self::DEFAULT_PT * 96.0 / 72.0;
        if let Some(last) = words.last() {
            let (num, is_px) = match last.strip_suffix("px") {
                Some(n) => (n, true),
                None => (*last, false),
            };
            if let Ok(v) = num.parse::<f64>() {
                if v > 0.0 {
                    px = if is_px { v } else { v * 96.0 / 72.0 };
                }
                words.pop();
            }
        }
        let (mut weight, mut italic, mut stretch) = (400, false, None);
        // Style words come after the family; peel them off from the end, but
        // always leave at least one word as the family.
        while words.len() > 1 {
            let w = words[words.len() - 1].to_ascii_lowercase();
            let w = w.replace(['-', '_'], "");
            match w.as_str() {
                "thin" | "hairline" => weight = 100,
                "ultralight" | "extralight" => weight = 200,
                "light" => weight = 300,
                "semilight" | "demilight" => weight = 350,
                "book" => weight = 380,
                "regular" | "normal" | "roman" => weight = 400,
                "medium" => weight = 500,
                "semibold" | "demibold" => weight = 600,
                "bold" => weight = 700,
                "ultrabold" | "extrabold" => weight = 800,
                "heavy" | "black" => weight = 900,
                "ultrablack" | "extrablack" | "ultraheavy" | "extraheavy" => weight = 1000,
                "italic" | "oblique" => italic = true,
                "ultracondensed" => stretch = Some("ultra-condensed"),
                "extracondensed" => stretch = Some("extra-condensed"),
                "condensed" => stretch = Some("condensed"),
                "semicondensed" => stretch = Some("semi-condensed"),
                "semiexpanded" => stretch = Some("semi-expanded"),
                "expanded" => stretch = Some("expanded"),
                "extraexpanded" => stretch = Some("extra-expanded"),
                "ultraexpanded" => stretch = Some("ultra-expanded"),
                "smallcaps" | "notrotated" => {}
                _ => break,
            }
            words.pop();
        }
        let family = words.join(" ").trim_end_matches(',').trim().to_string();
        Font {
            family: if family.is_empty() { "Sans".into() } else { family },
            weight: weight.min(1000),
            italic,
            stretch,
            px,
        }
    }
}

/// Read the `[Configuration]` group of the applet's GKeyFile-style conf file.
fn load_config(path: &Path) -> Config {
    let mut cfg = Config::default();
    let Ok(text) = fs::read_to_string(path) else {
        return cfg;
    };
    let mut in_group = false;
    for line in text.lines() {
        let line = line.trim_end();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            in_group = line == "[Configuration]";
            continue;
        }
        if !in_group {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "format" if !value.is_empty() => cfg.format = value.into(),
            "label format" => cfg.label_format = value.into(),
            "font" if !value.is_empty() => cfg.font = Font::parse(value),
            "text color" => {
                let parts: Vec<f64> = value
                    .split(';')
                    .filter(|p| !p.is_empty())
                    .filter_map(|p| p.trim().parse().ok())
                    .collect();
                if parts.len() >= 3 {
                    cfg.color[..3].copy_from_slice(&parts[..3]);
                    cfg.color[3] = parts.get(3).copied().unwrap_or(1.0);
                }
            }
            _ => {}
        }
    }
    cfg
}

/// Format the current time; an invalid format string falls back to the default.
fn format_now(fmt: &str, fallback: &str) -> String {
    let now = Local::now();
    let mut out = String::new();
    if write!(out, "{}", now.format(fmt)).is_ok() {
        return out;
    }
    out.clear();
    let _ = write!(out, "{}", now.format(fallback));
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn render_svg(text: &str, cfg: &Config, width: i32, height: i32) -> String {
    let (w, h) = (width.max(1) as f64, height.max(1) as f64);
    // The font's own size, but never taller than the icon.
    let mut font_px = cfg.font.px.min(h * 0.9);
    // librsvg clips text that overflows the canvas, and we can't measure the
    // text here, so shrink it if a rough estimate (0.56 em a character, about
    // right for Inter and most UI sans fonts) would not fit.
    let estimate = text.chars().count() as f64 * font_px * 0.56;
    if estimate > w * 0.96 {
        font_px *= w * 0.96 / estimate;
    }
    let [r, g, b, a] = cfg.color.map(|c| c.clamp(0.0, 1.0));
    format!(
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">"#,
            r#"<text x="{cx}" y="{cy}" dy="0.35em" text-anchor="middle" "#,
            r#"font-family="{family}" font-weight="{weight}" font-style="{style}" "#,
            r#"font-stretch="{stretch}" font-size="{size:.2}" "#,
            r#"fill="rgb({r},{g},{b})" fill-opacity="{a:.3}">{text}</text></svg>"#
        ),
        w = w,
        h = h,
        cx = w / 2.0,
        cy = h / 2.0,
        family = xml_escape(&cfg.font.family),
        weight = cfg.font.weight,
        style = if cfg.font.italic { "italic" } else { "normal" },
        stretch = cfg.font.stretch.unwrap_or("normal"),
        size = font_px,
        r = (r * 255.0).round() as u8,
        g = (g * 255.0).round() as u8,
        b = (b * 255.0).round() as u8,
        a = a,
        text = xml_escape(text),
    )
}

enum Event {
    Reload,
    Stop,
}

fn applet_proxy(conn: &Connection, path: &OwnedObjectPath) -> zbus::Result<Proxy<'static>> {
    Builder::new(conn)
        .destination(DOCK_BUS_NAME)?
        .path(path.clone())?
        .interface(APPLET_IFACE)?
        .cache_properties(CacheProperties::No)
        .build()
}

fn get_int(proxy: &Proxy, prop: &str) -> Option<i32> {
    let v: OwnedValue = proxy.call("Get", &(prop,)).ok()?;
    i32::try_from(v).ok()
}

struct Clock {
    proxy: Proxy<'static>,
    cfg: Config,
    conf_path: PathBuf,
    out_dir: PathBuf,
    id: String,
    flip: bool,
    last_text: String,
    last_label: String,
}

impl Clock {
    fn draw(&mut self, force: bool) -> zbus::Result<()> {
        let defaults = Config::default();
        let text = format_now(&self.cfg.format, &defaults.format);
        if force || text != self.last_text {
            let w = get_int(&self.proxy, "width").filter(|v| *v > 0).unwrap_or(180);
            let h = get_int(&self.proxy, "height").filter(|v| *v > 0).unwrap_or(60);
            let svg = render_svg(&text, &self.cfg, w, h);

            // Alternate between two files so the dock never sees a half-written
            // one and can't serve a stale cached image for an unchanged path.
            self.flip = !self.flip;
            let name = format!("simple-clock-{}-{}.svg", self.id, u8::from(self.flip));
            let path = self.out_dir.join(&name);
            let tmp = self.out_dir.join(format!(".{name}.tmp"));
            if fs::write(&tmp, svg).and_then(|_| fs::rename(&tmp, &path)).is_err() {
                eprintln!("SimpleClock: could not write {}", path.display());
                return Ok(());
            }
            self.proxy.call_method("SetIcon", &(path.to_string_lossy().as_ref(),))?;
            self.last_text = text;
        }

        if !self.cfg.label_format.is_empty() {
            let label = format_now(&self.cfg.label_format, &defaults.label_format);
            if force || label != self.last_label {
                self.proxy.call_method("SetLabel", &(label.as_str(),))?;
                self.last_label = label;
            }
        }
        Ok(())
    }
}

/// Cap sleep so suspend/resume, NTP jumps, or timezone changes are picked up
/// quickly without doing any D-Bus or SVG work when the formatted text is unchanged.
const MAX_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Returns true if a strftime format string displays seconds (or subseconds).
fn has_seconds(fmt: &str) -> bool {
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            continue;
        }
        for next in chars.by_ref() {
            match next {
                '%' => break,
                '-' | '_' | '0' | '.' | '3' | '6' | '9' | '#' | ':' => continue,
                'S' | 'T' | 'r' | 'X' | 'c' | 's' | 'f' | '+' => return true,
                _ => break,
            }
        }
    }
    false
}

fn until_next_tick(cfg: &Config) -> Duration {
    let now = Local::now();
    let nanos = Duration::from_nanos(now.nanosecond().min(999_999_999) as u64);
    if has_seconds(&cfg.format) || has_seconds(&cfg.label_format) {
        return Duration::from_secs(1).saturating_sub(nanos) + Duration::from_millis(50);
    }
    let into_minute = Duration::from_secs(now.second() as u64) + nanos;
    let until_minute =
        Duration::from_secs(60).saturating_sub(into_minute) + Duration::from_millis(50);
    until_minute.min(MAX_POLL_INTERVAL)
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    if args.len() < 4 {
        eprintln!("SimpleClock is started by Cairo-Dock, not by hand.");
        eprintln!("usage: SimpleClock <id> <bus path> <conf file> [data dir] [prog name] [dock pid]");
        process::exit(2);
    }
    let id = args[1].clone();
    let bus_path = OwnedObjectPath::try_from(args[2].clone())?;
    let conf_path = PathBuf::from(&args[3]);
    let dock_pid = args.get(6).and_then(|p| p.parse::<u32>().ok());

    let out_dir = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(env::temp_dir);

    let conn = Connection::session()?;
    let proxy = applet_proxy(&conn, &bus_path)?;

    let (tx, rx) = mpsc::channel();
    {
        let conn = conn.clone();
        let bus_path = bus_path.clone();
        thread::spawn(move || {
            let Ok(proxy) = applet_proxy(&conn, &bus_path) else {
                let _ = tx.send(Event::Stop);
                return;
            };
            let Ok(signals) = proxy.receive_all_signals() else {
                let _ = tx.send(Event::Stop);
                return;
            };
            for msg in signals {
                let header = msg.header();
                let event = match header.member().map(|m| m.as_str()) {
                    Some("on_stop_module") => Event::Stop,
                    Some("on_reload_module") => Event::Reload,
                    _ => continue,
                };
                if tx.send(event).is_err() {
                    break;
                }
            }
            let _ = tx.send(Event::Stop);
        });
    }

    let mut clock = Clock {
        proxy,
        cfg: load_config(&conf_path),
        conf_path,
        out_dir,
        id,
        flip: false,
        last_text: String::new(),
        last_label: String::new(),
    };
    clock.draw(true)?;

    loop {
        let force = match rx.recv_timeout(until_next_tick(&clock.cfg)) {
            Ok(Event::Reload) => {
                clock.cfg = load_config(&clock.conf_path);
                clock.last_text.clear();
                clock.last_label.clear();
                true
            }
            Ok(Event::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => false,
        };
        // If the dock died without telling us, don't linger.
        if let Some(pid) = dock_pid {
            if !Path::new(&format!("/proc/{pid}")).exists() {
                break;
            }
        }
        if let Err(e) = clock.draw(force) {
            eprintln!("SimpleClock: dock call failed ({e}), exiting");
            break;
        }
    }

    for flip in 0..2 {
        let _ = fs::remove_file(clock.out_dir.join(format!("simple-clock-{}-{flip}.svg", clock.id)));
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("SimpleClock: {e}");
        process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_config() {
        let dir = env::temp_dir().join(format!("simple-clock-test-{}", process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("SimpleClock.conf");
        fs::write(
            &p,
            "[Icon]\nname=x\nformat=wrong group\n[Configuration]\n#c+ color\ntext color=1;0;0.5;0.8;\nformat=%H:%M\nfont = Inter Variable Semi-Bold Italic 12\n",
        )
        .unwrap();
        let c = load_config(&p);
        assert_eq!(c.format, "%H:%M");
        assert_eq!(c.font.family, "Inter Variable");
        assert_eq!(c.font.weight, 600);
        assert!(c.font.italic);
        assert_eq!(c.font.px, 16.0);
        assert_eq!(c.color, [1.0, 0.0, 0.5, 0.8]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parses_fonts() {
        let f = Font::parse("Inter 10");
        assert_eq!((f.family.as_str(), f.weight, f.italic), ("Inter", 400, false));
        let f = Font::parse("DejaVu Sans Condensed Bold 9");
        assert_eq!(f.family, "DejaVu Sans");
        assert_eq!((f.weight, f.stretch), (700, Some("condensed")));
        assert_eq!(Font::parse("Sans, Serif Light 15px").family, "Sans, Serif");
        assert_eq!(Font::parse("Sans, Serif Light 15px").px, 15.0);
        // A family that is itself a style word is kept.
        assert_eq!(Font::parse("Medium").family, "Medium");
        assert_eq!(Font::parse("").family, "Sans");
    }

    #[test]
    fn default_format_is_macos_like() {
        let d = Config::default();
        assert_eq!(d.format, "%a %b %-d %-I:%M %p");
    }

    #[test]
    fn bad_format_falls_back() {
        let s = format_now("%Q%", "%H:%M");
        assert_eq!(s.len(), 5);
    }

    #[test]
    fn svg_escapes_and_fits() {
        let cfg = Config { font: Font::parse("A&B 10"), ..Config::default() };
        let svg = render_svg("Tue <7:04> PM", &cfg, 100, 30);
        assert!(svg.contains("A&amp;B") && svg.contains("&lt;7:04&gt;"));
    }

    #[test]
    fn detects_second_specifiers() {
        assert!(!has_seconds("%a %b %-d %-I:%M %p"));
        assert!(!has_seconds("%%S"));
        assert!(has_seconds("%H:%M:%S"));
        assert!(has_seconds("%-I:%M:%-S %p"));
        assert!(has_seconds("%T"));
        assert!(has_seconds("%.3f"));
    }
}
