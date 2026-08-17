//! Config: layered TOML file + CLI flags.
//!
//! Precedence: built-in defaults < config file < CLI flags. The config file
//! is TOML, by default at `$XDG_CONFIG_HOME/wlpaper/config.toml`
//! (`~/.config/wlpaper/config.toml`), overridable with `--config`.

use std::env;
use std::path::PathBuf;
use std::process::exit;

use serde::Deserialize;

use crate::cursor::Backend;

/// Fully resolved settings the app runs with.
pub struct Config {
    pub image: PathBuf,
    /// Blur enabled; flipped at runtime by SIGUSR1.
    pub blur: bool,
    pub blur_px: u32,
    pub parallax: f64,
    pub dim: f32,
    pub render_scale: u32,
    pub cursor: Backend,
    pub wl_find_cursor: Option<PathBuf>,
    pub poll_hz: u32,
}

impl Config {
    fn defaults() -> Config {
        Config {
            image: PathBuf::new(),
            blur: true,
            blur_px: 15,
            parallax: 0.03,
            dim: 0.0,
            render_scale: 3,
            cursor: Backend::Auto,
            wl_find_cursor: None,
            poll_hz: 60,
        }
    }

    /// Resolve the wl-find-cursor binary: config/CLI path, then PATH, then
    /// the checkout in $HOME/wl-find-cursor.
    pub fn wl_find_cursor_path(&self) -> PathBuf {
        if let Some(p) = &self.wl_find_cursor {
            return p.clone();
        }
        if let Some(p) = find_in_path("wl-find-cursor") {
            return p;
        }
        let home = env::var("HOME").unwrap_or_default();
        PathBuf::from(home).join("wl-find-cursor/wl-find-cursor")
    }
}

/// Partial settings from one source (config file or CLI). Every key is
/// optional, so a partial file or a bare `--dim 0.3` invocation is valid.
#[derive(Deserialize, Default)]
struct Overrides {
    config_path: Option<PathBuf>, // CLI only
    image: Option<PathBuf>,
    blur: Option<bool>,
    blur_px: Option<u32>,
    parallax: Option<f64>,
    dim: Option<f64>,
    scale: Option<u32>,
    cursor: Option<String>,
    wl_find_cursor: Option<PathBuf>,
    poll_hz: Option<u32>,
}

/// Read the config file and the CLI, and merge: defaults < file < CLI.
/// Returns the resolved config and the config file path that was used.
pub fn load() -> Result<(Config, PathBuf), String> {
    let mut cli = Overrides::default();
    parse_cli(&mut cli)?;

    let path = cli.config_path.clone().unwrap_or_else(default_config_path);
    let file = match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str::<Overrides>(&text)
            .map_err(|e| format!("bad config {}: {e}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Overrides::default(),
        Err(e) => return Err(format!("cannot read config {}: {e}", path.display())),
    };

    // CLI flags override the file
    let image = cli.image.or(file.image);
    let blur = cli.blur.or(file.blur);
    let blur_px = cli.blur_px.or(file.blur_px);
    let parallax = cli.parallax.or(file.parallax);
    let dim = cli.dim.or(file.dim);
    let scale = cli.scale.or(file.scale);
    let cursor = cli.cursor.or(file.cursor);
    let wl_find_cursor = cli.wl_find_cursor.or(file.wl_find_cursor);
    let poll_hz = cli.poll_hz.or(file.poll_hz);

    let mut cfg = Config::defaults();
    if let Some(v) = image {
        cfg.image = v;
    }
    if let Some(v) = blur {
        cfg.blur = v;
    }
    if let Some(v) = blur_px {
        cfg.blur_px = v;
    }
    if let Some(v) = parallax {
        cfg.parallax = v;
    }
    if let Some(v) = dim {
        cfg.dim = v as f32;
    }
    if let Some(v) = scale {
        cfg.render_scale = v;
    }
    if let Some(v) = cursor {
        cfg.cursor = parse_cursor(&v)?;
    }
    if let Some(v) = wl_find_cursor {
        cfg.wl_find_cursor = Some(v);
    }
    if let Some(v) = poll_hz {
        cfg.poll_hz = v;
    }
    if cfg.image.as_os_str().is_empty() {
        return Err("no image given (CLI path or config `image`)".into());
    }
    Ok((cfg, path))
}

fn parse_cli(cli: &mut Overrides) -> Result<(), String> {
    let mut args = env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => {
                usage();
                exit(0);
            }
            "--config" => {
                let v = args.next().ok_or("--config needs a value")?;
                cli.config_path = Some(PathBuf::from(v));
            }
            "--no-blur" => cli.blur = Some(false),
            "--blur" => {
                let v = args.next().ok_or("--blur needs a value")?;
                cli.blur_px = Some(v.parse().map_err(|_| format!("bad --blur value: {v}"))?);
            }
            "--parallax" => {
                let v = args.next().ok_or("--parallax needs a value")?;
                cli.parallax = Some(v.parse().map_err(|_| format!("bad --parallax value: {v}"))?);
            }
            "--dim" => {
                let v = args.next().ok_or("--dim needs a value")?;
                cli.dim = Some(v.parse().map_err(|_| format!("bad --dim value: {v}"))?);
            }
            "--scale" => {
                let v = args.next().ok_or("--scale needs a value")?;
                cli.scale = Some(v.parse().map_err(|_| format!("bad --scale value: {v}"))?);
            }
            "--cursor" => {
                let v = args.next().ok_or("--cursor needs a value")?;
                cli.cursor = Some(v);
            }
            "--wl-find-cursor" => {
                let v = args.next().ok_or("--wl-find-cursor needs a path")?;
                cli.wl_find_cursor = Some(PathBuf::from(v));
            }
            "--poll-hz" => {
                let v = args.next().ok_or("--poll-hz needs a value")?;
                cli.poll_hz = Some(v.parse().map_err(|_| format!("bad --poll-hz value: {v}"))?);
            }
            _ if a.starts_with('-') => return Err(format!("unknown option: {a}")),
            _ => {
                if cli.image.is_some() {
                    return Err("only one image may be given".into());
                }
                cli.image = Some(PathBuf::from(a));
            }
        }
    }
    Ok(())
}

fn parse_cursor(v: &str) -> Result<Backend, String> {
    match v {
        "auto" => Ok(Backend::Auto),
        "hyprctl" => Ok(Backend::Hyprctl),
        "wl-find-cursor" => Ok(Backend::WlFindCursor),
        _ => Err(format!("unknown cursor backend: {v}")),
    }
}

fn default_config_path() -> PathBuf {
    if let Ok(x) = env::var("XDG_CONFIG_HOME") {
        return PathBuf::from(x).join("wlpaper/config.toml");
    }
    let home = env::var("HOME").unwrap_or_default();
    PathBuf::from(home).join(".config/wlpaper/config.toml")
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    env::var_os("PATH").and_then(|paths| {
        env::split_paths(&paths).map(|d| d.join(name)).find(|c| c.is_file())
    })
}

pub fn usage() {
    eprintln!(
        "\
wlpaper — osu!-style blurred parallax wallpaper for Wayland

USAGE:
    wlpaper [image] [OPTIONS]

CONFIG:
    Settings are layered: defaults < config file < CLI flags. The config
    file is TOML (default ~/.config/wlpaper/config.toml); keys:
    image, blur (true|false), blur_px, parallax, dim, scale, cursor,
    poll_hz, wl_find_cursor. Send SIGUSR1 to the process to toggle blur
    at runtime.

OPTIONS:
    --config <path>        config file (default ~/.config/wlpaper/config.toml)
    --blur <px>            blur radius on screen (default 15)
    --no-blur              start sharp (config blur = false)
    --parallax <factor>    background shift as a fraction of the cursor's
                           distance from screen center; osu! uses ~0.03
                           (default 0.03)
    --dim <0..1>           darken the wallpaper (default 0 = no dim)
    --scale <n>            render at 1/n resolution before blurring
                           (default 3; lower = sharper, costlier)
    --cursor <backend>     auto | hyprctl | wl-find-cursor (default auto)
    --wl-find-cursor <p>   path to the wl-find-cursor binary
    --poll-hz <n>          hyprctl cursor poll rate (default 60)
    -h, --help             show this help"
    );
}
