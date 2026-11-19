//! Ambient mode: screen capture via the ScreenCast portal + PipeWire, and dominant color.
use image::RgbImage;

/// Max width of the kept image (preview + computation): sample instead of copying everything.
const MAX_W: u32 = 320;

/// One frame of the screen the user picked in the desktop dialog.
/// The choice is remembered with a restore token: the dialog only appears once.
#[cfg(target_os = "linux")]
pub fn capture() -> Result<RgbImage, String> {
    use ashpd::desktop::PersistMode;
    use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
    let token_path = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::home_dir().map(|h| h.join(".local/state")))
        .ok_or("home directory not found")?
        .join("lights/screencast-token");
    let res = zruntime::block_on(async {
        let proxy = Screencast::new().await?;
        let session = proxy.create_session(Default::default()).await?;
        let token = std::fs::read_to_string(&token_path).ok();
        let opts = SelectSourcesOptions::default()
            .set_cursor_mode(CursorMode::HIDDEN)
            .set_sources(SourceType::MONITOR)
            .set_multiple(false)
            .set_restore_token(token.as_deref())
            .set_persist_mode(PersistMode::ExplicitlyRevoked);
        proxy.select_sources(&session, opts).await?;
        let streams = proxy
            .start(&session, None, Default::default())
            .await?
            .response()?;
        // The token changes on every use.
        if let Some(t) = streams.restore_token() {
            if let Some(dir) = token_path.parent() {
                std::fs::create_dir_all(dir).ok();
            }
            std::fs::write(&token_path, t).ok();
        }
        let frame = match streams.streams().first() {
            Some(st) => {
                let fd = proxy
                    .open_pipe_wire_remote(&session, Default::default())
                    .await?;
                grab(st.pipe_wire_node_id(), fd)
            }
            None => Err("no screen selected".into()),
        };
        session.close().await.ok();
        Ok::<_, ashpd::Error>(frame)
    });
    res.map_err(|e| format!("portal: {e}"))?
}

#[cfg(not(target_os = "linux"))]
pub fn capture() -> Result<RgbImage, String> {
    Err("screen capture not supported on this system".into())
}

/// Reads a single frame from the PipeWire stream (3 s max).
#[cfg(target_os = "linux")]
fn grab(node: u32, fd: std::os::fd::OwnedFd) -> Result<RgbImage, String> {
    use pipewire as pw;
    use pw::spa::param::video::{VideoFormat, VideoInfoRaw};
    use pw::spa::pod::{Pod, Value, object, property, serialize::PodSerializer};
    use pw::spa::utils::{Direction, Fraction, Rectangle, SpaTypes};
    use std::{cell::RefCell, rc::Rc};
    let err = |e: pw::Error| format!("PipeWire: {e}");

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(err)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(err)?;
    let core = context.connect_fd_rc(fd, None).map_err(err)?;
    let props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Video",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Screen",
    };
    let stream = pw::stream::StreamRc::new(core, "lights-ambient", props).map_err(err)?;

    let out: Rc<RefCell<Option<RgbImage>>> = Rc::default();
    let (ml_err, ml_done, done) = (mainloop.clone(), mainloop.clone(), out.clone());
    let _listener = stream
        .add_local_listener_with_user_data(VideoInfoRaw::default())
        .state_changed(move |_, _, _, new| {
            if matches!(new, pw::stream::StreamState::Error(_)) {
                ml_err.quit();
            }
        })
        .param_changed(|_, info, id, param| {
            if let Some(p) = param
                && id == pw::spa::param::ParamType::Format.as_raw()
            {
                info.parse(p).ok();
            }
        })
        .process(move |stream, info| {
            let Some(mut buf) = stream.dequeue_buffer() else {
                return;
            };
            let Some(d) = buf.datas_mut().first_mut() else {
                return;
            };
            let (size, stride, offset) = (
                d.chunk().size(),
                d.chunk().stride(),
                d.chunk().offset() as usize,
            );
            // Buffer without a frame (e.g. cursor-only update).
            if size == 0 {
                return;
            }
            let bgr = matches!(info.format(), VideoFormat::BGRx | VideoFormat::BGRA);
            let Rectangle { width, height } = info.size();
            let stride = if stride > 0 {
                stride as usize
            } else {
                width as usize * 4
            };
            if let Some(img) = d
                .data()
                .and_then(|b| sample(b.get(offset..)?, width, height, stride, bgr))
            {
                *done.borrow_mut() = Some(img);
                ml_done.quit();
            }
        })
        .register()
        .map_err(err)?;

    // 4 bytes/pixel formats only; size and framerate: the screen's.
    let fmt = object!(
        SpaTypes::ObjectParamFormat,
        pw::spa::param::ParamType::EnumFormat,
        property!(
            pw::spa::param::format::FormatProperties::MediaType,
            Id,
            pw::spa::param::format::MediaType::Video
        ),
        property!(
            pw::spa::param::format::FormatProperties::MediaSubtype,
            Id,
            pw::spa::param::format::MediaSubtype::Raw
        ),
        property!(
            pw::spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA
        ),
        property!(
            pw::spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            Rectangle {
                width: 1920,
                height: 1080
            },
            Rectangle {
                width: 1,
                height: 1
            },
            Rectangle {
                width: 16384,
                height: 16384
            }
        ),
        property!(
            pw::spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction { num: 30, denom: 1 },
            Fraction { num: 0, denom: 1 },
            Fraction {
                num: 1000,
                denom: 1
            }
        ),
    );
    let bytes = PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(fmt))
        .map_err(|e| format!("PipeWire: {e:?}"))?
        .0
        .into_inner();
    let mut params = [Pod::from_bytes(&bytes).ok_or("PipeWire: invalid format")?];
    stream
        .connect(
            Direction::Input,
            Some(node),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(err)?;

    let ml_timeout = mainloop.clone();
    let timer = mainloop.loop_().add_timer(move |_| ml_timeout.quit());
    timer.update_timer(Some(std::time::Duration::from_secs(3)), None);
    mainloop.run();
    out.take()
        .ok_or_else(|| "no frame received from PipeWire".into())
}

/// Shrinks a 4 bytes/pixel image (BGRx, RGBx…) to at most `MAX_W` wide by taking one pixel every `step`.
fn sample(px: &[u8], w: u32, h: u32, stride: usize, bgr: bool) -> Option<RgbImage> {
    if w == 0 || h == 0 {
        return None;
    }
    let step = w.div_ceil(MAX_W);
    let (r, b) = if bgr { (2, 0) } else { (0, 2) };
    let mut img = RgbImage::new(w.div_ceil(step), h.div_ceil(step));
    for (x, y, p) in img.enumerate_pixels_mut() {
        let i = (y * step) as usize * stride + (x * step) as usize * 4;
        let q = px.get(i..i + 3)?;
        *p = image::Rgb([q[r], q[1], q[b]]);
    }
    Some(img)
}

/// Hue slices of the histogram used by `top_colors`.
const BINS: usize = 12;

/// Up to `n` most used hues, most used first, with their share in %. Never empty.
/// Pixels weigh by their saturation (greys don't count); each hue is the weighted average
/// of its pixels, saturation boosted, value maxed out (brightness is set by the slider).
pub fn top_colors(img: &RgbImage, n: usize) -> Vec<([u8; 3], u8)> {
    let mut bins = [([0u64; 3], 0u64); BINS];
    for p in img.pixels() {
        let w = (p.0.iter().max().unwrap() - p.0.iter().min().unwrap()) as u64;
        if w == 0 {
            continue;
        }
        // Shifted by half a slice so that red (hue 0) is not split in two.
        let h = (rgb_to_hue_sat(p.0).0 as usize + 65536 / BINS / 2) % 65536;
        let (sum, total) = &mut bins[h * BINS / 65536];
        for i in 0..3 {
            sum[i] += p[i] as u64 * w;
        }
        *total += w;
    }
    let total: u64 = bins.iter().map(|b| b.1).sum();
    if total == 0 {
        return vec![([255, 255, 255], 100)];
    }
    bins.sort_by_key(|b| std::cmp::Reverse(b.1));
    bins.iter()
        .take_while(|b| b.1 > 0)
        .take(n.max(1))
        .map(|(sum, w)| (boost(sum.map(|c| (c / w) as u8)), (w * 100 / total) as u8))
        .collect()
}

/// Saturation doubled, value maxed out.
fn boost(c: [u8; 3]) -> [u8; 3] {
    let (h, s) = rgb_to_hue_sat(c);
    // Nearly neutral: hue is meaningless, stay white.
    if s < 20 {
        return [255, 255, 255];
    }
    hue_sat_to_rgb(h, s.saturating_mul(2).min(254))
}

/// RGB -> (hue 0..=65535, saturation 0..=254).
fn rgb_to_hue_sat([r, g, b]: [u8; 3]) -> (u16, u8) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let d = max - r.min(g).min(b);
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    let s = if max == 0.0 { 0.0 } else { d / max };
    ((h / 6.0 * 65535.0).round() as u16, (s * 254.0).round() as u8)
}

fn hue_sat_to_rgb(hue: u16, sat: u8) -> [u8; 3] {
    let h = hue as f32 / 65535.0 * 6.0;
    let s = sat as f32 / 254.0;
    let f = |n: f32| {
        let k = (n + h).rem_euclid(6.0);
        1.0 - s * k.min(4.0 - k).clamp(0.0, 1.0)
    };
    [f(5.0), f(3.0), f(1.0)].map(|c| (c * 255.0).round() as u8)
}

/// Max per-channel difference (in % of 255) below which a new color is not sent to the bulbs.
const CLOSE_PCT: u32 = 5;

/// True if every channel of `b` is within `CLOSE_PCT` % of `a`'s.
pub fn is_close(a: [u8; 3], b: [u8; 3]) -> bool {
    a.iter()
        .zip(b)
        .all(|(x, y)| x.abs_diff(y) as u32 * 100 <= CLOSE_PCT * 255)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ambient_color(img: &RgbImage) -> [u8; 3] {
        top_colors(img, 1)[0].0
    }

    #[test]
    fn color() {
        let red = RgbImage::from_pixel(4, 4, image::Rgb([200, 0, 0]));
        assert_eq!(ambient_color(&red), [255, 0, 0]);
        // 3/4 red, 1/4 blue: red first, then blue; asking for more colors than present.
        let mut mix = RgbImage::from_pixel(4, 4, image::Rgb([255, 0, 0]));
        for y in 0..4 {
            mix.put_pixel(0, y, image::Rgb([0, 0, 255]));
        }
        assert_eq!(top_colors(&mix, 5), vec![([255, 0, 0], 75), ([0, 0, 255], 25)]);
        // Reds on both sides of hue 0 fall in the same slice.
        let mut reds = RgbImage::from_pixel(2, 1, image::Rgb([255, 0, 8]));
        reds.put_pixel(1, 0, image::Rgb([255, 8, 0]));
        assert_eq!(top_colors(&reds, 5).len(), 1);
        let grey = RgbImage::from_pixel(4, 4, image::Rgb([90, 95, 92]));
        assert_eq!(ambient_color(&grey), [255, 255, 255]);
        let black = RgbImage::from_pixel(2, 2, image::Rgb([0, 0, 0]));
        assert_eq!(top_colors(&black, 3), vec![([255, 255, 255], 100)]);
        // Slightly orange -> clear orange.
        let [r, g, b] = ambient_color(&RgbImage::from_pixel(2, 2, image::Rgb([180, 140, 110])));
        assert!(r == 255 && g > b && b < 120, "{r} {g} {b}");
        // Dark grey background + one red pixel: grey no longer dilutes the color.
        let mut dark = RgbImage::from_pixel(4, 4, image::Rgb([50, 50, 50]));
        dark.put_pixel(0, 0, image::Rgb([200, 0, 0]));
        assert_eq!(ambient_color(&dark), [255, 0, 0]);
        // Slightly bluish grey (real case 51,53,56) -> bluish, not white.
        let [r, _, b] = ambient_color(&RgbImage::from_pixel(2, 2, image::Rgb([57, 62, 66])));
        assert!(b == 255 && r < 255, "{r} {b}");
    }

    #[test]
    fn color_conversion() {
        assert_eq!(rgb_to_hue_sat([255, 0, 0]), (0, 254));
        assert_eq!(rgb_to_hue_sat([0, 255, 0]), (21845, 254));
        assert_eq!(rgb_to_hue_sat([255, 255, 255]).1, 0);
        for rgb in [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255], [255, 128, 0]] {
            let (h, s) = rgb_to_hue_sat(rgb);
            let back = hue_sat_to_rgb(h, s);
            assert!(rgb.iter().zip(back).all(|(a, b)| a.abs_diff(b) <= 1), "{rgb:?} -> {back:?}");
        }
    }

    #[test]
    fn close() {
        assert!(is_close([255, 0, 0], [255, 0, 0]));
        assert!(is_close([255, 0, 0], [245, 10, 5])); // differences <= 12 (5 %)
        assert!(!is_close([255, 0, 0], [255, 30, 0]));
        assert!(!is_close([255, 0, 0], [0, 0, 255]));
    }

    #[test]
    fn sampling() {
        // 2x2 BGRx with 4 bytes of padding per row (stride 12).
        let px = [
            255, 0, 0, 0, 0, 255, 0, 0, 9, 9, 9, 9, 0, 0, 255, 0, 1, 2, 3, 0, 9, 9, 9, 9,
        ];
        let img = sample(&px, 2, 2, 12, true).unwrap();
        assert_eq!(img.as_raw(), &[0, 0, 255, 0, 255, 0, 255, 0, 0, 3, 2, 1]);
        // Large screen: shrunk to MAX_W wide, keeping the aspect ratio.
        let big = vec![0u8; 2560 * 4 * 1440];
        let img = sample(&big, 2560, 1440, 2560 * 4, false).unwrap();
        assert_eq!((img.width(), img.height()), (320, 180));
        // Buffer too short -> None, no panic.
        assert!(sample(&px[..8], 2, 2, 12, true).is_none());
    }
}
