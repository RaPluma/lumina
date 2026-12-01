//! App icon: a Fluent-style gradient tile that reads as "light ↔ dark".
//!
//! Everything is drawn procedurally with a small signed-distance renderer and
//! 4x supersampling: a lavender→violet diagonal gradient, a deep navy night
//! field in the lower right, and a pale crescent sweeping across it. No image
//! assets or decoders are involved, and every size (16 / 32 / 48 / 96 px) is
//! rendered from the same geometry so it stays crisp.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, SendMessageW, HICON, ICONINFO, ICON_BIG, ICON_SMALL, WM_SETICON,
};

type Rgb = (f32, f32, f32);

const CORNER: f32 = 0.255;

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    (
        a.0 + (b.0 - a.0) * t,
        a.1 + (b.1 - a.1) * t,
        a.2 + (b.2 - a.2) * t,
    )
}


fn inside_rect(x: f32, x0: f32, x1: f32, y: f32, y0: f32, y1: f32, r: f32) -> bool {
    if x < x0 || x > x1 || y < y0 || y > y1 {
        return false;
    }
    let cx = (x0 + r).max((x1 - r).min(x));
    let cy = (y0 + r).max((y1 - r).min(y));
    let (dx, dy) = (x - cx, y - cy);
    dx * dx + dy * dy <= r * r
}


/// Colour of the icon at normalised coordinates, or `None` outside the tile.
fn shade(x: f32, y: f32) -> Option<Rgb> {
    // Palette from the boombox artwork: muted gray-purple shell, almost-black
    // navy interior, dusty rose accent.
    let body = mix((0.49, 0.46, 0.53), (0.36, 0.33, 0.43), ((y - 0.15) / 0.68).clamp(0.0, 1.0));
    let ring: Rgb = (0.61, 0.59, 0.67); // pale lavender highlight ring
    let glass = mix(
        (0.00, 0.01, 0.27),
        (0.10, 0.12, 0.37),
        ((y - 0.225) / 0.365).clamp(0.0, 1.0),
    );
    let rose: Rgb = (0.62, 0.38, 0.48); // dusty mauve, from the cassette deck

    let bezel = inside_rect(x, 0.095, 0.905, y, 0.150, 0.665, 0.065);
    let frame = inside_rect(x, 0.140, 0.860, y, 0.195, 0.620, 0.048);
    let screen = inside_rect(x, 0.170, 0.830, y, 0.225, 0.590, 0.030);
    let neck = inside_rect(x, 0.435, 0.565, y, 0.665, 0.760, 0.02);
    let base = inside_rect(x, 0.265, 0.735, y, 0.760, 0.825, 0.032);

    if screen {
        // Small rose crescent: the light/dark mark, kept subtle.
        let (cx, cy) = (x - 0.440, y - 0.412);
        let inner_r = (cx * cx + cy * cy).sqrt();
        let (bx, by) = (x - 0.535, y - 0.345);
        let bite_r = (bx * bx + by * by).sqrt();
        if inner_r <= 0.132 && bite_r > 0.114 {
            return Some(rose);
        }
        return Some(glass);
    }
    if frame {
        return Some(ring);
    }
    if bezel || neck || base {
        return Some(body);
    }
    None
}
/// Straight RGBA bytes at the requested size.
pub fn render_rgba(size: u32) -> Vec<u8> {
    render_with(size, shade)
}

/// Padlock glyph used by the Explorer "用 Lumina 查看占用" verb. The body is
/// mauve, the shackle cream and the keyhole near-black navy, so the same icon
/// stays readable on light and dark context menus.
fn shade_lock(x: f32, y: f32) -> Option<Rgb> {
    // Keyhole first: it sits inside the body.
    let (kx, ky) = (0.5f32, 0.612f32);
    let keyhole_d = ((x - kx).powi(2) + (y - ky).powi(2)).sqrt();
    if keyhole_d <= 0.072 || (x >= 0.462 && x <= 0.538 && y >= 0.600 && y <= 0.716) {
        return Some((0.07, 0.08, 0.17));
    }
    let body = inside_rect(x, 0.180, 0.820, y, 0.440, 0.870, 0.098);
    if body {
        let t = ((y - 0.440) / 0.430).clamp(0.0, 1.0);
        return Some(mix((0.69, 0.45, 0.56), (0.50, 0.30, 0.41), t));
    }
    // Half-ring shackle above the body.
    let (cx, cy) = (0.5f32, 0.440f32);
    let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
    if y <= cy && (0.170..=0.258).contains(&d) {
        let t = ((y - 0.182) / 0.258).clamp(0.0, 1.0);
        return Some(mix((0.94, 0.89, 0.81), (0.78, 0.70, 0.64), t));
    }
    None
}

/// Render the locksmith padlock as straight RGBA.
pub fn render_locksmith_rgba(size: u32) -> Vec<u8> {
    render_with(size, shade_lock)
}

fn render_with(size: u32, shade: fn(f32, f32) -> Option<Rgb>) -> Vec<u8> {
    const SS: u32 = 4;
    let samples = (SS * SS) as f32;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for py in 0..size {
        for px in 0..size {
            let (mut r, mut g, mut b, mut covered) = (0.0f32, 0.0f32, 0.0f32, 0u32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (px * SS + sx) as f32 / (size * SS) as f32;
                    let y = (py * SS + sy) as f32 / (size * SS) as f32;
                    if let Some(c) = shade(x, y) {
                        r += c.0;
                        g += c.1;
                        b += c.2;
                        covered += 1;
                    }
                }
            }
            if covered == 0 {
                continue;
            }
            let n = covered as f32;
            let i = ((py * size + px) * 4) as usize;
            out[i] = (r / n * 255.0).round().clamp(0.0, 255.0) as u8;
            out[i + 1] = (g / n * 255.0).round().clamp(0.0, 255.0) as u8;
            out[i + 2] = (b / n * 255.0).round().clamp(0.0, 255.0) as u8;
            out[i + 3] = ((covered as f32 / samples) * 255.0).round() as u8;
        }
    }
    out
}

/// One uncompressed 32 bpp BMP image as stored inside an .ico file.
fn ico_image(size: u32) -> Vec<u8> {
    let rgba = render_locksmith_rgba(size);
    let side = size as usize;
    let mut out = Vec::with_capacity(40 + side * side * 4 + side * (((side + 31) / 32) * 4));
    for value in [40u32, size, size * 2] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bit count
    out.extend_from_slice(&0u32.to_le_bytes()); // compression
    out.extend_from_slice(&0u32.to_le_bytes()); // image size
    for _ in 0..4 {
        out.extend_from_slice(&0u32.to_le_bytes()); // ppm / colours
    }
    // XOR bitmap: bottom-up rows of straight BGRA.
    for y in (0..side).rev() {
        for x in 0..side {
            let index = (y * side + x) * 4;
            out.push(rgba[index + 2]);
            out.push(rgba[index + 1]);
            out.push(rgba[index]);
            out.push(rgba[index + 3]);
        }
    }
    // AND mask: all zero, alpha does the work.
    let mask_row = ((side + 31) / 32) * 4;
    out.extend(std::iter::repeat_n(0u8, mask_row * side));
    out
}

/// Write the multi-size padlock .ico next to the executable and return its path.
/// Regenerated on every startup so icon tweaks ship without a build step.
pub fn write_locksmith_ico(directory: &Path) -> Option<PathBuf> {
    let sizes = [16u32, 20, 24, 32, 48];
    let images: Vec<Vec<u8>> = sizes.iter().map(|size| ico_image(*size)).collect();
    let mut data = Vec::new();
    data.extend_from_slice(&0u16.to_le_bytes()); // reserved
    data.extend_from_slice(&1u16.to_le_bytes()); // icon
    data.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len();
    for (image, size) in images.iter().zip(sizes) {
        data.push(if size >= 256 { 0 } else { size as u8 });
        data.push(if size >= 256 { 0 } else { size as u8 });
        data.push(0); // palette
        data.push(0); // reserved
        data.extend_from_slice(&1u16.to_le_bytes()); // planes
        data.extend_from_slice(&32u16.to_le_bytes()); // bits
        data.extend_from_slice(&(image.len() as u32).to_le_bytes());
        data.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += image.len();
    }
    for image in &images {
        data.extend_from_slice(image);
    }
    let path = directory.join("lumina-locksmith.ico");
    std::fs::write(&path, data).ok()?;
    Some(path)
}

/// Premultiplied BGRA for a Direct2D bitmap.
pub fn render_premul_bgra(size: u32) -> Vec<u8> {
    let rgba = render_rgba(size);
    let mut out = vec![0u8; rgba.len()];
    for (i, px) in rgba.chunks_exact(4).enumerate() {
        let a = px[3] as f32 / 255.0;
        let o = i * 4;
        out[o] = (px[2] as f32 * a).round() as u8;
        out[o + 1] = (px[1] as f32 * a).round() as u8;
        out[o + 2] = (px[0] as f32 * a).round() as u8;
        out[o + 3] = px[3];
    }
    out
}

/// Build an HICON from the rendered pixels.
fn make_hicon(size: u32) -> Option<HICON> {
    unsafe {
        let rgba = render_rgba(size);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits_ptr, None, 0).ok()?;
        if color.is_invalid() || bits_ptr.is_null() {
            return None;
        }
        let bits = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, rgba.len());
        for (dst, src) in bits.chunks_exact_mut(4).zip(rgba.chunks_exact(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, None);
        let icon_info = ICONINFO {
            fIcon: windows::Win32::Foundation::BOOL::from(true),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        CreateIconIndirect(&icon_info).ok()
    }
}

/// Set the window/taskbar icon.
pub fn apply_to_window(hwnd: HWND) {
    unsafe {
        for (size, which) in [(32u32, ICON_SMALL), (48, ICON_BIG)] {
            if let Some(icon) = make_hicon(size) {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(which as usize)),
                    Some(LPARAM(icon.0 as isize)),
                );
            }
        }
    }
}
