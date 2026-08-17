//! wlpaper — osu!-style blurred parallax wallpaper for Wayland.
//!
//! Renders a blurred, dimmed copy of an image into a low-resolution wl_shm
//! buffer (the "world") that is oversized by a margin, then samples it per
//! frame via `wp_viewport.set_source` so the background shifts with the
//! cursor — exactly how osu! moves its menu backgrounds, and with zero pixel
//! work per frame.

mod config;
mod cursor;
mod render;

use std::os::fd::AsRawFd;
use std::process::{exit, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Instant;

use sctk::compositor::{CompositorHandler, CompositorState};
use sctk::globals::GlobalData;
use sctk::output::{OutputHandler, OutputState};
use sctk::reexports::client::globals::registry_queue_init;
use sctk::reexports::client::protocol::{wl_output, wl_shm, wl_surface};
use sctk::reexports::client::{Connection, Dispatch, QueueHandle};
use sctk::reexports::protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use sctk::registry::{ProvidesRegistryState, RegistryState};
use sctk::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use sctk::shell::WaylandSurface;
use sctk::shm::slot::{Buffer, SlotPool};
use sctk::shm::{Shm, ShmHandler};
use sctk::{
    delegate_compositor, delegate_layer, delegate_output, delegate_registry, delegate_shm,
    registry_handlers,
};

use crate::config::Config;

/// One-shot cursor position from hyprctl, to give the parallax a starting
/// target before the poller warms up.
fn seed_cursor() -> Option<(f64, f64)> {
    let out = Command::new("hyprctl").arg("cursorpos").output().ok()?;
    if !out.status.success() {
        return None;
    }
    cursor::parse_xy(&String::from_utf8_lossy(&out.stdout), ",")
}

struct App {
    registry_state: RegistryState,
    output_state: OutputState,
    // never read, but must stay alive or their proxies get destroyed
    #[allow(dead_code)]
    compositor: CompositorState,
    #[allow(dead_code)]
    layer_shell: LayerShell,
    shm: Shm,
    layer_surface: LayerSurface,
    viewport: Option<wp_viewport::WpViewport>,
    pool: Option<SlotPool>,
    buffer: Option<Buffer>,
    // previous generation kept alive until the new buffer is attached
    old_pool: Option<(SlotPool, Buffer)>,
    renderer: Option<render::Renderer>,
    img: image::RgbaImage,
    config: Config,
    cursor_rx: mpsc::Receiver<(f64, f64)>,
    cursor: (f64, f64),
    offset: (f64, f64),
    size_logical: (u32, u32),
    rewrite_pending: bool,
    dirty: bool,
    running: bool,
    last_tick: Instant,
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.running = false;
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        let (w, h) = configure.new_size;
        if w == 0 || h == 0 {
            return;
        }
        self.size_logical = (w, h);
        match &mut self.renderer {
            None => {
                let img = self.img.clone();
                let cfg = &self.config;
                self.renderer = Some(render::Renderer::new(
                    img,
                    (w, h),
                    cfg.render_scale,
                    cfg.blur_px,
                    cfg.blur,
                    cfg.parallax,
                    cfg.dim,
                ));
            }
            Some(r) => r.resize((w, h)),
        }
        self.create_pool();
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers!(OutputState);
}

impl Dispatch<wp_viewporter::WpViewporter, GlobalData, App> for App {
    fn event(
        _: &mut App,
        _: &wp_viewporter::WpViewporter,
        _: wp_viewporter::Event,
        _: &GlobalData,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}

impl Dispatch<wp_viewport::WpViewport, (), App> for App {
    fn event(
        _: &mut App,
        _: &wp_viewport::WpViewport,
        _: wp_viewport::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}

delegate_compositor!(App);
delegate_layer!(App);
delegate_output!(App);
delegate_registry!(App);
delegate_shm!(App);

impl App {
    /// (Re)create the shm pool + buffer for the current world size. The
    /// previous generation is retained until the new buffer is first attached,
    /// so the compositor never sees a live buffer destroyed.
    fn create_pool(&mut self) {
        let (ww, wh) = match self.renderer.as_ref().map(|r| r.world_size()) {
            Some(s) => s,
            None => return,
        };
        if let (Some(p), Some(b)) = (self.pool.take(), self.buffer.take()) {
            self.old_pool = Some((p, b));
        }
        let bytes = (ww * wh * 4) as usize;
        let mut pool = match SlotPool::new(bytes * 2, &self.shm) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("wlpaper: shm pool: {e}");
                return;
            }
        };
        let buffer = match pool.create_buffer(
            ww as i32,
            wh as i32,
            (ww * 4) as i32,
            wl_shm::Format::Argb8888,
        ) {
            Ok((b, _)) => b,
            Err(e) => {
                eprintln!("wlpaper: shm buffer: {e}");
                return;
            }
        };
        self.pool = Some(pool);
        self.buffer = Some(buffer);
        self.rewrite_pending = true;
        self.dirty = true;
    }

    /// One frame: smooth the offset toward the cursor target, then commit.
    fn tick(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f64();
        self.last_tick = now;
        // exponential smoothing, ~120 ms time constant
        let k = 1.0 - (-dt / 0.12).exp();

        // SIGUSR1 toggles blur at runtime (the config file sets the default)
        if SIGUSR1_TOGGLE.swap(false, Ordering::SeqCst) {
            self.config.blur = !self.config.blur;
            if let Some(r) = &mut self.renderer {
                r.set_blur(self.config.blur);
                self.rewrite_pending = true;
                self.dirty = true;
            }
            println!(
                "wlpaper: blur {}",
                if self.config.blur { "on" } else { "off" }
            );
        }

        let mut moved = false;
        while let Ok(p) = self.cursor_rx.try_recv() {
            // the pollers stream positions continuously; only treat an actual
            // position change as motion so we don't re-commit every tick
            if p != self.cursor {
                self.cursor = p;
                moved = true;
            }
        }

        // the first configure can race the shm format event
        if self.renderer.is_some() && self.pool.is_none() {
            self.create_pool();
        }

        if let Some(r) = &self.renderer {
            let max = r.max_offset();
            let (sw, sh) = self.size_logical;
            let target = (
                (self.config.parallax * (self.cursor.0 - sw as f64 / 2.0)).clamp(-max.0, max.0),
                (self.config.parallax * (self.cursor.1 - sh as f64 / 2.0)).clamp(-max.1, max.1),
            );
            let ox = self.offset.0 + (target.0 - self.offset.0) * k;
            let oy = self.offset.1 + (target.1 - self.offset.1) * k;
            self.offset = (ox, oy);
            let dist = ((ox - target.0).powi(2) + (oy - target.1).powi(2)).sqrt();
            if moved || dist > 0.03 || self.dirty {
                self.present();
            }
        }
    }

    /// Copy the world buffer in if needed, re-target the viewport, commit.
    fn present(&mut self) {
        let (ww, wh) = match self.renderer.as_ref().map(|r| r.world_size()) {
            Some(s) => s,
            None => return,
        };
        let surface = self.layer_surface.wl_surface().clone();

        if self.rewrite_pending {
            if let (Some(pool), Some(buffer)) = (self.pool.as_mut(), self.buffer.as_mut()) {
                if let Some(canvas) = buffer.canvas(pool) {
                    // wl_shm ARGB8888 is A8R8G8B8 in a 32-bit word; on
                    // little-endian the in-memory order is B,G,R,A, so RGBA
                    // pixels must be R/B swapped for the compositor
                    let world = self.renderer.as_ref().unwrap().world();
                    for (dst, px) in canvas
                        .chunks_exact_mut(4)
                        .zip(world.chunks_exact(4))
                        .take(ww as usize * wh as usize)
                    {
                        dst[0] = px[2];
                        dst[1] = px[1];
                        dst[2] = px[0];
                        dst[3] = px[3];
                    }
                    self.rewrite_pending = false;
                } else {
                    return; // buffer still in flight; retry next tick
                }
            } else {
                return;
            }
        }

        let (sx, sy, sw, sh) = self.renderer.as_ref().unwrap().source_rect(self.offset);
        if let Some(vp) = &self.viewport {
            // fixed-point args are plain f64 in wayland-rs 0.31
            vp.set_source(sx as f64, sy as f64, sw as f64, sh as f64);
            let (dw, dh) = self.size_logical;
            vp.set_destination(dw as i32, dh as i32);
        }
        if let Some(b) = &self.buffer {
            if b.attach_to(&surface).is_ok() {
                // compositor now holds the new buffer; the old generation is free
                self.old_pool = None;
            }
        }
        surface.damage(0, 0, i32::MAX, i32::MAX);
        surface.commit();
        self.dirty = false;
    }
}

static SIGUSR1_TOGGLE: AtomicBool = AtomicBool::new(false);

extern "C" fn on_sigusr1(_: libc::c_int) {
    SIGUSR1_TOGGLE.store(true, Ordering::SeqCst);
}

/// SIGUSR1 toggles blur at runtime. AtomicBool stores are signal-safe.
fn install_sigusr1() {
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_sigusr1 as *const () as libc::sighandler_t;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = libc::SA_RESTART;
        if libc::sigaction(libc::SIGUSR1, &sa, std::ptr::null_mut()) != 0 {
            eprintln!("wlpaper: cannot install SIGUSR1 handler");
        }
    }
}

fn main() {
    let (config, config_path) = match config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("wlpaper: {e}");
            config::usage();
            exit(1);
        }
    };
    if config_path.is_file() {
        eprintln!("wlpaper: config: {}", config_path.display());
    } else {
        eprintln!(
            "wlpaper: no config at {}; using defaults",
            config_path.display()
        );
    }
    let img = match image::open(&config.image) {
        Ok(i) => i.to_rgba8(),
        Err(e) => {
            eprintln!("wlpaper: cannot load {}: {e}", config.image.display());
            exit(1);
        }
    };

    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("wlpaper: cannot connect to wayland: {e}");
            exit(1);
        }
    };
    let (global_list, mut event_queue) = match registry_queue_init::<App>(&conn) {
        Ok(q) => q,
        Err(e) => {
            eprintln!("wlpaper: registry init: {e}");
            exit(1);
        }
    };
    let qh = event_queue.handle();

    let compositor = match CompositorState::bind(&global_list, &qh) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("wlpaper: wl_compositor: {e}");
            exit(1);
        }
    };
    let layer_shell = match LayerShell::bind(&global_list, &qh) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("wlpaper: zwlr_layer_shell_v1 not available: {e}");
            exit(1);
        }
    };
    let shm = match Shm::bind(&global_list, &qh) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("wlpaper: wl_shm: {e}");
            exit(1);
        }
    };
    let output_state = OutputState::new(&global_list, &qh);
    let registry_state = RegistryState::new(&global_list);

    let viewporter = match registry_state.bind_one::<wp_viewporter::WpViewporter, _, _>(
        &qh,
        1..=1,
        GlobalData,
    ) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("wlpaper: wp_viewporter not available: {e}");
            exit(1);
        }
    };
    let surface = compositor.create_surface(&qh);
    let viewport = viewporter.get_viewport(&surface, &qh, ());
    let layer_surface = layer_shell.create_layer_surface(
        &qh,
        surface.clone(),
        Layer::Background,
        Some("wlpaper"),
        None,
    );
    layer_surface.set_anchor(Anchor::all());
    layer_surface.set_exclusive_zone(-1);
    layer_surface.set_keyboard_interactivity(KeyboardInteractivity::None);

    // cursor backends
    let seed = seed_cursor();
    let (tx, rx) = mpsc::channel();
    let backend_name = cursor::spawn_poller(
        config.cursor,
        &config.wl_find_cursor_path(),
        config.poll_hz,
        tx,
    );
    println!("wlpaper: cursor backend: {backend_name}");

    let mut app = App {
        registry_state,
        output_state,
        compositor,
        layer_shell,
        shm,
        layer_surface,
        viewport: Some(viewport),
        pool: None,
        buffer: None,
        old_pool: None,
        renderer: None,
        img,
        config,
        cursor_rx: rx,
        cursor: seed.unwrap_or((0.0, 0.0)),
        offset: (0.0, 0.0),
        size_logical: (0, 0),
        rewrite_pending: false,
        dirty: false,
        running: true,
        last_tick: Instant::now(),
    };

    // request the first configure
    surface.commit();
    install_sigusr1();
    if let Err(e) = event_queue.roundtrip(&mut app) {
        eprintln!("wlpaper: initial roundtrip: {e}");
        exit(1);
    }

    let backend = conn.backend();
    let fd = backend.poll_fd();
    let mut pfd = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };

    while app.running {
        // sleep up to ~16 ms for events; tick() runs at ~60 fps either way
        let _ = unsafe { libc::poll(&mut pfd, 1, 16) };
        // dispatch_pending only dispatches already-read events, so push our
        // writes (surface commits) explicitly every frame
        if let Err(e) = event_queue.flush() {
            eprintln!("wlpaper: flush: {e}");
            break;
        }
        if pfd.revents & libc::POLLIN != 0 {
            // fd readable: flush + read + dispatch; returns without blocking
            // when prepare_read finds nothing pending
            if let Err(e) = event_queue.blocking_dispatch(&mut app) {
                eprintln!("wlpaper: wayland error: {e}");
                break;
            }
        }
        app.tick();
    }
}
