//! Saves console text as a PNG. It is drawn in memory; no window is ever opened.

use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::SIZE;
use windows_sys::Win32::Graphics::Gdi::*;

use crate::win::wide;

const MARGIN: i32 = 20;
const LINE: i32 = 24;

pub fn save(text: &str, path: &Path) -> Result<(), String> {
    let (w, h, rgb) = draw(text)?;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, png(w, h, &rgb)).map_err(|e| e.to_string())
}

/// Returns width, height and RGB rows.
fn draw(text: &str) -> Result<(u32, u32, Vec<u8>), String> {
    let lines: Vec<Vec<u16>> = text
        .lines()
        .map(|l| {
            let mut v = wide(l);
            v.pop(); // GDI takes a length, not a terminator
            v
        })
        .collect();
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        if dc.is_null() {
            return Err("CreateCompatibleDC".into());
        }
        let face = wide("Consolas");
        let font = CreateFontW(
            -18,
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY as u32,
            FIXED_PITCH as u32,
            face.as_ptr(),
        );
        let old_font = SelectObject(dc, font);
        let mut w = 400;
        for l in &lines {
            let mut s = SIZE { cx: 0, cy: 0 };
            GetTextExtentPoint32W(dc, l.as_ptr(), l.len() as i32, &mut s);
            w = w.max(s.cx);
        }
        let (w, h) = (w + 2 * MARGIN, lines.len() as i32 * LINE + 2 * MARGIN);

        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = w;
        info.bmiHeader.biHeight = -h; // top row first
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut bits = null_mut();
        let bmp = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let result = if bmp.is_null() || bits.is_null() {
            Err("CreateDIBSection".to_string())
        } else {
            let old_bmp = SelectObject(dc, bmp);
            let n = (w * h * 4) as usize;
            for px in std::slice::from_raw_parts_mut(bits as *mut u8, n).chunks_exact_mut(4) {
                px.copy_from_slice(&[12, 12, 12, 0]);
            }
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00CC_CCCC);
            for (i, l) in lines.iter().enumerate() {
                TextOutW(dc, MARGIN, MARGIN + i as i32 * LINE, l.as_ptr(), l.len() as i32);
            }
            GdiFlush();
            let rgb = std::slice::from_raw_parts(bits as *const u8, n)
                .chunks_exact(4)
                .flat_map(|p| [p[2], p[1], p[0]])
                .collect();
            SelectObject(dc, old_bmp);
            DeleteObject(bmp);
            Ok((w as u32, h as u32, rgb))
        };
        SelectObject(dc, old_font);
        DeleteObject(font);
        DeleteDC(dc);
        result
    }
}

fn crc(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |mut c, &b| {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
        c
    })
}

/// PNG with uncompressed image data, so no image library is needed.
fn png(w: u32, h: u32, rgb: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(rgb.len() + h as usize);
    for row in rgb.chunks_exact(w as usize * 3) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let last = raw.len().div_ceil(65_535).max(1) - 1;
    for (i, c) in raw.chunks(65_535).enumerate() {
        z.push((i == last) as u8);
        z.extend_from_slice(&(c.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
        z.extend_from_slice(c);
    }
    let (a, b) = raw.iter().fold((1u32, 0u32), |(a, b), &x| {
        let a = (a + x as u32) % 65_521;
        (a, (b + a) % 65_521)
    });
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut head = Vec::new();
    head.extend_from_slice(&w.to_be_bytes());
    head.extend_from_slice(&h.to_be_bytes());
    head.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [(b"IHDR", &head), (b"IDAT", &z), (b"IEND", &Vec::new())] {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let body: Vec<u8> = kind.iter().chain(data.iter()).copied().collect();
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc(&body).to_be_bytes());
    }
    out
}
