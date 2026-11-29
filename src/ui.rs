//! Tiny hand-drawn widget kit: everything is Direct2D primitives plus
//! DirectWrite text, so the app never looks like a stack of stock controls.

use windows::core::{HSTRING, Interface};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Brush, ID2D1DeviceContext, ID2D1RenderTarget, ID2D1SolidColorBrush, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, IDWriteTextLayout, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING,
};

use crate::render::Renderer;

pub fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

pub fn rr(left: f32, top: f32, right: f32, bottom: f32, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left,
            top,
            right,
            bottom,
        },
        radiusX: radius,
        radiusY: radius,
    }
}

pub struct Formats {
    pub title: IDWriteTextFormat,
    /// Flyout section heading: smaller than `title` but still semi-bold.
    pub heading: IDWriteTextFormat,
    pub body: IDWriteTextFormat,
    pub caption: IDWriteTextFormat,
    pub value: IDWriteTextFormat,
    pub glyph: IDWriteTextFormat,
    /// Segoe Fluent Icons: the only family guaranteed to carry the shell
    /// glyphs (refresh / settings) that CJK UI fonts lack.
    pub icon: IDWriteTextFormat,
    /// Same size as `body` but centred, for buttons and segmented controls.
    pub center: IDWriteTextFormat,
}

pub struct Brushes {
    pub text: ID2D1SolidColorBrush,
    /// Scratch brush whose colour is rewritten every frame, so animations can
    /// blend/tint without allocating a brush per draw call.
    pub scratch: ID2D1SolidColorBrush,
    /// Base colours kept for blending.
    pub accent_rgba: D2D1_COLOR_F,
    pub track_rgba: D2D1_COLOR_F,
    pub overlay_rgba: D2D1_COLOR_F,
    /// Opaque-ish panel fill for the flyout, which sits over arbitrary desktop
    /// content and therefore cannot rely on Mica alone.
    pub surface: ID2D1SolidColorBrush,
    pub text2: ID2D1SolidColorBrush,
    pub card: ID2D1SolidColorBrush,
    pub card_hover: ID2D1SolidColorBrush,
    pub accent: ID2D1SolidColorBrush,
    pub track: ID2D1SolidColorBrush,
    pub knob: ID2D1SolidColorBrush,
    pub stroke: ID2D1SolidColorBrush,
}

// ------------------------------------------------------- system accent -----

/// Accent palette as stored by Windows: light3, light2, light1, base, dark1,
/// dark2, dark3, complement. Index 2/4 are what WinUI uses for the dark/light
/// variants of the user's accent.
fn accent_palette() -> [(u8, u8, u8); 8] {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_BINARY};
    const KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\Accent";
    const VALUE: &str = "AccentPalette";

    let key: Vec<u16> = KEY.encode_utf16().chain(std::iter::once(0)).collect();
    let name: Vec<u16> = VALUE.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buffer = [0u8; 32];
    let mut size = buffer.len() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            windows::core::PCWSTR(key.as_ptr()),
            windows::core::PCWSTR(name.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            Some(buffer.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };

    let mut palette = [
        (0x67, 0xCD, 0xE4),
        (0x4C, 0xC2, 0xE0),
        (0x2B, 0xB5, 0xD9),
        (0x00, 0x78, 0xD4),
        (0x00, 0x5A, 0x9E),
        (0x00, 0x42, 0x76),
        (0x00, 0x2B, 0x4F),
        (0x69, 0x7C, 0x94),
    ];
    if status.0 == 0 && size >= 24 {
        for i in 0..8 {
            palette[i] = (buffer[i * 4], buffer[i * 4 + 1], buffer[i * 4 + 2]);
        }
    }
    palette
}

fn to_f32(c: (u8, u8, u8)) -> (f32, f32, f32) {
    (c.0 as f32 / 255.0, c.1 as f32 / 255.0, c.2 as f32 / 255.0)
}

/// WinUI: light themes use AccentDark1, dark themes AccentLight1.
pub fn accent_for(light: bool) -> D2D1_COLOR_F {
    let palette = accent_palette();
    let (r, g, b) = to_f32(if light { palette[4] } else { palette[2] });
    rgba(r, g, b, 1.0)
}

#[allow(dead_code)]
pub fn accent_name() -> String {
    let (r, g, b) = accent_palette()[3];
    format!("#{r:02X}{g:02X}{b:02X}")
}
pub fn build_formats(renderer: &Renderer) -> windows::core::Result<Formats> {
    let family = HSTRING::from("Microsoft YaHei UI");
    // DirectWrite rejects a null locale with E_INVALIDARG, so pin one.
    let locale = HSTRING::from("zh-CN");
    let make = |size: f32, weight: DWRITE_FONT_WEIGHT, align| {
        unsafe {
            let format = renderer.dwrite.CreateTextFormat(
                &family,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                &locale,
            )?;
            format.SetTextAlignment(align)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
            Ok::<IDWriteTextFormat, windows::core::Error>(format)
        }
    };
    Ok(Formats {
        title: make(22.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        heading: make(15.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        body: make(13.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        caption: make(11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        value: make(13.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
        glyph: make(14.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        center: make(13.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER)?,
        icon: {
            let icon_family = HSTRING::from("Segoe MDL2 Assets");
            let format = unsafe {
                renderer.dwrite.CreateTextFormat(
                    &icon_family,
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    16.0,
                    &locale,
                )?
            };
            unsafe { format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)? };
            format
        },
    })
}

pub fn build_brushes(ctx: &ID2D1DeviceContext, light: bool) -> windows::core::Result<Brushes> {
    let target: ID2D1RenderTarget = unsafe { ctx.cast()? };
    let mk = |c: D2D1_COLOR_F| unsafe { target.CreateSolidColorBrush(&c, None) };
    // Fluent (WinUI 3) tokens: TextFillColorPrimary/Secondary,
    // LayerFillColorDefault, ControlStrokeColorDefault, DividerStrokeColorDefault.
    let (text, text2, card, overlay, track, stroke, surface) = if light {
        (
            rgba(0.0, 0.0, 0.0, 0.894),   // TextFillColorPrimary #E4000000
            rgba(0.0, 0.0, 0.0, 0.62),    // TextFillColorSecondary #9E000000
            rgba(1.0, 1.0, 1.0, 0.70),    // CardBackgroundFillColorDefault
            rgba(0.0, 0.0, 0.0, 0.05),    // SubtleFillColorSecondary
            rgba(0.0, 0.0, 0.0, 0.10),    // ControlStrongFillColorDisabled
            rgba(0.0, 0.0, 0.0, 0.09),    // CardStrokeColorDefault
            rgba(0.949, 0.949, 0.949, 0.97), // SolidBackgroundFillColorBase #F3F3F3
        )
    } else {
        (
            rgba(1.0, 1.0, 1.0, 1.0),
            rgba(1.0, 1.0, 1.0, 0.786),   // #C5FFFFFF
            rgba(1.0, 1.0, 1.0, 0.059),   // LayerFillColorDefault #0FFFFFFF
            rgba(1.0, 1.0, 1.0, 0.09),
            rgba(1.0, 1.0, 1.0, 0.12),
            rgba(1.0, 1.0, 1.0, 0.09),
            rgba(0.125, 0.125, 0.125, 0.97), // #202020
        )
    };
    let accent = accent_for(light);
    Ok(Brushes {
        scratch: mk(rgba(1.0, 1.0, 1.0, 1.0))?,
        accent_rgba: accent,
        track_rgba: track,
        overlay_rgba: overlay,
        text: mk(text)?,
        text2: mk(text2)?,
        card: mk(card)?,
        card_hover: mk(overlay)?,
        accent: mk(accent)?,
        track: mk(track)?,
        knob: mk(rgba(1.0, 1.0, 1.0, 1.0))?,
        stroke: mk(stroke)?,
        surface: mk(surface)?,
    })
}

pub fn fill(ctx: &ID2D1DeviceContext, rect: D2D1_ROUNDED_RECT, brush: &ID2D1SolidColorBrush) {
    unsafe { ctx.FillRoundedRectangle(&rect, brush) };
}

pub fn stroke(ctx: &ID2D1DeviceContext, rect: D2D1_ROUNDED_RECT, brush: &ID2D1SolidColorBrush) {
    unsafe { ctx.DrawRoundedRectangle(&rect, brush, 1.0, None) };
}

pub fn text(
    renderer: &Renderer,
    value: &str,
    format: &IDWriteTextFormat,
    brush: &ID2D1SolidColorBrush,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
) {
    let wide: Vec<u16> = value.encode_utf16().collect();
    if wide.is_empty() {
        return;
    }
    let layout: windows::core::Result<IDWriteTextLayout> =
        unsafe { renderer.dwrite.CreateTextLayout(&wide, format, width, height) };
    if let Ok(layout) = layout {
        if let Ok(target) = unsafe { renderer.ctx.cast::<ID2D1RenderTarget>() } {
            unsafe {
                target.DrawTextLayout(
                    D2D_POINT_2F { x, y },
                    &layout,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
        }
    }
}

pub fn switch(ctx: &ID2D1DeviceContext, b: &Brushes, x: f32, y: f32, w: f32, h: f32, on: bool) {
    fill(ctx, rr(x, y, x + w, y + h, h / 2.0), if on { &b.accent } else { &b.track });
    let knob = h - 6.0;
    let kx = if on { x + w - knob - 3.0 } else { x + 3.0 };
    fill(
        ctx,
        rr(kx, y + 3.0, kx + knob, y + 3.0 + knob, knob / 2.0),
        &b.knob,
    );
}

/// Horizontal slider: teal fill, white thumb with an accent core. `pressed`
/// (0..1) grows the thumb while the pointer holds it, matching the reference.
pub fn slider(
    ctx: &ID2D1DeviceContext,
    b: &Brushes,
    x: f32,
    y: f32,
    w: f32,
    value: f32,
    // 0 = idle, 1 = hovered; thickens the fill a little.
    emphasis: f32,
    // 0 = released, 1 = held down; grows the thumb.
    pressed: f32,
) {
    let emphasis = emphasis.clamp(0.0, 1.0);
    let pressed = pressed.clamp(0.0, 1.0);
    let v = value.clamp(0.0, 1.0);
    let h = 6.0 + 2.0 * pressed;
    let cy = y + h / 2.0;
    fill(ctx, rr(x, y, x + w, y + h, h / 2.0), &b.track);
    if v > 0.0 {
        fill(ctx, rr(x, y, x + w * v, y + h, h / 2.0), &b.accent);
    }
    let knob = 14.0 + 2.0 * emphasis + 6.0 * pressed;
    let kx = x + w * v;
    // Thin ring around the thumb keeps it legible on light and dark surfaces.
    stroke(
        ctx,
        rr(kx - knob / 2.0 - 1.0, cy - knob / 2.0 - 1.0, kx + knob / 2.0 + 1.0, cy + knob / 2.0 + 1.0, knob / 2.0 + 1.0),
        &b.stroke,
    );
    fill(
        ctx,
        rr(kx - knob / 2.0, cy - knob / 2.0, kx + knob / 2.0, cy + knob / 2.0, knob / 2.0),
        &b.knob,
    );
    let core = 4.0 + 3.0 * pressed;
    fill(
        ctx,
        rr(kx - core / 2.0, cy - core / 2.0, kx + core / 2.0, cy + core / 2.0, core / 2.0),
        &b.accent,
    );
}

/// Segmented control: a rounded track with evenly spaced labels, the active one
/// filled. Returns the width so hit-testing can reuse the same geometry.
pub fn segment(
    ctx: &ID2D1DeviceContext,
    renderer: &Renderer,
    formats: &Formats,
    brushes: &Brushes,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    labels: &[&str],
    active: usize,
) {
    fill(ctx, rr(x, y, x + w, y + h, h / 2.0), &brushes.track);
    let cell = w / labels.len() as f32;
    for (i, label) in labels.iter().enumerate() {
        let cx = x + i as f32 * cell;
        if i == active {
            fill(ctx, rr(cx + 2.0, y + 2.0, cx + cell - 2.0, y + h - 2.0, (h - 4.0) / 2.0), &brushes.accent);
        }
        let color = if i == active { &brushes.text } else { &brushes.text2 };
        text(renderer, label, &formats.center, color, cx, y + (h - 18.0) / 2.0, cell, 18.0);
    }
}

/// Segmented control whose active pill slides to `position` (continuous cell
/// index), so switching between options can animate instead of snapping.
pub fn segment_animated(
    ctx: &ID2D1DeviceContext,
    renderer: &Renderer,
    formats: &Formats,
    brushes: &Brushes,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    labels: &[&str],
    position: f32,
) {
    fill(ctx, rr(x, y, x + w, y + h, h / 2.0), &brushes.track);
    let cell = w / labels.len() as f32;
    let pill_x = x + position.clamp(0.0, (labels.len() - 1) as f32) * cell;
    fill(
        ctx,
        rr(pill_x + 2.0, y + 2.0, pill_x + cell - 2.0, y + h - 2.0, (h - 4.0) / 2.0),
        &brushes.accent,
    );
    for (i, label) in labels.iter().enumerate() {
        let cx = x + i as f32 * cell;
        // Label flips to the "on" colour as the pill arrives underneath it.
        let covered = (position - i as f32).abs() < 0.5;
        let color = if covered { &brushes.text } else { &brushes.text2 };
        text(renderer, label, &formats.center, color, cx, y + (h - 18.0) / 2.0, cell, 18.0);
    }
}

/// Filled pill button with a centred label.
pub fn button(
    ctx: &ID2D1DeviceContext,
    renderer: &Renderer,
    formats: &Formats,
    brushes: &Brushes,
    rect: (f32, f32, f32, f32),
    label: &str,
    accent: bool,
    hover: f32,
) {
    let (l, t, r, b) = rect;
    let shape = rr(l, t, r, b, 8.0);
    if accent {
        fill(ctx, shape, &brushes.accent);
    } else {
        fill(ctx, shape, &brushes.card);
        if hover > 0.001 {
            hover_fill(ctx, brushes, shape, hover);
        }
    }
    if !accent {
        stroke(ctx, rr(l, t, r, b, 8.0), &brushes.stroke);
    }
    text(renderer, label, &formats.center, &brushes.text, l, t + (b - t - 18.0) / 2.0, r - l, 18.0);
}

/// Shortcut key chip. Pulse draws keys as "the key in a thin frame" with the
/// label plus 10 DIP of padding (`fluent_components.cpp:1129`).
pub fn keycap(
    ctx: &ID2D1DeviceContext,
    renderer: &Renderer,
    formats: &Formats,
    brushes: &Brushes,
    x: f32,
    y: f32,
    w: f32,
    label: &str,
) {
    let h = 26.0;
    stroke(ctx, rr(x, y, x + w, y + h, 5.0), &brushes.stroke);
    text(renderer, label, &formats.center, &brushes.text2, x, y + 4.0, w, 18.0);
}

/// Icon-only square button (chevrons, pencil): hover wash, glyph centred.
pub fn icon_button(
    ctx: &ID2D1DeviceContext,
    renderer: &Renderer,
    formats: &Formats,
    brushes: &Brushes,
    rect: (f32, f32, f32, f32),
    glyph: &str,
    hover: f32,
) {
    let (l, t, r, b) = rect;
    if hover > 0.001 {
        hover_fill(ctx, brushes, rr(l, t, r, b, 6.0), hover);
    }
    text(
        renderer,
        glyph,
        &formats.icon,
        &brushes.text2,
        l + (r - l - 16.0) / 2.0,
        t + (b - t - 18.0) / 2.0,
        16.0,
        18.0,
    );
}

/// Combo box: shares the button footprint, label left, chevron right.
pub fn dropdown(
    ctx: &ID2D1DeviceContext,
    renderer: &Renderer,
    formats: &Formats,
    brushes: &Brushes,
    rect: (f32, f32, f32, f32),
    label: &str,
    hover: f32,
) {
    let (l, t, r, b) = rect;
    let shape = rr(l, t, r, b, 8.0);
    fill(ctx, shape, &brushes.card);
    if hover > 0.001 {
        hover_fill(ctx, brushes, shape, hover);
    }
    stroke(ctx, rr(l, t, r, b, 8.0), &brushes.stroke);
    text(
        renderer,
        label,
        &formats.body,
        &brushes.text,
        l + 12.0,
        t + (b - t - 18.0) / 2.0,
        r - l - 44.0,
        18.0,
    );
    text(
        renderer,
        "\u{E70D}",
        &formats.icon,
        &brushes.text2,
        r - 26.0,
        t + (b - t - 16.0) / 2.0 - 1.0,
        16.0,
        16.0,
    );
}

/// Number box: one rounded field split into − / value / +, hover per zone.
pub fn number_box(
    ctx: &ID2D1DeviceContext,
    renderer: &Renderer,
    formats: &Formats,
    brushes: &Brushes,
    minus: (f32, f32, f32, f32),
    plus: (f32, f32, f32, f32),
    value: &str,
    hover_minus: f32,
    hover_plus: f32,
) {
    let (l, t, _, b) = minus;
    let (_, _, r, _) = plus;
    let shape = rr(l, t, r, b, 8.0);
    fill(ctx, shape, &brushes.card);
    if hover_minus > 0.001 {
        hover_fill(ctx, brushes, rr(l + 1.0, t + 1.0, l + 29.0, b - 1.0, 7.0), hover_minus);
    }
    if hover_plus > 0.001 {
        hover_fill(ctx, brushes, rr(r - 29.0, t + 1.0, r - 1.0, b - 1.0, 7.0), hover_plus);
    }
    stroke(ctx, rr(l, t, r, b, 8.0), &brushes.stroke);
    let ty = t + (b - t - 18.0) / 2.0;
    text(renderer, "−", &formats.center, &brushes.text2, l, ty, 28.0, 18.0);
    text(renderer, "+", &formats.center, &brushes.text2, r - 28.0, ty, 28.0, 18.0);
    text(
        renderer,
        value,
        &formats.center,
        &brushes.text,
        l + 28.0,
        ty,
        r - l - 56.0,
        18.0,
    );
}
/// Blend two colours in straight (non-premultiplied) space.
pub fn mix(a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    let t = t.clamp(0.0, 1.0);
    D2D1_COLOR_F {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

/// Paint a rounded rect with an arbitrary colour using the scratch brush.
pub fn fill_color(
    ctx: &ID2D1DeviceContext,
    brushes: &Brushes,
    rect: D2D1_ROUNDED_RECT,
    color: D2D1_COLOR_F,
) {
    unsafe {
        brushes.scratch.SetColor(&color);
        ctx.FillRoundedRectangle(&rect, &brushes.scratch);
    }
}

/// Hover overlay: same colour, alpha scaled by the animation progress.
pub fn hover_fill(
    ctx: &ID2D1DeviceContext,
    brushes: &Brushes,
    rect: D2D1_ROUNDED_RECT,
    t: f32,
) {
    let mut color = brushes.overlay_rgba;
    color.a *= t.clamp(0.0, 1.0);
    fill_color(ctx, brushes, rect, color);
}

/// Window caption glyphs, drawn as vectors so they always follow the Windows 11
/// metrics (a 1 DIP stroke, 9 DIP square, 10 DIP rule).
///
/// `kind`: 0 = minimise, 1 = maximise, 2 = restore, 3 = close.
pub fn caption_glyph(
    ctx: &ID2D1DeviceContext,
    kind: u8,
    rect: (f32, f32, f32, f32),
    brush: &ID2D1SolidColorBrush,
) {
    let cx = (rect.0 + rect.2) * 0.5;
    let cy = (rect.1 + rect.3) * 0.5;
    let half = 4.5f32;
    let stroke = match unsafe { brush.cast::<ID2D1Brush>() } {
        Ok(s) => s,
        Err(_) => return,
    };
    let point = |x: f32, y: f32| windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F { x, y };
    let square = |left: f32, top: f32| windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
        left,
        top,
        right: left + half * 2.0,
        bottom: top + half * 2.0,
    };
    unsafe {
        match kind {
            0 => {
                let _ = ctx.DrawLine(point(cx - 5.0, cy), point(cx + 5.0, cy), &stroke, 1.0, None);
            }
            1 => {
                let frame = square(cx - half, cy - half);
                let _ = ctx.DrawRectangle(&frame, &stroke, 1.0, None);
            }
            2 => {
                let back = square(cx - half - 1.5, cy - half - 1.5);
                let front = square(cx - half + 1.5, cy - half + 1.5);
                let _ = ctx.DrawRectangle(&back, &stroke, 1.0, None);
                let _ = ctx.DrawRectangle(&front, &stroke, 1.0, None);
            }
            _ => {
                let _ = ctx.DrawLine(point(cx - half, cy - half), point(cx + half, cy + half), &stroke, 1.0, None);
                let _ = ctx.DrawLine(point(cx - half, cy + half), point(cx + half, cy - half), &stroke, 1.0, None);
            }
        }
    }
}