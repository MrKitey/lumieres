//! WiZ bulbs: JSON over UDP, port 38899.
use serde_json::{Value, json};
use std::io;
use std::net::UdpSocket;
use std::time::{Duration, Instant};

const PORT: u16 = 38899;

pub struct State {
    pub ip: String,
    pub on: bool,
    pub rgb: [u8; 3],
    pub dimming: u8,
    pub extra: Extra,
}

#[derive(Clone, Copy, PartialEq, Default)]
pub enum Mode {
    #[default]
    Color,
    White,
    Scene,
}

pub const MODES: [(Mode, &str); 3] = [(Mode::Color, "Color"), (Mode::White, "White"), (Mode::Scene, "Scene")];

/// WiZ-specific settings; all values are kept so switching modes doesn't lose them.
#[derive(Clone, Copy, PartialEq)]
pub struct Extra {
    pub mode: Mode,
    pub c: u8, // cool white 0..=255, added to RGB
    pub w: u8, // warm white 0..=255
    pub temp: u16,
    pub scene: u16,
    pub speed: u8,
}

impl Default for Extra {
    fn default() -> Self {
        Extra { mode: Mode::Color, c: 0, w: 0, temp: 2700, scene: 1, speed: 100 }
    }
}

pub const TEMP: std::ops::RangeInclusive<u16> = 2200..=6500;
pub const SPEED: std::ops::RangeInclusive<u8> = 20..=200;

pub const SCENES: [(u16, &str); 32] = [
    (1, "Ocean"), (2, "Romance"), (3, "Sunset"), (4, "Party"), (5, "Fireplace"), (6, "Cozy"),
    (7, "Forest"), (8, "Pastel colors"), (9, "Wake up"), (10, "Bedtime"), (11, "Warm white"), (12, "Daylight"),
    (13, "Cool white"), (14, "Night light"), (15, "Focus"), (16, "Relax"), (17, "True colors"),
    (18, "TV time"), (19, "Plant growth"), (20, "Spring"), (21, "Summer"), (22, "Fall"), (23, "Deep dive"), (24, "Jungle"),
    (25, "Mojito"), (26, "Club"), (27, "Christmas"), (28, "Halloween"), (29, "Candlelight"), (30, "Golden white"),
    (31, "Pulse"), (32, "Steampunk"),
];

/// Broadcasts a getPilot and collects replies for 2 s.
// shortcut: a single 255.255.255.255 broadcast, Windows only sends it on the default interface; loop over interfaces if there are several networks.
pub fn discover() -> io::Result<Vec<State>> {
    let sock = UdpSocket::bind("0.0.0.0:0")?;
    sock.set_broadcast(true)?;
    sock.send_to(br#"{"method":"getPilot","params":{}}"#, ("255.255.255.255", PORT))?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut found: Vec<State> = Vec::new();
    let mut buf = [0u8; 2048];
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        sock.set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
        let Ok((n, from)) = sock.recv_from(&mut buf) else { break };
        if let Some(s) = parse(&buf[..n], from.ip().to_string()) {
            if !found.iter().any(|f| f.ip == s.ip) {
                found.push(s);
            }
        }
    }
    Ok(found)
}

fn parse(bytes: &[u8], ip: String) -> Option<State> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    let r = v.get("result")?;
    let ch = |k: &str| r[k].as_u64().unwrap_or(255).min(255) as u8;
    let d = Extra::default();
    let scene = r["sceneId"].as_u64().unwrap_or(0) as u16;
    let temp = r["temp"].as_u64().map(|t| (t as u16).clamp(*TEMP.start(), *TEMP.end()));
    let extra = Extra {
        mode: if scene > 0 { Mode::Scene } else if temp.is_some() { Mode::White } else { Mode::Color },
        c: r["c"].as_u64().unwrap_or(0).min(255) as u8,
        w: r["w"].as_u64().unwrap_or(0).min(255) as u8,
        temp: temp.unwrap_or(d.temp),
        scene: if scene > 0 { scene } else { d.scene },
        speed: r["speed"].as_u64().map_or(d.speed, |v| (v.min(255) as u8).clamp(*SPEED.start(), *SPEED.end())),
    };
    Some(State {
        extra,
        ip,
        on: r["state"].as_bool()?,
        rgb: [ch("r"), ch("g"), ch("b")],
        dimming: r["dimming"].as_u64().unwrap_or(100).clamp(10, 100) as u8,
    })
}

pub fn set(ip: &str, on: bool, rgb: [u8; 3], dimming: u8, x: &Extra) -> io::Result<()> {
    let mut params = json!({"state": on});
    if on {
        params["dimming"] = json!(dimming.clamp(10, 100));
        match x.mode {
            Mode::Color => {
                for (k, v) in [("r", rgb[0]), ("g", rgb[1]), ("b", rgb[2]), ("c", x.c), ("w", x.w)] {
                    params[k] = json!(v);
                }
            }
            Mode::White => params["temp"] = json!(x.temp),
            Mode::Scene => {
                params["sceneId"] = json!(x.scene);
                params["speed"] = json!(x.speed);
            }
        }
    }
    let msg = json!({"method": "setPilot", "params": params}).to_string();
    let sock = UdpSocket::bind("0.0.0.0:0")?;
    sock.set_read_timeout(Some(Duration::from_millis(500)))?;
    sock.send_to(msg.as_bytes(), (ip, PORT))?;
    let mut buf = [0u8; 1024];
    // No reply: don't block (UDP); only an explicit error from the bulb is reported.
    let Ok(n) = sock.recv(&mut buf) else { return Ok(()) };
    match error_message(&buf[..n]) {
        Some(e) => Err(io::Error::other(e)),
        None => Ok(()),
    }
}

fn error_message(bytes: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    v["error"]["message"].as_str().map(|m| format!("{m} (local communication disabled in the WiZ app?)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_get_pilot() {
        let s = parse(
            br#"{"method":"getPilot","env":"pro","result":{"mac":"a","state":true,"r":255,"g":10,"b":0,"dimming":40}}"#,
            "1.2.3.4".into(),
        )
        .unwrap();
        assert!(s.on);
        assert_eq!(s.rgb, [255, 10, 0]);
        assert_eq!(s.dimming, 40);
        assert!(s.extra.mode == Mode::Color);
        let s = parse(br#"{"result":{"state":true,"sceneId":4,"speed":150}}"#, "x".into()).unwrap();
        assert!(s.extra.mode == Mode::Scene && s.extra.scene == 4 && s.extra.speed == 150);
        let s = parse(br#"{"result":{"state":true,"sceneId":0,"temp":4000}}"#, "x".into()).unwrap();
        assert!(s.extra.mode == Mode::White && s.extra.temp == 4000);
        assert!(parse(br#"{"method":"setPilot","result":{"success":true}}"#, "x".into()).is_none());
        assert!(error_message(br#"{"method":"setPilot","error":{"code":-32602,"message":"Invalid params"}}"#).is_some());
        assert!(error_message(br#"{"method":"setPilot","result":{"success":true}}"#).is_none());
    }
}
