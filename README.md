# Doppler

A native Mac app for live NEXRAD radar and National Weather Service warnings, built with
[Rune](https://github.com/anomalyco/rune).

## Run it

```sh
cargo run --release
```

Build `target/bundle/Doppler.app`:

```sh
tools/mac-app.sh
```

To release, set the version in `Cargo.toml`, push to `main`, then push a matching tag such as
`v0.1.0`. GitHub signs, notarizes and publishes the app.

## Use it

| Do this | To |
| --- | --- |
| Drag, or scroll with two fingers | Pan |
| Pinch, turn a mouse wheel, or hold ⌘ and scroll | Zoom |
| Click a dot, or press ⌘K | Change radar, or jump to a favorite |
| Click the star, or press F | Show favorite locations |
| ⌘D | Save this view as a favorite |
| ↑, ↓, then Enter | Move through favorites, or choose Save this view |
| Enter, while naming a favorite | Save it |
| Delete, in the favorites menu | Remove the highlighted favorite, after confirming. ←/→ choose Cancel or Delete |
| Esc | Leave the name or delete prompt, or close favorites |
| Click a warning | Read it |
| 1, 2, 3, 4 | Reflectivity, velocity, storm-relative velocity, correlation coefficient |
| Space | Play or pause the past hour |
| ←, → | Step back or forward one scan |
| ↑, ↓ | Go to a higher or lower tilt |
| D | Dealias velocity, or show it as measured |
| L | Go to your location |
| M | Measure: click two points, or drag from one to the other. Drag an end to move it, Esc to clear |
| N, or zoom out | Show the whole country. Zoom in anywhere to return to live radar |
| S | Smooth, or show raw bins |
| W | Show the warnings list |
| T | Switch between dark and light |
| 0, +, − | Recenter, zoom in, zoom out |

## How it works

- `feed.rs` follows one site's Level II chunks in NOAA's public bucket. New radials land in the
  sweep a few seconds after the radar scans them. A second thread fetches the past hour at the tilt
  in view.
- `sweep.rs` assembles each pass at each tilt into one byte per gate.
- `dealias.rs` unfolds velocities that wrapped at the radar's limit.
- `gpu.rs` and `map.wgsl` upload that grid once. The shader finds each pixel's range and azimuth, so
  panning, zooming and smoothing never touch the data again.
- `mosaic.rs` fetches NOAA's national MRMS mosaic every two minutes while it's on show, and its past
  hour.
- `alerts.rs` polls `api.weather.gov` every 20 seconds for tornado and severe
  thunderstorm warnings.
- `location.rs` asks macOS where you are, only when you choose to go there.
- `favorites.rs` keeps named views, and the radar that belongs with each.
- `ui.rs` lays out the controls and city names.
- `theme.rs` holds the dark and light colours of the controls and the map.

Storm-relative velocity takes off the motion given in the selected or nearest warning. Without one it
uses the wind the radar measures between 1 and 6 km up, and says so.

Finding your location needs the bundled app: macOS doesn't offer it to one run with `cargo run`.

`tools/build_basemap.py` rebuilds the map in `assets/` from US Census and Natural Earth data, both in
the public domain.

## Website

`web/` is the landing page, built with Nuxt.

```sh
cd web
pnpm install
pnpm dev
```

`pnpm generate` writes a static site to `web/.output/public`.

Do not rely on Doppler as your only source of warnings.
