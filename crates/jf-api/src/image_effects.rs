//! What Jellyfin's Skia encoder draws on an image after resizing it: a
//! background colour, blur, a darkening foreground layer, and the
//! played-percentage bar or unplayed-count bubble. Sizes and colours are
//! Skia's, so cards look the same as on Jellyfin.

use image::{DynamicImage, Rgba, RgbaImage};

/// The effects to draw. See `routes::images::Want`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Effects {
    pub blur: Option<u32>,
    pub background: Option<[u8; 4]>,
    pub foreground: Option<f32>,
    pub percent_played: Option<f64>,
    pub unplayed_count: Option<u32>,
}

/// Height of the played bar (`PercentPlayedDrawer.IndicatorHeight`).
const BAR_HEIGHT: u32 = 8;
/// The count bubble's centre, from the top-right corner, and radius
/// (`UnplayedCountIndicator`).
const BUBBLE_OFFSET: u32 = 38;
const BUBBLE_RADIUS: f32 = 20.0;
const ACCENT: [u8; 3] = [0x00, 0xA4, 0xDC];

/// Draw `fx` over `img`, in Skia's order: background, the (blurred) image,
/// the foreground layer, then the indicator.
pub(crate) fn apply(img: DynamicImage, fx: Effects) -> RgbaImage {
    let mut layer = img.to_rgba8();
    if let Some(sigma) = fx.blur {
        #[allow(clippy::cast_precision_loss, reason = "small blur radii")]
        let sigma = sigma as f32;
        layer = image::imageops::blur(&layer, sigma);
    }
    let (w, h) = layer.dimensions();
    let mut out = match fx.background {
        Some(bg) => {
            let mut canvas = RgbaImage::from_pixel(w, h, Rgba(bg));
            image::imageops::overlay(&mut canvas, &layer, 0, 0);
            canvas
        }
        None => layer,
    };
    if let Some(opacity) = fx.foreground {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to 0..=255"
        )]
        let a = ((1.0 - opacity.clamp(0.0, 1.0)) * 255.0) as u8;
        fill_rect(&mut out, 0, 0, w, h, [0, 0, 0, a]);
    }
    if let Some(p) = fx.percent_played {
        played_bar(&mut out, p);
    } else if let Some(n) = fx.unplayed_count {
        count_bubble(&mut out, n);
    }
    out
}

/// Blend `c` over one pixel.
fn blend(img: &mut RgbaImage, x: u32, y: u32, c: [u8; 4]) {
    if x >= img.width() || y >= img.height() {
        return;
    }
    let p = img.get_pixel_mut(x, y);
    let a = f32::from(c[3]) / 255.0;
    for i in 0..3 {
        let v = f32::from(c[i]) * a + f32::from(p[i]) * (1.0 - a);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a blend of two bytes"
        )]
        {
            p[i] = v.round() as u8;
        }
    }
    let out_a = a + f32::from(p[3]) / 255.0 * (1.0 - a);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "0..=1 scaled to a byte"
    )]
    {
        p[3] = (out_a * 255.0).round() as u8;
    }
}

fn fill_rect(img: &mut RgbaImage, x0: u32, y0: u32, w: u32, h: u32, c: [u8; 4]) {
    for y in y0..y0.saturating_add(h).min(img.height()) {
        for x in x0..x0.saturating_add(w).min(img.width()) {
            blend(img, x, y, c);
        }
    }
}

/// A translucent black bar along the bottom, filled in Jellyfin blue to
/// the played percentage.
fn played_bar(img: &mut RgbaImage, percent: f64) {
    let (w, h) = img.dimensions();
    let top = h.saturating_sub(1 + BAR_HEIGHT);
    fill_rect(img, 0, top, w, h - top, [0, 0, 0, 0x99]);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a fraction of the width"
    )]
    let filled = ((f64::from(w.saturating_sub(1)) * percent) / 100.0).round() as u32;
    let [r, g, b] = ACCENT;
    fill_rect(img, 0, top, filled, h - top, [r, g, b, 0xFF]);
}

/// A blue circle in the top-right corner with the count in white.
fn count_bubble(img: &mut RgbaImage, count: u32) {
    let w = img.width();
    #[allow(clippy::cast_precision_loss, reason = "image sizes")]
    let (cx, cy) = (w as f32 - BUBBLE_OFFSET as f32, BUBBLE_OFFSET as f32);
    let [r, g, b] = ACCENT;
    let reach = BUBBLE_RADIUS.ceil() as i64 + 1;
    #[allow(clippy::cast_possible_truncation, reason = "image sizes")]
    let (icx, icy) = (cx as i64, cy as i64);
    for y in (icy - reach).max(0)..=icy + reach {
        for x in (icx - reach).max(0)..=icx + reach {
            #[allow(clippy::cast_precision_loss, reason = "pixel coordinates")]
            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            // Anti-aliased edge: coverage of the pixel by the disc.
            let cover = (BUBBLE_RADIUS + 0.5 - d).clamp(0.0, 1.0);
            if cover > 0.0 {
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "coverage scaled to a byte; coordinates checked >= 0"
                )]
                blend(
                    img,
                    x as u32,
                    y as u32,
                    [r, g, b, (f32::from(0xCC_u8) * cover) as u8],
                );
            }
        }
    }
    draw_number(img, cx, cy, count);
}

/// 5×7 digits, one row per byte, high bit on the left.
const DIGITS: [[u8; 7]; 10] = [
    [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
    [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
    [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
    [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
    [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
    [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
    [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
    [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
    [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
    [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
];

/// The count centred on (cx, cy), in 2-pixel dots (about Skia's 24 px
/// text); four digits and more in 1-pixel dots so they stay in the bubble.
fn draw_number(img: &mut RgbaImage, cx: f32, cy: f32, n: u32) {
    let text = n.to_string();
    let scale: u32 = if text.len() >= 4 { 1 } else { 2 };
    let gap = scale;
    #[allow(clippy::cast_possible_truncation, reason = "short numbers")]
    let len = text.len() as u32;
    let tw = len * 5 * scale + (len - 1) * gap;
    let th = 7 * scale;
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "pixel coordinates"
    )]
    let (x0, y0) = (
        (cx - tw as f32 / 2.0).max(0.0) as u32,
        (cy - th as f32 / 2.0).max(0.0) as u32,
    );
    for (i, ch) in text.bytes().enumerate() {
        let glyph = DIGITS[usize::from(ch - b'0')];
        #[allow(clippy::cast_possible_truncation, reason = "short numbers")]
        let gx = x0 + i as u32 * (5 * scale + gap);
        for (row, bits) in (0_u32..).zip(glyph) {
            for col in 0..5_u32 {
                if bits & (0x10 >> col) != 0 {
                    fill_rect(
                        img,
                        gx + col * scale,
                        y0 + row * scale,
                        scale,
                        scale,
                        [255, 255, 255, 255],
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grey(w: u32, h: u32) -> DynamicImage {
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(w, h, Rgba([128, 128, 128, 255])))
    }

    #[test]
    fn played_bar_fills_to_the_percentage() {
        let out = apply(
            grey(100, 50),
            Effects {
                percent_played: Some(50.0),
                ..Effects::default()
            },
        );
        // Blue at the start of the bar, darkened grey past the half.
        assert_eq!(out.get_pixel(10, 48).0, [0x00, 0xA4, 0xDC, 255]);
        let past = out.get_pixel(90, 48).0;
        assert!(past[0] < 128 && past[0] == past[2]);
        // Untouched above it.
        assert_eq!(out.get_pixel(50, 10).0, [128, 128, 128, 255]);
    }

    #[test]
    fn count_bubble_is_blue_with_white_digits() {
        let out = apply(
            grey(200, 300),
            Effects {
                unplayed_count: Some(7),
                ..Effects::default()
            },
        );
        // Edge of the bubble is blue-ish, the corner untouched.
        let edge = out.get_pixel(200 - 38 - 15, 38).0;
        assert!(edge[2] > edge[0] + 50, "{edge:?}");
        assert_eq!(out.get_pixel(199, 0).0, [128, 128, 128, 255]);
        let white = (150..180)
            .flat_map(|x| (25..52).map(move |y| (x, y)))
            .filter(|&(x, y)| out.get_pixel(x, y).0 == [255, 255, 255, 255])
            .count();
        assert!(white > 10);
    }

    #[test]
    fn background_shows_through_and_foreground_darkens() {
        let clear = DynamicImage::ImageRgba8(RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 0])));
        let out = apply(
            clear,
            Effects {
                background: Some([255, 0, 0, 255]),
                foreground: Some(0.5),
                ..Effects::default()
            },
        );
        let p = out.get_pixel(1, 1).0;
        assert!(
            (126..=129).contains(&p[0]) && p[1] == 0 && p[3] == 255,
            "{p:?}"
        );
    }

    #[test]
    fn blur_softens_an_edge() {
        let mut img = RgbaImage::from_pixel(20, 20, Rgba([0, 0, 0, 255]));
        for y in 0..20 {
            for x in 10..20 {
                img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }
        let out = apply(
            DynamicImage::ImageRgba8(img),
            Effects {
                blur: Some(3),
                ..Effects::default()
            },
        );
        let p = out.get_pixel(10, 10).0[0];
        assert!(p > 20 && p < 235, "{p}");
    }
}
