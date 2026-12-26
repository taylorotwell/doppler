//! The interface over the map: the radar's name, the warnings, and one bar of controls.

use rune::tok::TextStyle;
use rune::{Anim, Color, Cursor, Cx, El, LineCap, ScrollSpec, Shape, Transition, Tx, canvas, col, effect, el, row, spacer, text, text_input};

use crate::alerts::{Kind, Warning};
use crate::favorites::{self, Favorite};
use crate::geo::{self, PLACES, RANGE_M, Site};
use crate::palette::{Moment, Product};
use crate::theme::Theme;
use crate::{Choice, History, Link, Motion, State, gpu};

const TITLE: TextStyle = TextStyle::new(13.5, 600.0);
const BODY: TextStyle = TextStyle::new(13.0, 450.0);
const STRONG: TextStyle = TextStyle::new(13.0, 550.0);
const SMALL: TextStyle = TextStyle::new(11.5, 450.0).features("\"tnum\"");
const CONTROL: TextStyle = TextStyle::new(11.0, 550.0);
const CLOCK: TextStyle = TextStyle::new(12.0, 550.0).features("\"tnum\"");
const VALUE: TextStyle = TextStyle::new(13.5, 600.0).features("\"tnum\"");
const TICK: TextStyle = TextStyle::new(10.0, 500.0).features("\"tnum\"");

const MARGIN: f32 = 14.0;
pub const PANEL_W: f32 = 320.0;
const DOCK_W: f32 = 728.0;
const DOCK_H: f32 = 76.0;
const DOCK_PAD: f32 = 8.0;
const LEGEND_W: f32 = 190.0;

fn rgb([r, g, b]: [u8; 3]) -> Color {
    Color::srgb((r as u32) << 16 | (g as u32) << 8 | b as u32)
}

/// The surface every control sits on.
fn glass(t: Theme, content: El) -> El {
    content.fill(t.surface().alpha(0.78)).backdrop_blur(22.0).border(1.0, t.tint(0.08)).radius(13.0).shadow(8.0, 28.0, t.shadow())
}

/// Keeps drags, scrolls and hovers on a surface from reaching the map under it.
fn solid(surface: El) -> El {
    surface.on_drag(|_: &mut State, _, _| {}).on_pointer_move_local(|s: &mut State, _, _| (s.pointer, s.hovered_site) = (None, None))
}

fn dot(size: f32, color: Color) -> El {
    el().size(size, size).radius(size / 2.0).fill(color)
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = s.theme;
    let mut root = el().w_full().h_full().fill(t.water()).child(map(s)).child(labels(s)).child(measure_pill(s));
    root = root.child(top_bar(s, cx)).child(dock(s));
    if s.list_open {
        root = root.child(warning_panel(s));
    }
    if let Some(notice) = s.notice() {
        root = root.child(notice_pill(t, notice));
    }
    if s.picker.is_some() {
        root = root.child(picker(s, cx));
    }
    if s.favorites_panel.is_some() {
        root = root.child(favorites_panel(s, cx));
    }
    root
}

// ---- the map

fn map(s: &State) -> El {
    let cursor = match (s.measuring_cursor(), s.hovered_site) {
        (Some(cursor), _) => cursor,
        (None, Some(_)) => Cursor::Pointer,
        (None, None) => Cursor::Default,
    };
    effect(gpu::MAP)
        .key("map")
        .label("Radar map")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .cursor(cursor)
        .on_layout(State::on_resize)
        .on_drag(State::on_drag)
        .on_wheel(State::on_wheel)
        .on_magnify(State::on_magnify)
        .on_pointer_move_local(State::on_pointer)
        .on_hover_change(|s: &mut State, inside, _: &mut Tx| {
            if !inside {
                (s.pointer, s.hovered_site) = (None, None);
            }
        })
}

/// City names, largest first, each placed only where it clears the ones before it.
fn labels(s: &State) -> El {
    let t = s.theme;
    const MOST: usize = 42;
    let mut layer = el().key("labels").absolute(0.0, 0.0).w_full().h_full().inert();
    let mut taken: Vec<[f32; 4]> = Vec::with_capacity(MOST);
    let label = |at: [f32; 2], size: f32, name: &str, color: Color, key: String| {
        text(name.to_owned())
            .key(key)
            .font(TextStyle::new(size, 550.0).tracking(0.1))
            .color(color)
            .text_stroke(1.6, t.name_halo())
            .absolute(at[0].round(), at[1].round())
            .frame_motion(Anim::INSTANT)
            .transition(Transition::none())
    };
    if let Some(site) = s.hovered_site {
        let [x, y] = s.camera.project(site.at, s.size);
        let name = format!("{}  {}", site.id, site.name);
        taken.push([x, y - 10.0, x + 20.0 + name.len() as f32 * 7.0, y + 10.0]);
        layer = layer.child(label([x + 11.0, y - 8.5], 12.5, &name, t.ink(), "hovered-site".into()));
    }
    // Names keep out from behind the top bar, where only pieces of them would show.
    taken.push([0.0, 0.0, 520.0, 44.0]);
    // Names keep off the ends of a measurement.
    for end in s.measured().into_iter().flat_map(|(from, to)| [from, to]) {
        let [x, y] = s.camera.project(end, s.size);
        taken.push([x - 9.0, y - 9.0, x + 9.0, y + 9.0]);
    }
    // Smaller towns earn a name as the map gets closer.
    let least = (2.6e6 / ((s.camera.zoom - 12.6) * 1.9).exp2()) as u32;
    for (i, place) in PLACES.iter().enumerate().take_while(|(_, p)| p.population >= least) {
        let [x, y] = s.camera.project(place.at, s.size);
        if x < -80.0 || y < -20.0 || x > s.size[0] + 80.0 || y > s.size[1] + 20.0 {
            continue;
        }
        let size = match place.population {
            1_000_000.. => 13.0,
            200_000.. => 12.0,
            _ => 11.0,
        };
        let half = place.name.chars().count() as f32 * size * 0.29;
        let rect = [x - half - 16.0, y - size - 5.0, x + half + 16.0, y + size + 5.0];
        if taken.iter().any(|t| rect[0] < t[2] && rect[2] > t[0] && rect[1] < t[3] && rect[3] > t[1]) {
            continue;
        }
        taken.push(rect);
        let color = if place.population >= 200_000 { t.ink().alpha(0.94) } else { t.ink().alpha(0.76) };
        layer = layer.child(label([x - half, y - size * 0.68], size, place.name, color, format!("place-{i}")));
        if taken.len() == MOST {
            break;
        }
    }
    layer
}

/// How far apart the measured points are, beside the second one and clear of the line.
fn measure_pill(s: &State) -> El {
    const W: f32 = 220.0;
    const H: f32 = 44.0;
    const CLEAR: f32 = 14.0;
    let (t, layer) = (s.theme, el().key("measured").inert());
    let Some((from, to)) = s.measured() else { return layer };
    let ([_, from_y], [x, y]) = (s.camera.project(from, s.size), s.camera.project(to, s.size));
    let (metres, bearing) = geo::distance_bearing(from, to);
    if metres < 1.0 || !(0.0..s.size[0]).contains(&x) || !(0.0..s.size[1]).contains(&y) {
        return layer;
    }
    let mut detail = format!("{} {:.0}\u{b0}", geo::compass(bearing), bearing.round() % 360.0);
    if let Some(feet) = beam_feet(s, to) {
        detail += &format!(" \u{b7} Beam {} ft", round_feet(feet));
    }
    let top = if y >= from_y { y + CLEAR } else { y - CLEAR - H };
    let top = top.clamp(56.0, (s.size[1] - DOCK_H - 2.0 * MARGIN - H).max(56.0));
    let left = (x - W / 2.0).clamp(0.0, (s.size[0] - W).max(0.0));
    let words = col()
        .role("status")
        .h(H)
        .px(12.0)
        .items_center()
        .justify_center()
        .child(text(miles(metres)).font(VALUE).color(t.ink()))
        .child(text(detail).font(SMALL).color(t.soft()));
    let place = row().w(W).justify_center().child(glass(t, words).radius(12.0));
    layer.absolute(left.round(), top.round()).frame_motion(Anim::INSTANT).child(place)
}

fn miles(metres: f64) -> String {
    match metres / 1609.344 {
        near @ ..10.0 => format!("{near:.1} mi"),
        far => format!("{} mi", thousands(far.round() as i64)),
    }
}

// ---- the top bar

/// Where the bar's content starts, clear of the window's own buttons.
fn lead(cx: &Cx<State>) -> f32 {
    cx.titlebar_inset().max(0.0) + MARGIN
}

fn top_bar(s: &State, cx: &mut Cx<State>) -> El {
    row()
        .key("top")
        .absolute(0.0, 0.0)
        .w_full()
        .h(52.0)
        .pl(lead(cx))
        .pr(MARGIN)
        .items_center()
        .window_drag()
        .gap(8.0)
        .child(site_button(s))
        .child(locate_button(s))
        .child(national_button(s))
        .child(favorites_button(s))
        .child(measure_button(s))
        .child(theme_button(s))
        .child(spacer())
        .child(warning_button(s))
}

fn site_button(s: &State) -> El {
    let t = s.theme;
    let (color, status) = match (s.shown_link(), s.age()) {
        (Link::Connecting, _) => (Color::srgb(0x7c8698), "Connecting".to_owned()),
        (Link::Offline, _) => (t.amber(), "No signal".to_owned()),
        (Link::Live, Some(age)) if s.is_live() => (t.live(), ago(age)),
        (Link::Live, age) => (t.amber(), age.map_or_else(|| "No echoes yet".to_owned(), ago)),
    };
    let (name, detail) = if s.national { ("United States", "All radars") } else { (s.site.name, s.site.id) };
    let button = row()
        .key("site")
        .role("button")
        .label(format!("{name}, {status}. Change radar"))
        .h(34.0)
        .px(13.0)
        .gap(9.0)
        .items_center()
        .child(dot(7.0, color))
        .child(text(name).font(TITLE).color(t.ink()))
        .child(text(detail).font(SMALL).color(t.soft()))
        .child(el().w(1.0).h(13.0).fill(t.tint(0.12)))
        .child(text(status).font(SMALL).color(t.soft()))
        .child(chevron(t))
        .hover(t.tint(0.05))
        .press(t.tint(0.09))
        .focusable(true)
        .on_press(|s: &mut State, tx: &mut Tx| {
            s.favorites_panel = None;
            if s.picker.is_some() { s.picker = None } else { s.open_picker(tx) }
        });
    glass(t, button).radius(17.0)
}

fn locate_button(s: &State) -> El {
    let t = s.theme;
    let color = if s.here.is_some() { t.accent() } else { t.ink() };
    let arrow = Shape::new().fill(vec![[12.7, 1.3], [8.1, 12.9], [6.5, 7.5], [1.1, 5.9]], if s.locating { t.soft() } else { color });
    round_button(t, "locate", if s.locating { "Finding your location" } else { "Go to my location" }, arrow, |s, _| s.locate())
}

/// A globe: out to the whole country, and back.
fn national_button(s: &State) -> El {
    let globe = "M7 1A6 6 0 1 1 7 13A6 6 0 1 1 7 1ZM7 1A2.7 6 0 1 1 7 13A2.7 6 0 1 1 7 1ZM1 7H13";
    let name = if s.national { "Back to the radar" } else { "Show the whole country" };
    round_button(s.theme, "national", name, icon(s.theme, globe, s.national), |s, _| s.toggle_national())
}

/// Two points and the line between them.
fn measure_button(s: &State) -> El {
    let on = s.measure.is_some();
    let points = "M2.9 9.3A1.8 1.8 0 1 1 2.9 12.9A1.8 1.8 0 1 1 2.9 9.3ZM11.1 1.1A1.8 1.8 0 1 1 11.1 4.7A1.8 1.8 0 1 1 11.1 1.1ZM4.6 9.4L9.4 4.6";
    round_button(s.theme, "measure", if on { "Stop measuring" } else { "Measure a distance" }, icon(s.theme, points, on), |s, _| s.toggle_measure())
}

/// A sun or a moon: the look a press changes to.
fn theme_button(s: &State) -> El {
    let (name, path) = match s.theme {
        Theme::Dark => ("Use the light map", "M7 4.4A2.6 2.6 0 1 1 7 9.6A2.6 2.6 0 1 1 7 4.4ZM7 0.8V1.9M7 12.1V13.2M0.8 7H1.9M12.1 7H13.2M2.6 2.6L3.4 3.4M10.6 10.6L11.4 11.4M2.6 11.4L3.4 10.6M10.6 3.4L11.4 2.6"),
        Theme::Light => ("Use the dark map", "M12.2 8.6A5.6 5.6 0 1 1 5.4 1.8A4.4 4.4 0 0 0 12.2 8.6Z"),
    };
    round_button(s.theme, "theme", name, icon(s.theme, path, false), State::toggle_theme)
}

fn icon(t: Theme, path: &str, on: bool) -> Shape {
    Shape::new().stroke_svg(path, 1.2, LineCap::Round, if on { t.accent() } else { t.ink() })
}

fn round_button(t: Theme, key: &'static str, name: &'static str, icon: Shape, press: fn(&mut State, &mut Tx)) -> El {
    let button = row()
        .key(key)
        .role("button")
        .label(name)
        .help(name)
        .size(34.0, 34.0)
        .items_center()
        .justify_center()
        .hover(t.tint(0.05))
        .press(t.tint(0.09))
        .focusable(true)
        .on_press(move |s: &mut State, tx: &mut Tx| press(s, tx))
        .child(canvas(icon).size(14.0, 14.0));
    glass(t, button).radius(17.0)
}

/// A star: saved places, and a way back to them.
fn favorites_button(s: &State) -> El {
    let saved = s.favorites.iter().any(|f| f.showing(s.camera, s.national));
    let open = s.favorites_panel.is_some();
    let star = "M7 1.15 8.55 5.05 12.75 5.2 9.45 7.85 10.55 11.9 7 9.55 3.45 11.9 4.55 7.85 1.25 5.2 5.45 5.05Z";
    let name = if open { "Hide favorites" } else { "Favorite locations" };
    round_button(s.theme, "favorites", name, icon(s.theme, star, saved || open), |s, tx| s.toggle_favorites(tx))
}

fn notice_pill(t: Theme, notice: &'static str) -> El {
    let pill = glass(t, row().role("status").px(15.0).h(34.0).items_center().child(text(notice).font(BODY).color(t.ink()))).radius(17.0);
    row().key("notice").absolute(0.0, 58.0).w_full().justify_center().inert().child(pill)
}

fn chevron(t: Theme) -> El {
    canvas(Shape::new().stroke(vec![[1.5, 3.0], [4.5, 6.0], [7.5, 3.0]], 1.4, t.soft())).size(9.0, 9.0)
}

fn ago(seconds: i64) -> String {
    match seconds {
        ..60 => format!("{seconds}s ago"),
        60..5400 => format!("{} min ago", seconds / 60),
        _ => format!("{} hr ago", (seconds + 1800) / 3600),
    }
}

fn warning_button(s: &State) -> El {
    let t = s.theme;
    let mut button = row()
        .key("warnings")
        .role("button")
        .h(34.0)
        .px(13.0)
        .gap(11.0)
        .items_center()
        .hover(t.tint(0.05))
        .press(t.tint(0.09))
        .focusable(true)
        .on_press(|s: &mut State| s.list_open = !s.list_open);
    let kinds = [Kind::Tornado, Kind::Severe];
    let counts = kinds.map(|kind| s.warnings.iter().filter(|w| w.kind == kind).count());
    for (kind, count) in kinds.into_iter().zip(counts).filter(|(_, n)| *n > 0) {
        button = button.child(
            row().gap(6.0).items_center().child(dot(7.0, rgb(kind.color()))).child(text(count.to_string()).font(STRONG).color(t.ink())),
        );
    }
    let label = match (s.warnings_link, s.warnings.is_empty()) {
        (Link::Connecting, _) => "Loading warnings",
        (Link::Offline, true) => "Warnings unavailable",
        (Link::Offline, false) => "Warnings not updating",
        (Link::Live, true) => "No warnings",
        (Link::Live, false) => "Warnings",
    };
    let color = if s.warnings_link == Link::Offline { t.amber() } else { t.soft() };
    let [tornado, severe] = counts;
    let spoken = format!("{label}: {tornado} tornado, {severe} severe thunderstorm");
    glass(t, button.label(spoken).child(text(label).font(BODY).color(color))).radius(17.0)
}

// ---- warnings

fn warning_panel(s: &State) -> El {
    let t = s.theme;
    let mut list = col().key("list").w_full().shrink().min_h(0.0).padding(6.0).gap(1.0).scroll(ScrollSpec::default());
    // Never let a lost connection read as an all-clear.
    let note = match (s.warnings_link, s.warnings.is_empty()) {
        (Link::Connecting, _) => Some(("Loading warnings", t.soft())),
        (Link::Offline, _) => Some(("Can\u{2019}t reach the National Weather Service. Trying again.", t.amber())),
        (Link::Live, true) => Some(("No tornado or severe thunderstorm warnings", t.soft())),
        (Link::Live, false) => None,
    };
    if let Some((note, color)) = note {
        list = list.child(text(note).font(BODY).color(color).wrap().w_full().padding(11.0));
    }
    for warning in s.warnings.iter() {
        list = list.child(warning_row(t, warning, Some(&warning.key) == s.selected.as_ref()));
    }
    let panel = solid(glass(t, col().child(list))).key("warning-panel").w(PANEL_W).max_h(s.size[1] - 52.0 - DOCK_H - 2.0 * MARGIN).clip_rounded(13.0);
    el().key("warning-place").absolute((s.size[0] - PANEL_W - MARGIN).max(0.0), 52.0).frame_motion(Anim::INSTANT).child(panel)
}

fn warning_row(t: Theme, w: &Warning, open: bool) -> El {
    let key = w.key.clone();
    let color = rgb(w.kind.color());
    let head = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(text(w.event.clone()).font(STRONG).color(t.ink()).grow(1.0).truncate())
        .child(text(remaining(w)).font(SMALL).color(t.soft()));
    let mut body = col().grow(1.0).shrink().min_w(0.0).gap(3.0).child(head);
    let areas = text(w.areas.clone()).font(SMALL).color(t.soft()).w_full();
    body = body.child(if open { areas.wrap() } else { areas.truncate() });
    if open {
        if !w.tags.is_empty() {
            let mut tags = row().pt(6.0).gap(5.0).flex_wrap();
            for tag in &w.tags {
                tags = tags.child(text(tag.clone()).font(SMALL).color(if t == Theme::Light { t.ink() } else { color }).px(7.0).py(2.5).radius(6.0).fill(color.alpha(if t == Theme::Light { 0.24 } else { 0.13 })));
            }
            body = body.child(tags);
        }
        body = body
            .child(text(w.body.clone()).font(TextStyle::new(12.0, 420.0).lh(18.0)).color(t.prose()).wrap().w_full().pt(7.0))
            .child(text(w.office.clone()).font(SMALL).color(t.soft()).pt(6.0));
    }
    row()
        .key(format!("warning-{}", w.key))
        .role("button")
        .label(format!("{}, {}, {}", w.event, w.areas, remaining(w)))
        .w_full()
        .px(10.0)
        .py(9.0)
        .gap(10.0)
        .radius(9.0)
        .fill(t.tint(if open { 0.06 } else { 0.0 }))
        .hover(t.tint(0.05))
        .focusable(true)
        .on_press(move |s: &mut State| if s.selected.as_ref() == Some(&key) { s.selected = None } else { s.select(&key) })
        .child(el().w(3.0).radius(1.5).fill(color))
        .child(body)
}

fn remaining(w: &Warning) -> String {
    let minutes = (w.expires.as_second() - jiff::Timestamp::now().as_second()).div_euclid(60);
    match minutes {
        ..0 => "Expired".to_owned(),
        0 => "Expiring".to_owned(),
        1..60 => format!("{minutes} min left"),
        _ => {
            let local = w.expires.to_zoned(jiff::tz::TimeZone::system());
            let today = local.date() == jiff::Zoned::now().date();
            format!("Until {}", local.strftime(if today { "%-I:%M %p" } else { "%a %-I %p" }))
        }
    }
}

// ---- the dock

fn dock(s: &State) -> El {
    let t = s.theme;
    let controls = row().w_full().h(34.0).items_center().child(products(s)).child(spacer()).child(legend(s)).child(spacer()).child(readout(s)).child(
        switch(t, "smooth", "Smooth", "Smooth radar bins", s.smooth, |s| s.smooth = !s.smooth),
    );
    let bar = col().key("dock").w(DOCK_W).h(DOCK_H).px(DOCK_PAD).pt(6.0).gap(3.0).child(timeline(s)).child(controls);
    row()
        .key("dock-place")
        .absolute(0.0, (s.size[1] - DOCK_H - MARGIN - 2.0).max(0.0))
        .frame_motion(Anim::INSTANT)
        .w_full()
        .justify_center()
        .child(solid(glass(t, bar).radius(14.0)).key("dock-surface").on_wheel(|_: &mut State, _, _| true))
}

fn switch(t: Theme, key: &'static str, name: &'static str, label: &'static str, on: bool, flip: fn(&mut State)) -> El {
    row()
        .key(key)
        .role("switch")
        .label(label)
        .checked(on)
        .h(24.0)
        .px(8.0)
        .items_center()
        .radius(7.0)
        .fill(t.tint(if on { 0.09 } else { 0.0 }))
        .hover(t.tint(0.04))
        .focusable(true)
        .on_press(move |s: &mut State| flip(s))
        .child(text(name).font(CONTROL).color(if on { t.ink() } else { t.soft() }))
}

/// Play, the past hour, the time on show, and one radar's tilt.
fn timeline(s: &State) -> El {
    let t = s.theme;
    const PLAY_W: f32 = 28.0;
    const TIME_W: f32 = 144.0;
    const TILT_W: f32 = 92.0;
    const UNFOLD_W: f32 = 58.0;
    const GAP: f32 = 10.0;
    let velocity = s.shown_product().moment() == Moment::Velocity;
    let extras = [(velocity, UNFOLD_W), (!s.national, TILT_W)].into_iter().filter(|e| e.0).map(|e| e.1 + GAP).sum::<f32>();
    let track = DOCK_W - 2.0 * DOCK_PAD - PLAY_W - TIME_W - 2.0 * GAP - extras;
    let mut bar = row()
        .key("timeline")
        .w_full()
        .h(28.0)
        .gap(GAP)
        .items_center()
        .child(play_button(s).w(PLAY_W))
        .child(scrubber(s, track))
        .child(shown_time(s).w(TIME_W));
    if velocity {
        bar = bar.child(switch(t, "unfold", "Dealias", "Correct velocities past the radar's limit", s.unfold, |s| s.unfold = !s.unfold).w(UNFOLD_W));
    }
    if s.national { bar } else { bar.child(tilt_stepper(s).w(TILT_W)) }
}

fn play_button(s: &State) -> El {
    let t = s.theme;
    let ready = s.times().len() > 1;
    let color = if ready { t.ink() } else { t.soft().alpha(0.5) };
    let icon = if s.is_playing() {
        Shape::new().rounded_rect([1.5, 1.0, 3.2, 10.0], 1.0, color).rounded_rect([7.3, 1.0, 3.2, 10.0], 1.0, color)
    } else {
        Shape::new().fill(vec![[2.0, 0.8], [11.0, 6.0], [2.0, 11.2]], color)
    };
    row()
        .key("play")
        .role("button")
        .label(if s.is_playing() { "Pause" } else { "Play the past hour" })
        .disabled(!ready)
        .h(28.0)
        .items_center()
        .justify_center()
        .radius(8.0)
        .hover(t.tint(0.06))
        .press(t.tint(0.1))
        .focusable(true)
        .on_press(|s: &mut State, tx: &mut Tx| s.toggle_play(tx))
        .child(canvas(icon).size(12.0, 12.0))
}

/// The past hour, with a mark for each frame. It fills in from the right as they load.
fn scrubber(s: &State, width: f32) -> El {
    let t = s.theme;
    const INSET: f32 = 7.0;
    let span = width - 2.0 * INSET;
    let place = |along: f32| INSET + along.clamp(0.0, 1.0) * span;
    let times = s.times();
    let count = times.len();
    let shown = s.shown_ms().map_or(1.0, |ms| s.along(ms));
    let mut track = el()
        .key("scrubber")
        .role("slider")
        .label("Time")
        .range_value(s.frame_index() as f64, 0.0, count.saturating_sub(1) as f64)
        .w(width)
        .h(28.0)
        .radius(8.0)
        .focusable(true)
        .on_step(|s: &mut State, by, _| s.step(by))
        .on_drag(|s: &mut State, d, tx| {
            tx.instant();
            s.scrub((d.x - INSET) / (d.w - 2.0 * INSET));
        });
    let note = match s.history() {
        History::Failed => Some(("Past scans unavailable. Trying again.", t.amber())),
        History::Loading => Some(("Loading the past hour", t.soft())),
        History::Complete => None,
    };
    track = match note.filter(|_| count < 2) {
        Some((note, color)) => track.child(text(note).font(SMALL).color(color).absolute(INSET, 6.5).inert()),
        None => track.child(el().absolute(INSET, 12.5).w(span).h(3.0).radius(1.5).fill(t.tint(0.09)).inert()),
    };
    for ms in times {
        let x = place(s.along(ms));
        let mark = el().key(format!("mark-{ms}")).absolute(x - 1.0, 10.0).w(2.0).h(8.0).radius(1.0);
        track = track.child(mark.fill(t.tint(0.38)).frame_motion(Anim::INSTANT).inert());
    }
    if count > 0 {
        let knob = el().key("knob").absolute(place(shown) - 5.5, 8.5).size(11.0, 11.0).radius(5.5).fill(t.ink());
        track = track.child(knob.outline(2.0, 0.0, t.surface()).frame_motion(Anim::INSTANT).inert());
    }
    track
}

/// When the frame on show began. Press it to return to the newest.
fn shown_time(s: &State) -> El {
    let t = s.theme;
    let Some(ms) = s.shown_ms() else { return el() };
    let time = jiff::Timestamp::from_millisecond(ms).unwrap_or_default();
    let clock = time.to_zoned(jiff::tz::TimeZone::system()).strftime("%-I:%M %p").to_string();
    let (color, note) = match (s.at_newest(), s.is_live()) {
        (true, true) => (t.live(), "Live".to_owned()),
        (true, false) => (t.amber(), "Latest".to_owned()),
        (false, _) => (t.amber(), ago((jiff::Timestamp::now().as_second() - time.as_second()).max(0))),
    };
    row()
        .key("time")
        .role("button")
        .label(format!("Showing {clock}, {note}. Return to the newest scan"))
        .h(28.0)
        .px(8.0)
        .gap(8.0)
        .items_center()
        .radius(8.0)
        .hover(t.tint(if s.at_newest() { 0.0 } else { 0.05 }))
        .focusable(true)
        .on_press(State::show_newest)
        .child(text(clock).font(CLOCK).color(t.ink()))
        .child(text(note).font(SMALL).color(color))
}

fn tilt_stepper(s: &State) -> El {
    let t = s.theme;
    let index = s.tilt_index();
    let (up, down) = (index.is_some_and(|i| i + 1 < s.tilts.len()), index.is_some_and(|i| i > 0));
    let arrow = |key: &'static str, label: &'static str, on: bool, points: Vec<[f32; 2]>, by: i32| {
        let color = if on { t.ink() } else { t.soft().alpha(0.35) };
        row()
            .key(key)
            .role("button")
            .label(label)
            .disabled(!on)
            .size(24.0, 20.0)
            .items_center()
            .justify_center()
            .radius(6.5)
            .hover(t.tint(if on { 0.07 } else { 0.0 }))
            .focusable(true)
            .on_press(move |s: &mut State| s.step_tilt(by))
            .child(canvas(Shape::new().stroke(points, 1.6, color)).size(10.0, 10.0))
    };
    row()
        .key("tilt")
        .role("group")
        .label(format!("Tilt {:.1} degrees", s.tilt))
        .h(24.0)
        .px(2.0)
        .items_center()
        .radius(7.0)
        .fill(t.tint(0.05))
        .child(arrow("tilt-down", "Lower tilt", down, vec![[1.5, 3.5], [5.0, 7.0], [8.5, 3.5]], -1))
        .child(row().grow(1.0).justify_center().child(text(format!("{:.1}\u{b0}", s.tilt)).font(CLOCK).color(t.ink())))
        .child(arrow("tilt-up", "Higher tilt", up, vec![[1.5, 6.5], [5.0, 3.0], [8.5, 6.5]], 1))
}

fn products(s: &State) -> El {
    let t = s.theme;
    let mut group = row().key("products").role("radiogroup").label("Product").padding(2.5).radius(8.0).fill(t.tint(0.05));
    for product in Product::ALL {
        let on = s.shown_product() == product;
        group = group.child(
            row()
                .key(product.name())
                .role("radio")
                .label(product.name())
                .checked(on)
                .h(23.0)
                .px(8.0)
                .items_center()
                .radius(6.0)
                .fill(if on { t.chosen() } else { t.tint(0.0) })
                .hover(t.tint(if on { 0.0 } else { 0.04 }))
                .focusable(true)
                .on_press(move |s: &mut State| s.choose(product))
                .child(text(product.name()).font(CONTROL).color(if on { t.ink() } else { t.soft() })),
        );
    }
    group
}

fn legend(s: &State) -> El {
    let t = s.theme;
    const STEPS: usize = 84;
    let product = s.shown_product();
    let (lo, hi) = product.range();
    let place = |value: f32| ((value - lo) / (hi - lo)).clamp(0.0, 1.0) * LEGEND_W;
    let mut bar = row().key("bar").absolute(0.0, 9.0).w(LEGEND_W).h(8.0).clip_rounded(4.0);
    for i in 0..STEPS {
        let [r, g, b, a] = product.color(lo + (i as f32 + 0.5) / STEPS as f32 * (hi - lo));
        bar = bar.child(el().w(LEGEND_W / STEPS as f32).h(8.0).fill(rgb([r, g, b]).alpha(a as f32 / 255.0)));
    }
    let mut scale = el().key("legend").inert().w(LEGEND_W).h(34.0).child(bar);
    for tick in product.ticks() {
        scale = scale.child(
            row()
                .key(format!("tick-{tick}"))
                .absolute(place(*tick) - 15.0, 20.0)
                .w(30.0)
                .justify_center()
                .child(text(tick.to_string()).font(TICK).color(t.soft())),
        );
    }
    let value = match s.national {
        true => national_probe(s).and_then(|p| p.0),
        false => probe(s).and_then(|p| p.value),
    };
    if let Some(value) = value {
        let marker = el().w(3.0).h(16.0).radius(1.5).fill(t.ink()).outline(1.5, 0.0, t.surface());
        scale = scale.child(marker.key("marker").absolute(place(value) - 1.5, 5.0).frame_motion(Anim::INSTANT));
    }
    scale
}

/// What the radar sees under the pointer.
struct Probe {
    value: Option<f32>,
    miles: f64,
    bearing: f64,
    feet: f64,
}

fn probe(s: &State) -> Option<Probe> {
    let at = s.camera.unproject(s.pointer?, s.size);
    let (metres, bearing) = geo::distance_bearing(s.site.at, at);
    let sweep = s.sweep().filter(|_| metres < RANGE_M)?;
    let [east, north] = s.motion_removed();
    let storm = (east as f64 * bearing.to_radians().sin() + north as f64 * bearing.to_radians().cos()) as f32;
    let value = sweep.sample(metres, bearing, s.unfold).map(|v| (v - storm) * s.product.per_unit());
    Some(Probe { value, miles: metres / 1609.344, bearing, feet: beam_feet(s, at)? })
}

/// How high above sea level the beam on show passes over a place, if it reaches there.
fn beam_feet(s: &State, at: geo::Point) -> Option<f64> {
    let metres = geo::distance_bearing(s.site.at, at).0;
    let sweep = s.sweep().filter(|_| !s.national && metres < RANGE_M)?;
    Some((sweep.beam_height_m(metres) + s.site.elevation_m as f64) * 3.280_84)
}

/// The national reflectivity under the pointer, and the nearest city.
fn national_probe(s: &State) -> Option<(Option<f32>, &'static str)> {
    const CITY: u32 = 40_000;
    let (mosaic, at) = (s.mosaic()?, s.camera.unproject(s.pointer?, s.size));
    let away = |p: &geo::Place| (p.at.x - at.x).hypot(p.at.y - at.y);
    let city = PLACES.iter().take_while(|p| p.population >= CITY).min_by(|a, b| away(a).total_cmp(&away(b)))?;
    crate::mosaic::covers(at).then(|| (mosaic.half.sample(at), city.name))
}

fn readout(s: &State) -> El {
    let t = s.theme;
    let echo = |v: Option<f32>| v.map_or_else(|| "No echo".to_owned(), |v| s.shown_product().format(v));
    let (value, detail) = match (probe(s), s.sweep()) {
        _ if s.national => match (national_probe(s), s.mosaic()) {
            (Some((value, city)), _) => (echo(value), format!("Near {city}")),
            (None, Some(_)) => ("dBZ".to_owned(), "All radars".to_owned()),
            (None, None) => ("\u{2013}".to_owned(), "Waiting for radar".to_owned()),
        },
        (Some(p), _) => (
            echo(p.value),
            format!("{:.0} mi {} \u{b7} {} ft", p.miles, geo::compass(p.bearing), round_feet(p.feet)),
        ),
        (None, Some(_)) => (s.product.unit().to_owned(), about(s)),
        (None, None) => ("\u{2013}".to_owned(), "Waiting for radar".to_owned()),
    };
    col()
        .key("readout")
        .w(128.0)
        .gap(1.0)
        .child(text(value).font(VALUE).color(t.ink()))
        .child(text(detail).font(SMALL).color(t.soft()).w_full().truncate())
}

/// What to know about the product on show while the pointer is elsewhere.
fn about(s: &State) -> String {
    match s.product {
        Product::Reflectivity => "Echo strength".to_owned(),
        Product::Velocity => if s.unfold { "Toward / away" } else { "As measured" }.to_owned(),
        Product::StormRelative => {
            let (name, [east, north]) = match s.storm_motion() {
                Some(Motion::Storm(v)) => ("Storm", v),
                Some(Motion::Wind(v)) => ("Wind", v),
                None => return "Motion unknown".to_owned(),
            };
            let toward = (east.atan2(north) as f64).to_degrees().rem_euclid(360.0);
            format!("{name} {} at {:.0} kt", geo::compass(toward), east.hypot(north) * s.product.per_unit())
        }
        Product::Correlation => "Low can mean debris".to_owned(),
    }
}

fn round_feet(feet: f64) -> String {
    thousands((feet / 100.0).round() as i64 * 100)
}

fn thousands(n: i64) -> String {
    if n >= 1000 { format!("{},{:03}", n / 1000, n % 1000) } else { n.to_string() }
}

// ---- the radar picker

fn picker(s: &State, cx: &mut Cx<State>) -> El {
    let t = s.theme;
    let Some(picker) = &s.picker else { return el() };
    let field = text_input(&picker.query, TextStyle::new(14.5, 450.0))
        .key("search")
        .label("Find a radar")
        .placeholder("Find a favorite or radar", t.soft())
        .color(t.ink())
        .w_full()
        .px(14.0)
        .py(12.0)
        .on_edit(|s: &mut State| &mut s.picker.get_or_insert_with(|| crate::Picker { query: Default::default(), index: 0 }).query)
        .on_key(|s: &mut State, e, _: &mut Tx| s.on_picker_key(e));
    let mut rows = col().w_full().padding(6.0).gap(1.0);
    let found = s.choices();
    if found.is_empty() {
        rows = rows.child(text("No favorite or radar by that name").font(BODY).color(t.soft()).px(10.0).py(9.0));
    }
    for (i, choice) in found.into_iter().enumerate() {
        rows = rows.child(match choice {
            Choice::Favorite(index) => picker_favorite_row(s, index, i == picker.index),
            Choice::Radar(site) => site_row(s, site, i == picker.index),
        });
    }
    let panel = glass(t, col().w(PANEL_W).child(field).child(el().w_full().h(1.0).fill(t.tint(0.07))).child(rows))
        .key("picker")
        .clip_rounded(13.0);
    el().key("picker-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .on_press(|s: &mut State| s.picker = None)
        .child(panel.absolute(lead(cx), 52.0).on_press(|_: &mut State| {}))
}

fn site_row(s: &State, site: &'static Site, highlighted: bool) -> El {
    let t = s.theme;
    let miles = geo::distance_bearing(s.camera.center, site.at).0 / 1609.344;
    row()
        .key(format!("site-{}", site.id))
        .role("option")
        .label(format!("{} {}", site.id, site.name))
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(8.0)
        .fill(t.tint(if highlighted { 0.08 } else { 0.0 }))
        .hover(t.tint(0.05))
        .on_press(move |s: &mut State| s.open_site(site))
        .child(text(site.name).font(STRONG).color(t.ink()))
        .child(text(site.id).font(SMALL).color(t.soft()))
        .child(spacer())
        .child(text(format!("{} mi", thousands(miles.round() as i64))).font(SMALL).color(t.soft()))
}

fn picker_favorite_row(s: &State, index: usize, highlighted: bool) -> El {
    let t = s.theme;
    let Some(favorite) = s.favorites.get(index) else { return el() };
    let detail = favorite_detail(favorite);
    row()
        .key(format!("favorite-choice-{index}"))
        .role("option")
        .label(format!("{}, {detail}", favorite.name))
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(8.0)
        .fill(t.tint(if highlighted { 0.08 } else { 0.0 }))
        .hover(t.tint(0.05))
        .on_press(move |s: &mut State| s.open_favorite(index))
        .child(text(favorite.name.clone()).font(STRONG).color(t.ink()))
        .child(text(detail).font(SMALL).color(t.soft()))
        .child(spacer())
        .child(text("Favorite").font(SMALL).color(t.soft()))
}

fn favorite_detail(favorite: &Favorite) -> String {
    if favorite.national { "All radars".into() } else { favorite.radar().id.to_string() }
}

// ---- favorite locations

fn favorites_panel(s: &State, cx: &mut Cx<State>) -> El {
    let t = s.theme;
    let Some(panel) = &s.favorites_panel else { return el() };
    let mut body = col().w(PANEL_W);
    if let Some(index) = panel.confirm_delete {
        let name = s.favorites.get(index).map(|f| f.name.as_str()).unwrap_or("this favorite");
        body = body
            .child(text(format!("Delete {name}?")).font(STRONG).color(t.ink()).px(16.0).py(12.0))
            .child(el().w_full().h(1.0).fill(t.tint(0.07)))
            .child(
                row()
                    .w_full()
                    .padding(6.0)
                    .gap(1.0)
                    .child(confirm_button(t, "cancel-delete", "Cancel", false, panel.confirm_choice == 0, State::cancel_delete_favorite))
                    .child(confirm_button(t, "confirm-delete", "Delete", true, panel.confirm_choice == 1, State::confirm_delete_favorite)),
            );
    } else if panel.naming {
        let field = text_input(&panel.name, TextStyle::new(14.5, 450.0))
            .key("favorite-name")
            .label("Name this favorite")
            .placeholder("Name this view", t.soft())
            .color(t.ink())
            .w_full()
            .px(14.0)
            .py(12.0)
            .max_len(favorites::NAME_LIMIT)
            .single_line()
            .on_edit(|s: &mut State| {
                &mut s.favorites_panel.get_or_insert_with(|| crate::FavoritesPanel { name: Default::default(), index: 0, naming: true, confirm_delete: None, confirm_choice: 0 }).name
            })
            .on_input_key(|s: &mut State, e, tx: &mut Tx| match e.key {
                rune::Key::Enter | rune::Key::Escape => s.on_favorites_key(e, tx),
                _ => false,
            })
            .on_submit(|s: &mut State, _: &mut Tx| s.save_favorite())
            .on_key(|s: &mut State, e, tx: &mut Tx| s.on_favorites_key(e, tx));
        body = body.child(field).child(el().w_full().h(1.0).fill(t.tint(0.07))).child(
            row()
                .key("save-favorite")
                .role("button")
                .label("Save favorite")
                .w_full()
                .h(40.0)
                .px(16.0)
                .items_center()
                .hover(t.tint(0.05))
                .on_press(State::save_favorite)
                .child(text("Save this view").font(STRONG).color(t.ink())),
        );
    } else {
        body = body.child(
            row()
                .key("begin-save")
                .role("button")
                .label("Save this view")
                .w_full()
                .h(40.0)
                .px(16.0)
                .items_center()
                .fill(t.tint(if panel.index == 0 { 0.08 } else { 0.0 }))
                .hover(t.tint(0.05))
                .focusable(true)
                .on_press(|s: &mut State, tx: &mut Tx| s.begin_save_favorite(tx))
                .on_key(|s: &mut State, e, tx: &mut Tx| s.on_favorites_key(e, tx))
                .child(text("Save this view").font(STRONG).color(t.ink())),
        );
        body = body.child(el().w_full().h(1.0).fill(t.tint(0.07)));
        let mut list = col().w_full().padding(6.0).gap(1.0).max_h((s.size[1] - 160.0).max(120.0)).scroll(ScrollSpec::default());
        if s.favorites.is_empty() {
            list = list.child(text("No favorites yet").font(BODY).color(t.soft()).px(10.0).py(9.0));
        }
        for (i, favorite) in s.favorites.iter().enumerate() {
            list = list.child(favorite_row(t, favorite, i, panel.index == i + 1));
        }
        body = body.child(list);
    }
    let panel = solid(glass(t, body)).key("favorites-menu").focusable(true).on_key(|s: &mut State, e, tx: &mut Tx| s.on_favorites_key(e, tx)).clip_rounded(13.0);
    el().key("favorites-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .on_press(|s: &mut State| s.favorites_panel = None)
        .child(panel.absolute(lead(cx), 52.0).on_press(|_: &mut State| {}))
}

fn favorite_row(t: Theme, favorite: &Favorite, index: usize, highlighted: bool) -> El {
    let detail = favorite_detail(favorite);
    row()
        .key(format!("favorite-{index}"))
        .role("option")
        .label(format!("{}, {detail}", favorite.name))
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(8.0)
        .fill(t.tint(if highlighted { 0.08 } else { 0.0 }))
        .hover(t.tint(0.05))
        .focusable(true)
        .on_press(move |s: &mut State| s.open_favorite(index))
        .on_key(|s: &mut State, e, tx: &mut Tx| s.on_favorites_key(e, tx))
        .child(text(favorite.name.clone()).font(STRONG).color(t.ink()).grow(1.0).truncate())
        .child(text(detail).font(SMALL).color(t.soft()))
        .child(
            row()
                .key(format!("forget-{index}"))
                .role("button")
                .label(format!("Remove {}", favorite.name))
                .size(22.0, 22.0)
                .items_center()
                .justify_center()
                .radius(6.0)
                .hover(t.tint(0.08))
                .on_press(move |s: &mut State| s.ask_delete_favorite(index))
                .child(text("\u{00d7}").font(STRONG).color(t.soft())),
        )
}

fn confirm_button(t: Theme, key: &'static str, name: &'static str, danger: bool, highlighted: bool, press: fn(&mut State)) -> El {
    row()
        .key(key)
        .role("button")
        .label(name)
        .grow(1.0)
        .h(34.0)
        .items_center()
        .justify_center()
        .radius(8.0)
        .fill(if highlighted { t.chosen() } else { t.tint(0.0) })
        .hover(t.tint(0.05))
        .focusable(true)
        .on_press(move |s: &mut State| press(s))
        .on_key(|s: &mut State, e, tx: &mut Tx| s.on_favorites_key(e, tx))
        .child(text(name).font(STRONG).color(if danger { t.amber() } else { t.ink() }))
}

// ---- states for headless snapshots

type Scene = (&'static str, fn(&mut State));

pub const SCENES: &[Scene] = &[
    ("velocity", |s| s.product = Product::Velocity),
    ("wrapped", |s| (s.product, s.unfold) = (Product::Velocity, false)),
    ("storm", |s| s.product = Product::StormRelative),
    ("correlation", |s| s.product = Product::Correlation),
    ("tilt", |s| s.tilt = 1.8),
    ("here", |s| s.here = Some(geo::Point::from_lat_lon(36.53, -87.36))),
    ("national", |s| (s.national, s.camera) = (true, geo::country(s.size))),
    ("light", |s| s.theme = Theme::Light),
    ("measure", |s| {
        let to = geo::destination(s.site.at, 120_000.0, 118.0);
        s.measure = Some(crate::Measure { from: Some(s.site.at), to: Some(to), grip: None });
    }),
    ("raw", |s| s.smooth = false),
    ("warnings", |s| s.list_open = true),
    ("picker", |s| {
        s.favorites = vec![Favorite::capture("Home", s.camera, s.site, false)];
        s.picker = Some(crate::Picker { query: Default::default(), index: 0 });
    }),
    ("favorites", |s| {
        s.favorites = vec![Favorite::capture("Home", s.camera, s.site, false), Favorite::capture("United States", geo::country(s.size), s.site, true)];
        s.favorites_panel = Some(crate::FavoritesPanel { name: Default::default(), index: 0, naming: false, confirm_delete: None, confirm_choice: 0 });
    }),
    ("favorite-name", |s| {
        let mut name = rune::TextEdit::default();
        name.replace_text("Oklahoma City");
        s.favorites_panel = Some(crate::FavoritesPanel { name, index: 0, naming: true, confirm_delete: None, confirm_choice: 0 });
    }),
    ("favorite-delete", |s| {
        s.favorites = vec![Favorite::capture("Home", s.camera, s.site, false)];
        s.favorites_panel = Some(crate::FavoritesPanel { name: Default::default(), index: 1, naming: false, confirm_delete: Some(0), confirm_choice: 1 });
    }),
    ("favorites-light", |s| {
        s.theme = Theme::Light;
        s.favorites = vec![Favorite::capture("Home", s.camera, s.site, false), Favorite::capture("United States", geo::country(s.size), s.site, true)];
        s.favorites_panel = Some(crate::FavoritesPanel { name: Default::default(), index: 0, naming: false, confirm_delete: None, confirm_choice: 0 });
    }),
];

