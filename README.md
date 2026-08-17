# wlpaper

osu!-style blurred, parallax wallpaper for Wayland. The background drifts
slightly **with** your cursor — exactly like the menu background in osu!.

Built on `wlr-layer-shell` (background layer) + `wl_shm` + `wp_viewporter`, so
the whole effect runs with **zero per-frame GPU/CPU pixel work**: the blurred
world is rendered once into a shared-memory buffer, and every cursor move just
changes `wp_viewport.set_source` — the compositor does the rest.

```
wlpaper [image] [OPTIONS]    # image may come from the config file
```

| option | meaning | default |
| --- | --- | --- |
| `--blur <px>` | blur radius on screen | 15 |
| `--no-blur` | start sharp (same as `blur = false` in config) | — |
| `--config <path>` | config file (TOML) | `~/.config/wlpaper/config.toml` |
| `--parallax <factor>` | shift = factor × cursor distance from center | 0.03 (osu!-like) |
| `--dim <0..1>` | darken the wallpaper (0 = off) | 0 |
| `--scale <n>` | render at 1/n resolution before blurring | 3 |
| `--cursor <backend>` | `auto` / `hyprctl` / `wl-find-cursor` | auto |
| `--wl-find-cursor <p>` | path to the wl-find-cursor binary | `~/wl-find-cursor/wl-find-cursor` |
| `--poll-hz <n>` | hyprctl cursor poll rate | 60 |

## Config file

Settings layer as *defaults < config file < CLI flags*. Without `--config`,
the file is read from `$XDG_CONFIG_HOME/wlpaper/config.toml` (default
`~/.config/wlpaper/config.toml`); a missing file just means defaults.

```toml
# ~/.config/wlpaper/config.toml
image = "/home/you/Pictures/wallpaper.jpg"   # optional; can stay CLI-only
blur = true          # start blurred; false = sharp
blur_px = 15         # blur radius on screen
parallax = 0.03      # shift = factor × cursor distance from center
dim = 0.0            # darken (0..1, 0 = off)
scale = 3            # render at 1/n resolution before blurring
cursor = "auto"      # auto | hyprctl | wl-find-cursor
poll_hz = 60         # hyprctl cursor poll rate
```

With `image` in the file, `wlpaper` starts with no arguments.

## How it works

1. The image is cover-fit into a low-resolution "world" buffer that is
   oversized by a margin on every side (margin = max parallax offset + blur
   radius), then blurred with a separable gaussian (when blur is enabled)
   and optionally dimmed. This happens **once** per resize.
2. The world is attached as a `wl_shm` ARGB8888 buffer.
3. Per cursor move, the app computes a smoothed offset (exponential, ~120 ms
   time constant) and calls `wp_viewport.set_source` + `set_destination` with
   that offset, then commits. The compositor scales the requested world
   region onto the full screen for free — no pixels are touched on the CPU.

## Cursor backends

- **hyprctl** (default on Hyprland): polls `hyprctl cursorpos` at 60 Hz.
  Continuous updates even with a stationary cursor.
- **wl-find-cursor**: spawns `wl-find-cursor -p` (a tiny C tool that creates a
  fullscreen overlay and prints the pointer position when it enters). Motion-
  gated: it only fires while the cursor is actually moving, which suits the
  effect anyway. `--cursor auto` picks hyprctl if available, else
  wl-find-cursor.

## Usage

```sh
wlpaper ~/Pictures/wallpaper.jpg --parallax 0.05 --dim 0.2
```

Launch it in your Hyprland config (`exec-once`) instead of swaybg/hyprpaper.
Stop it with `pkill -x wlpaper`.

## Toggling blur at runtime

SIGUSR1 flips blur on/off without restarting:

```sh
kill -USR1 $(pidof wlpaper)
```

The flip lasts for the session; the config file sets the default for the
next start. Bind it to a key, e.g. in Hyprland:

```
bind = , F9, exec, kill -USR1 $(pidof wlpaper)
```

## Requirements

- a compositor implementing `wlr-layer-shell` + `wp_viewporter`
  (Hyprland, sway, River, …)
- `hyprctl` (for the hyprctl backend) or `wl-find-cursor` (for the other)

## Notes

- `wp_viewport` source rect is in buffer pixels, destination in logical
  pixels; 1 world pixel appears at `scale` logical pixels — which is exactly
  the soft, upscaled look osu! uses for its menu backgrounds.
- The buffer's alpha is written as ARGB (R/B swapped from the internal RGBA
  world), matching `wl_shm::Format::Argb8888` on little-endian.

## License

[GPL-3.0-or-later](LICENSE) — GNU General Public License v3.0 or later.

## Credits

The mouse/cursor movement handling is adapted from the source code of
[osu!](https://github.com/ppy/osu) (the parallax menu-background behavior,
smoothing and offset math) and of
[wl-find-cursor](https://github.com/cjacker/wl-find-cursor) (the cursor
position tracking via the fullscreen-overlay + pointer-enter technique).
