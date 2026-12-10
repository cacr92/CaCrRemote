//! Port of the Kitty image protocol half of `terminal_renderer.cpp`.

use std::io::Write;

use flate2::write::ZlibEncoder;
use flate2::Compression;

use crate::render::{base64, crop, fit, sample, validate_frame, DecodedFrame};
use crate::Viewport;

const COMPRESSED_LIMIT: usize = 1_900_000;
const CHUNK: usize = 4096;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KittyAck {
    pub image_id: u32,
    pub ok: bool,
}

pub fn kitty_shared_upload(
    name: &[u8],
    width: i32,
    height: i32,
    alternate_buffer: bool,
    query: bool,
) -> Result<Vec<u8>, &'static str> {
    if name.is_empty()
        || name.len() > 128
        || !(1..=1920).contains(&width)
        || !(1..=1080).contains(&height)
    {
        return Err("invalid shared image");
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"\x1b_Ga=");
    out.extend_from_slice(if query { b"q" } else { b"t" });
    out.extend_from_slice(b",t=s,f=24,q=0,i=");
    let image_id = if query {
        33
    } else if alternate_buffer {
        32
    } else {
        31
    };
    out.extend_from_slice(image_id.to_string().as_bytes());
    out.extend_from_slice(b",s=");
    out.extend_from_slice(width.to_string().as_bytes());
    out.extend_from_slice(b",v=");
    out.extend_from_slice(height.to_string().as_bytes());
    out.extend_from_slice(b",S=");
    out.extend_from_slice((width * height * 3).to_string().as_bytes());
    out.push(b';');
    out.extend_from_slice(&base64(name));
    out.extend_from_slice(b"\x1b\\");
    Ok(out)
}

pub fn kitty_present(v: &Viewport, alternate_buffer: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"\x1b[");
    out.extend_from_slice((v.row_offset + 1).to_string().as_bytes());
    out.extend_from_slice(b";1H\x1b_Ga=p,i=");
    out.extend_from_slice(if alternate_buffer { b"32" } else { b"31" });
    out.extend_from_slice(b",p=1,C=1,q=2,c=");
    out.extend_from_slice(v.columns.to_string().as_bytes());
    out.extend_from_slice(b",r=");
    out.extend_from_slice(v.rows.to_string().as_bytes());
    out.extend_from_slice(b"\x1b\\\x1b_Ga=d,d=I,i=");
    out.extend_from_slice(if alternate_buffer { b"31" } else { b"32" });
    out.extend_from_slice(b",q=2\x1b\\");
    out
}

pub fn parse_kitty_ack(s: &[u8]) -> Option<KittyAck> {
    if s.len() > 1024 || s.len() < 10 || !s.starts_with(b"\x1b_G") || !s.ends_with(b"\x1b\\") {
        return None;
    }
    let separator = s.iter().position(|&b| b == b';')?;
    if separator < 3 {
        return None;
    }
    let mut image_id = 0u32;
    let mut pos = 3;
    while pos < separator {
        let end = s[pos..separator]
            .iter()
            .position(|&b| b == b',')
            .map_or(separator, |index| pos + index);
        if s.get(pos..pos + 2) == Some(b"i=") {
            if image_id != 0 {
                return None;
            }
            let digits = &s[pos + 2..end];
            if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
                return None;
            }
            let mut value = 0u32;
            for digit in digits {
                value = value
                    .checked_mul(10)?
                    .checked_add(u32::from(digit - b'0'))?;
            }
            if value == 0 {
                return None;
            }
            image_id = value;
        } else if s.get(pos..pos + 2) == Some(b"p=") && &s[pos..end] != b"p=0" {
            return None; // Only upload/query acknowledgements are relevant here.
        }
        pos = end + 1;
    }
    if image_id == 0 {
        return None;
    }
    Some(KittyAck {
        image_id,
        ok: &s[separator + 1..s.len() - 2] == b"OK",
    })
}

pub fn kitty(
    frame: &DecodedFrame,
    requested: &Viewport,
    alternate_buffer: bool,
) -> Result<Vec<u8>, &'static str> {
    let mut v = *requested;
    v.pixel_mode = true;
    validate_frame(frame, &v)?;
    // Use reported terminal pixel dimensions; otherwise a conservative 10x20
    // cell.
    let mut w = (if v.pixel_width > 0 {
        v.pixel_width
    } else {
        v.columns * 10
    })
    .clamp(2, 1920);
    let mut h = (if v.pixel_height > 0 {
        v.pixel_height
    } else {
        v.rows * 20
    })
    .clamp(2, 1080);
    let source = crop(frame.width, frame.height, &v);
    let b64 = loop {
        let r = fit(
            source.width,
            source.height,
            w,
            h,
            f64::from(v.columns) * v.cell_aspect * f64::from(h)
                / (f64::from(v.rows) * f64::from(w)),
        );
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        for y in 0..r.height {
            for x in 0..r.width {
                let x0 = f64::from(source.x)
                    + f64::from(x) * f64::from(source.width) / f64::from(r.width);
                let y0 = f64::from(source.y)
                    + f64::from(y) * f64::from(source.height) / f64::from(r.height);
                let c = sample(
                    frame,
                    x0,
                    y0,
                    x0 + f64::from(source.width) / f64::from(r.width),
                    y0 + f64::from(source.height) / f64::from(r.height),
                );
                let i = ((y + r.y) * w + x + r.x) as usize * 3;
                rgb[i] = (c >> 16) as u8;
                rgb[i + 1] = (c >> 8) as u8;
                rgb[i + 2] = c as u8;
            }
        }
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder
            .write_all(&rgb)
            .map_err(|_| "pixel compression failed")?;
        let compressed = encoder.finish().map_err(|_| "pixel compression failed")?;
        let encoded = base64(&compressed);
        // Reserve space for protocol chunk headers; keep the existing 2 MiB cap.
        if encoded.len() < COMPRESSED_LIMIT {
            break encoded;
        }
        w = (w * 3 / 4).max(2);
        h = (h * 3 / 4).max(2);
    };
    let image_id = if alternate_buffer { "32" } else { "31" };
    let mut out = Vec::with_capacity(b64.len() + (b64.len() / CHUNK + 1) * 12 + 256);
    let mut offset = 0;
    while offset < b64.len() {
        out.extend_from_slice(b"\x1b_G");
        if offset == 0 {
            out.extend_from_slice(b"a=t,t=d,f=24,o=z,q=2,i=");
            out.extend_from_slice(image_id.as_bytes());
            out.extend_from_slice(b",s=");
            out.extend_from_slice(w.to_string().as_bytes());
            out.extend_from_slice(b",v=");
            out.extend_from_slice(h.to_string().as_bytes());
            out.push(b',');
        }
        out.extend_from_slice(if offset + CHUNK < b64.len() {
            b"m=1;"
        } else {
            b"m=0;"
        });
        let end = (offset + CHUNK).min(b64.len());
        out.extend_from_slice(&b64[offset..end]);
        out.extend_from_slice(b"\x1b\\");
        offset = end;
    }
    // Re-transmitting a visible image ID can remove its placement as soon as
    // upload starts. Keep the old image throughout chunking/short writes, then
    // place the fully uploaded image before freeing the previous one.
    out.extend_from_slice(&kitty_present(&v, alternate_buffer));
    Ok(out)
}

pub fn kitty_reply(s: &[u8]) -> bool {
    s.windows(12).any(|window| window == b"\x1b_Gi=31;OK\x1b\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> DecodedFrame {
        let (width, height) = (16u32, 16u32);
        DecodedFrame {
            width,
            height,
            nv12: (0..width as usize * height as usize * 3 / 2)
                .map(|i| i as u8)
                .collect(),
        }
    }

    #[test]
    fn builds_shared_upload_and_present_commands() {
        let upload = kitty_shared_upload(b"name", 10, 20, false, false).unwrap();
        assert!(upload.starts_with(b"\x1b_Ga=t,t=s,f=24,q=0,i=31,s=10,v=20,S=600;"));
        assert!(upload.ends_with(b"\x1b\\"));
        let query = kitty_shared_upload(b"n", 1, 1, true, true).unwrap();
        assert!(query.windows(3).any(|window| window == b"i=3"));
        assert_eq!(
            kitty_shared_upload(b"", 10, 20, false, false).unwrap_err(),
            "invalid shared image"
        );
        let present = kitty_present(&Viewport::default(), false);
        assert!(present.starts_with(b"\x1b[1;1H\x1b_Ga=p,i=31"));
        assert!(present.ends_with(b",q=2\x1b\\"));
    }

    #[test]
    fn parses_acknowledgements() {
        let ack = parse_kitty_ack(b"\x1b_Gi=31;OK\x1b\\").unwrap();
        assert_eq!(
            ack,
            KittyAck {
                image_id: 31,
                ok: true
            }
        );
        assert!(parse_kitty_ack(b"\x1b_Gi=31;ENOENT\x1b\\").is_some_and(|ack| !ack.ok));
        assert!(parse_kitty_ack(b"\x1b_Gi=31,i=32;OK\x1b\\").is_none());
        assert!(parse_kitty_ack(b"\x1b_Gp=1,i=31;OK\x1b\\").is_none());
        assert!(parse_kitty_ack(b"\x1b_Gi=0;OK\x1b\\").is_none());
        assert!(parse_kitty_ack(b"\x1b_Gi=x;OK\x1b\\").is_none());
        assert!(parse_kitty_ack(b"\x1b_Gi=31;OK").is_none());
    }

    #[test]
    fn encodes_an_image_and_its_chunks() {
        let out = kitty(
            &frame(),
            &Viewport {
                columns: 4,
                rows: 2,
                pixel_width: 40,
                pixel_height: 40,
                ..Viewport::default()
            },
            false,
        )
        .unwrap();
        assert!(out.starts_with(b"\x1b_Ga=t,t=d,f=24,o=z,q=2,i=31,s=40,v=40,"));
        assert!(out.windows(3).any(|window| window == b"m=0"));
        assert!(out.ends_with(b",q=2\x1b\\"));
    }

    #[test]
    fn matches_system_zlib_output() {
        // compress2(data, Z_BEST_SPEED) on this platform, from Python zlib.
        let data = b"CaCrRemote terminal image buffer 0123456789";
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(data).unwrap();
        let encoded = base64(&encoder.finish().unwrap());
        assert_eq!(
            encoded,
            b"eAFzTnQuCkrNzS9JVShJLcrNzEvMUcjMTUxPVUgqTUtLLVIwMDQyNjE1M7ewBABT1g4s"
        );
    }

    #[test]
    fn detects_replies() {
        assert!(kitty_reply(b"x\x1b_Gi=31;OK\x1b\\y"));
        assert!(!kitty_reply(b"\x1b_Gi=32;OK\x1b\\"));
    }
}
