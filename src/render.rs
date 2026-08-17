//! CPU renderer for wlpaper.
//!
//! Renders the wallpaper into a low-resolution "world" buffer (RGBA8) that is
//! oversized by a margin on every side, so the parallax offset can never
//! reveal an edge. The pipeline, run once per resize:
//!
//!   image → cover-fit downscale into the world rect (Triangle filter)
//!         → separable gaussian blur if enabled (2 passes, radius scaled to
//!           world res; SIGUSR1 toggles it at runtime)
//!         → optional dim
//!
//! The blurred world is what gets attached as a wl_shm buffer; the parallax
//! shift is applied *for free* per frame via `wp_viewport.set_source`, so a
//! cursor move costs zero pixels. Low resolution + linear upscale by the
//! compositor is exactly the look osu! gives its blurred menu backgrounds.

use image::{imageops, RgbaImage};

pub struct Renderer {
    world: Vec<u8>,
    world_w: u32,
    world_h: u32,
    screen: (u32, u32),
    render_scale: u32,
    margin: (u32, u32),
    blur_radius: u32,
    blur: bool,
    parallax: f64,
    dim: f32,
    img: RgbaImage,
}

fn gaussian_kernel(r: u32) -> Vec<f32> {
    let sigma = r as f32 / 2.0;
    let taps = (2 * r + 1) as usize;
    let mut w = Vec::with_capacity(taps);
    let mut sum = 0.0f32;
    for i in 0..taps {
        let d = (i as i32 - r as i32) as f32;
        let v = (-d * d / (2.0 * sigma * sigma)).exp();
        sum += v;
        w.push(v);
    }
    for x in &mut w {
        *x /= sum;
    }
    w
}

/// Separable gaussian blur (CLAMP_TO_EDGE semantics), RGBA8 in/out.
fn gaussian(src: &[u8], w: u32, h: u32, radius: u32) -> Vec<u8> {
    let kernel = gaussian_kernel(radius);
    let r = radius as i64;
    let n = (w * h * 4) as usize;
    let mut tmp = vec![0u8; n];
    let mut out = vec![0u8; n];

    // horizontal
    for y in 0..h as usize {
        let row_in = &src[y * w as usize * 4..(y + 1) * w as usize * 4];
        let row_out = &mut tmp[y * w as usize * 4..(y + 1) * w as usize * 4];
        for x in 0..w as usize {
            let mut acc = [0f32; 4];
            for (i, k) in kernel.iter().enumerate() {
                let xi = (x as i64 + i as i64 - r).clamp(0, w as i64 - 1) as usize;
                let p = &row_in[xi * 4..xi * 4 + 4];
                acc[0] += p[0] as f32 * k;
                acc[1] += p[1] as f32 * k;
                acc[2] += p[2] as f32 * k;
                acc[3] += p[3] as f32 * k;
            }
            let d = &mut row_out[x * 4..x * 4 + 4];
            d.copy_from_slice(&[
                acc[0].round() as u8,
                acc[1].round() as u8,
                acc[2].round() as u8,
                acc[3].round() as u8,
            ]);
        }
    }

    // vertical
    for x in 0..w as usize {
        for y in 0..h as usize {
            let mut acc = [0f32; 4];
            for (i, k) in kernel.iter().enumerate() {
                let yi = (y as i64 + i as i64 - r).clamp(0, h as i64 - 1) as usize;
                let p = &tmp[(yi * w as usize + x) * 4..(yi * w as usize + x) * 4 + 4];
                acc[0] += p[0] as f32 * k;
                acc[1] += p[1] as f32 * k;
                acc[2] += p[2] as f32 * k;
                acc[3] += p[3] as f32 * k;
            }
            let d = &mut out[(y * w as usize + x) * 4..(y * w as usize + x) * 4 + 4];
            d.copy_from_slice(&[
                acc[0].round() as u8,
                acc[1].round() as u8,
                acc[2].round() as u8,
                acc[3].round() as u8,
            ]);
        }
    }

    out
}

impl Renderer {
    pub fn new(
        img: RgbaImage,
        screen: (u32, u32),
        render_scale: u32,
        blur_px: u32,
        blur: bool,
        parallax: f64,
        dim: f32,
    ) -> Renderer {
        let mut r = Renderer {
            world: Vec::new(),
            world_w: 0,
            world_h: 0,
            screen,
            render_scale: render_scale.max(1),
            margin: (0, 0),
            blur_radius: ((blur_px + render_scale / 2) / render_scale.max(1)).clamp(1, 24),
            blur,
            parallax,
            dim: dim.clamp(0.0, 1.0),
            img,
        };
        r.resize(screen);
        r
    }

    /// (Re)compute the world size and re-run the static pipeline.
    pub fn resize(&mut self, screen: (u32, u32)) {
        self.screen = screen;
        let rs = self.render_scale as f64;
        let base_w = (screen.0 as f64 / rs).ceil() as u32;
        let base_h = (screen.1 as f64 / rs).ceil() as u32;
        // margin (world px) = max parallax offset + blur radius + slack
        let margin_x =
            ((self.parallax * 0.5 * screen.0 as f64 / rs) as u32 + self.blur_radius + 2).max(4);
        let margin_y =
            ((self.parallax * 0.5 * screen.1 as f64 / rs) as u32 + self.blur_radius + 2).max(4);
        self.margin = (margin_x, margin_y);
        self.world_w = (base_w + 2 * margin_x).max(8);
        self.world_h = (base_h + 2 * margin_y).max(8);
        self.rebuild();
    }

    /// image → cover-fit world rect (edge-clamped paste) → blur (if enabled)
    /// → dim.
    fn rebuild(&mut self) {
        let (iw, ih) = (self.img.width().max(1), self.img.height().max(1));
        let (ww, wh) = (self.world_w, self.world_h);

        // cover-fit, capped so pathological aspect ratios stay cheap
        let cover = (ww as f64 / iw as f64).max(wh as f64 / ih as f64);
        let s = cover.min(4.0) as f32;
        let tw = ((iw as f64 * s as f64).ceil() as u32).max(1);
        let th = ((ih as f64 * s as f64).ceil() as u32).max(1);
        let scaled = imageops::resize(&self.img, tw, th, imageops::FilterType::Triangle);

        let sx = (tw as i64 - ww as i64) / 2;
        let sy = (th as i64 - wh as i64) / 2;
        let mut world = vec![0u8; (ww * wh * 4) as usize];
        let raw = scaled.as_raw();
        let twu = tw as usize;
        for y in 0..wh as usize {
            let src_y = ((sy + y as i64).clamp(0, th as i64 - 1)) as usize;
            let row = &raw[src_y * twu * 4..(src_y + 1) * twu * 4];
            for x in 0..ww as usize {
                let src_x = ((sx + x as i64).clamp(0, tw as i64 - 1)) as usize;
                let p = &row[src_x * 4..src_x * 4 + 4];
                let d = &mut world[(y * ww as usize + x) * 4..(y * ww as usize + x) * 4 + 4];
                d.copy_from_slice(p);
            }
        }

        let mut blurred = if self.blur {
            gaussian(&world, ww, wh, self.blur_radius)
        } else {
            world
        };
        if self.dim > 0.0 {
            // dim 0..1 → brightness 1.0..0.0
            let d = 1.0 - self.dim;
            for px in blurred.chunks_exact_mut(4) {
                px[0] = (px[0] as f32 * d) as u8;
                px[1] = (px[1] as f32 * d) as u8;
                px[2] = (px[2] as f32 * d) as u8;
            }
        }
        self.world = blurred;
    }

    /// Rebuild the world with blur on/off. The world size — and thus the shm
    /// pool — is unchanged; only the pixels differ.
    pub fn set_blur(&mut self, on: bool) {
        self.blur = on;
        self.rebuild();
    }

    pub fn world(&self) -> &[u8] {
        &self.world
    }

    pub fn world_size(&self) -> (u32, u32) {
        (self.world_w, self.world_h)
    }

    /// Max |offset| per axis in logical px: limited by both the parallax
    /// factor (osu behavior) and the world margin.
    pub fn max_offset(&self) -> (f64, f64) {
        let rs = self.render_scale as f64;
        let rx = (self.margin.0 as f64 - self.blur_radius as f64 - 2.0).max(0.0) * rs;
        let ry = (self.margin.1 as f64 - self.blur_radius as f64 - 2.0).max(0.0) * rs;
        let px = self.parallax * 0.5 * self.screen.0 as f64;
        let py = self.parallax * 0.5 * self.screen.1 as f64;
        (rx.min(px), ry.min(py))
    }

    /// Source rect in world (buffer) px for the given smoothed parallax offset
    /// in logical px. The viewport maps this rect onto the full logical
    /// screen, so 1 world px appears at `render_scale` logical px. Positive
    /// offset moves the background in the cursor's direction, like osu!.
    pub fn source_rect(&self, offset: (f64, f64)) -> (f32, f32, f32, f32) {
        let rs = self.render_scale as f64;
        let sx = self.margin.0 as f64 - offset.0 / rs;
        let sy = self.margin.1 as f64 - offset.1 / rs;
        (
            sx as f32,
            sy as f32,
            (self.screen.0 as f64 / rs) as f32,
            (self.screen.1 as f64 / rs) as f32,
        )
    }
}
