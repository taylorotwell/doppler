//! Doppler: live NEXRAD radar and National Weather Service warnings.
//!
//! Threads follow the radar, national and warning feeds and hand results to [`State`]; `ui` lays out the
//! interface over the map, which `gpu` draws from the same state.

mod alerts;
mod dealias;
mod favorites;
mod feed;
mod geo;
mod gpu;
mod location;
mod mosaic;
mod net;
mod palette;
mod sweep;
mod theme;
mod ui;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Duration;

use rune::{App, AppHandle, AppSpec, Cursor, Drag, Key, KeyEvent, MagnifyEvent, Phase, PointerEvent, TextEdit, Titlebar, Tx, WheelEvent};

use alerts::Warning;
use favorites::Favorite;
use geo::{Camera, Flight, Point, SITES, Site};
use location::Locator;
use mosaic::Mosaic;
use palette::{Moment, Product};
use sweep::{Scan, Sweep, same_tilt};
use theme::Theme;

const FADE_SECONDS: f64 = 0.35;
/// A sweep older than this is no longer live: volumes finish within about 10 minutes.
const STALE_SECONDS: i64 = 12 * 60;
const LOOP_FRAME_SECONDS: f64 = 0.16;
/// How long a loop rests on the newest scan before starting over.
const LOOP_REST_SECONDS: f64 = 1.1;
const LOWEST_TILT: f32 = 0.5;
const NOTICE_SECONDS: f64 = 7.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Connecting,
    Live,
    Offline,
}

/// The past hour of a loop.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum History {
    Loading,
    Complete,
    Failed,
}

/// What storm-relative velocity takes off, in metres per second east and north.
#[derive(Clone, Copy)]
pub enum Motion {
    /// The storm's own, from a warning.
    Storm([f32; 2]),
    /// The wind the radar measures at storm height, which storms roughly follow.
    Wind([f32; 2]),
}

/// Two points being measured between. The second follows the pointer until it's set.
#[derive(Default)]
pub struct Measure {
    pub from: Option<Point>,
    pub to: Option<Point>,
    /// The end being dragged.
    pub grip: Option<End>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum End {
    From,
    To,
}

/// The radar search, open over the map.
pub struct Picker {
    pub query: TextEdit,
    pub index: usize,
}

/// Favorite locations, open over the map.
pub struct FavoritesPanel {
    pub name: TextEdit,
    pub index: usize,
    /// Naming the view on show, rather than browsing the list.
    pub naming: bool,
    /// The favorite waiting on a delete confirmation.
    pub confirm_delete: Option<usize>,
    /// Which confirmation button is highlighted: Cancel, then Delete.
    pub confirm_choice: usize,
}

/// A row the ⌘K switcher can land on.
#[derive(Clone, Copy)]
pub enum Choice {
    Favorite(usize),
    Radar(&'static Site),
}

pub struct State {
    /// The window clock, in seconds.
    now: f64,
    pub size: [f32; 2],
    pub camera: Camera,
    flight: Option<Flight>,
    /// Where a mouse-wheel zoom is heading: doublings left, and the point it holds still.
    zooming: Option<(f64, [f32; 2])>,
    /// Points per second the map keeps drifting after a throw.
    drift: Option<[f32; 2]>,
    drag: Option<DragTrack>,
    pub pointer: Option<[f32; 2]>,

    pub site: &'static Site,
    pub hovered_site: Option<&'static Site>,
    pub link: Link,
    pub product: Product,
    pub smooth: bool,
    /// Velocities show with their folds undone.
    pub unfold: bool,
    /// Oldest first: the past hour at the tilt in view, and the newest scan at every other.
    scans: Vec<Scan>,
    pub tilts: Vec<f32>,
    pub tilt: f32,
    site_history: History,

    /// The view shows the whole country rather than one radar.
    pub national: bool,
    /// What the national feed was last told.
    national_wanted: bool,
    national_mix: f32,
    /// Oldest first.
    mosaics: Vec<Mosaic>,
    national_link: Link,
    national_history: History,

    /// The past time on show, in Unix milliseconds; `None` follows the newest.
    at: Option<i64>,
    /// When a playing loop moves on.
    next_frame: Option<f64>,
    /// When this site's first echoes landed, for their fade in.
    shown_at: Option<f64>,

    pub warnings: Arc<Vec<Warning>>,
    pub warnings_link: Link,
    pub selected: Option<String>,
    pub list_open: bool,
    pub picker: Option<Picker>,
    pub favorites: Vec<Favorite>,
    pub favorites_panel: Option<FavoritesPanel>,
    pub measure: Option<Measure>,
    pub theme: Theme,

    pub here: Option<Point>,
    pub locating: bool,
    /// Something to tell the user, and when to stop.
    notice: Option<(&'static str, f64)>,

    feed: Option<feed::Feed>,
    national_feed: Option<Sender<bool>>,
    locator: Option<Locator>,
}

struct DragTrack {
    last: [f32; 2],
    at: f64,
    velocity: [f32; 2],
}

impl State {
    fn new() -> Self {
        let site = saved(SITE_FILE).and_then(|id| geo::site(&id)).unwrap_or_else(|| geo::site("KTLX").expect("KTLX is embedded"));
        Self {
            now: 0.0,
            size: [0.0; 2],
            camera: Camera { center: site.at, zoom: 15.0 },
            flight: None,
            zooming: None,
            drift: None,
            drag: None,
            pointer: None,
            site,
            hovered_site: None,
            link: Link::Connecting,
            product: Product::Reflectivity,
            smooth: true,
            unfold: true,
            scans: Vec::new(),
            tilts: Vec::new(),
            tilt: LOWEST_TILT,
            site_history: History::Loading,
            national: false,
            national_wanted: false,
            national_mix: 0.0,
            mosaics: Vec::new(),
            national_link: Link::Connecting,
            national_history: History::Loading,
            at: None,
            next_frame: None,
            shown_at: None,
            warnings: Arc::default(),
            warnings_link: Link::Connecting,
            selected: None,
            list_open: false,
            picker: None,
            favorites: favorites::load(),
            favorites_panel: None,
            measure: None,
            theme: saved_theme(),
            here: None,
            locating: false,
            notice: None,
            feed: None,
            national_feed: None,
            locator: None,
        }
    }

    pub fn sweep(&self) -> Option<&Arc<Sweep>> {
        self.scan()?.sweeps[self.product.moment() as usize].as_ref()
    }

    // ---- time and tilt

    /// The radar's scans a loop plays, oldest first.
    pub fn frames(&self) -> impl DoubleEndedIterator<Item = &Scan> {
        let moment = self.product.moment() as usize;
        self.scans.iter().filter(move |s| same_tilt(s.tilt, self.tilt) && s.sweeps[moment].is_some())
    }

    /// The scan on show.
    pub fn scan(&self) -> Option<&Scan> {
        self.at.and_then(|at| self.frames().find(|s| s.start_ms >= at)).or_else(|| self.frames().next_back())
    }

    /// The national picture on show.
    pub fn mosaic(&self) -> Option<&Mosaic> {
        self.at.and_then(|at| self.mosaics.iter().find(|m| m.ms >= at)).or(self.mosaics.last())
    }

    /// When each frame of the loop began, oldest first, in Unix milliseconds.
    pub fn times(&self) -> Vec<i64> {
        if self.national { self.mosaics.iter().map(|m| m.ms).collect() } else { self.frames().map(|s| s.start_ms).collect() }
    }

    pub fn shown_ms(&self) -> Option<i64> {
        if self.national { self.mosaic().map(|m| m.ms) } else { self.scan().map(|s| s.start_ms) }
    }

    /// How much of the loop on show has loaded.
    pub fn history(&self) -> History {
        if self.national { self.national_history } else { self.site_history }
    }

    /// The newest scan is on show, and will keep being.
    pub fn at_newest(&self) -> bool {
        self.at.is_none()
    }

    pub fn is_playing(&self) -> bool {
        self.next_frame.is_some()
    }

    pub fn toggle_play(&mut self, tx: &mut Tx) {
        self.next_frame = if self.is_playing() { None } else { Some(self.now) };
        tx.request_poll();
    }

    /// Shows the loop's `index`th frame. The last one goes back to following the newest.
    pub fn show_frame(&mut self, index: usize) {
        let times = self.times();
        self.at = times.get(index).copied().filter(|_| index + 1 < times.len());
    }

    pub fn frame_index(&self) -> usize {
        let shown = self.shown_ms();
        self.times().iter().position(|&t| Some(t) == shown).unwrap_or(0)
    }

    /// Pauses on the frame nearest a point along the timeline, from 0 an hour back to 1 now.
    pub fn scrub(&mut self, along: f32) {
        self.next_frame = None;
        let away = |ms: i64| (self.along(ms) - along).abs();
        let nearest = self.times().into_iter().enumerate().min_by(|a, b| away(a.1).total_cmp(&away(b.1))).map(|(i, _)| i);
        self.show_frame(nearest.unwrap_or(0));
    }

    /// Where a time sits on the timeline.
    pub fn along(&self, ms: i64) -> f32 {
        let newest = self.times().last().copied().unwrap_or(ms);
        1.0 - (newest - ms) as f32 / (feed::HISTORY_SECONDS * 1000) as f32
    }

    pub fn show_newest(&mut self) {
        (self.at, self.next_frame) = (None, None);
    }

    /// Pauses, then moves by whole frames.
    pub fn step(&mut self, by: i32) {
        self.next_frame = None;
        let last = self.times().len().saturating_sub(1);
        self.show_frame(self.frame_index().saturating_add_signed(by as isize).min(last));
    }

    fn advance(&mut self) {
        let (index, count) = (self.frame_index(), self.times().len());
        let next = if index + 1 >= count { 0 } else { index + 1 };
        self.show_frame(next);
        let rest = if next + 1 >= count { LOOP_REST_SECONDS } else { LOOP_FRAME_SECONDS };
        self.next_frame = Some(self.now + rest);
    }

    pub fn toggle_theme(&mut self, tx: &mut Tx) {
        self.theme = self.theme.other();
        tx.set_color_scheme(self.theme.scheme());
        if self.feed.is_some() {
            save(THEME_FILE, self.theme.id());
        }
    }

    // ---- the whole country

    /// What the map and controls show: the national picture has only reflectivity.
    pub fn shown_product(&self) -> Product {
        if self.national { Product::Reflectivity } else { self.product }
    }

    /// Shows a product. One the national picture lacks goes to a radar that has it: the current
    /// one, or the nearest if that's out of view.
    pub fn choose(&mut self, product: Product) {
        self.product = product;
        if self.national && product != Product::Reflectivity {
            let [x, y] = self.camera.project(self.site.at, self.size);
            let in_view = (0.0..self.size[0]).contains(&x) && (0.0..self.size[1]).contains(&y);
            self.open_site(if in_view { self.site } else { geo::nearest_site(self.camera.center) });
        }
    }

    /// Goes to the whole country, or back to the radar.
    pub fn toggle_national(&mut self) {
        (self.picker, self.favorites_panel) = (None, None);
        let to = if self.national { self.home() } else { geo::country(self.size) };
        self.fly(to);
    }

    /// Far enough out that one radar no longer fills the view, the national picture takes over.
    /// Coming back in, the radar nearest to where the user is heading does.
    fn update_view(&mut self) {
        // Nothing is laid out yet.
        if self.size[0] == 0.0 {
            return;
        }
        const OUT_M: f64 = 430_000.0;
        const IN_M: f64 = 370_000.0;
        const SEES_WELL_M: f64 = 200_000.0;
        let across = |c: Camera| self.size[0].min(self.size[1]) as f64 / 2.0 / c.scale() / c.center.per_metre();
        let wide = |c: Camera| mosaic::covers(c.center) && across(c) > if self.national { IN_M } else { OUT_M };
        let national = wide(self.camera);
        let wanted = self.flight.map_or(national, |f| wide(f.to));
        if self.national && !national {
            let pointed = self.pointer.map(|at| self.camera.unproject(at, self.size));
            let focus = self.flight.map(|f| f.to.center).or(pointed).unwrap_or(self.camera.center);
            if geo::distance_bearing(self.site.at, focus).0 > SEES_WELL_M {
                self.follow(geo::nearest_site(focus));
            }
        }
        self.national = national;
        if wanted != self.national_wanted {
            self.national_wanted = wanted;
            if let Some(feed) = &self.national_feed {
                feed.send(wanted).ok();
            }
        }
    }

    /// How far the national picture has faded in. It stays until a radar's first sweep lands.
    fn national_target(&self) -> f32 {
        let waiting = self.link == Link::Connecting && self.sweep().is_none();
        ((self.national || waiting) && !self.mosaics.is_empty()) as u32 as f32
    }

    pub fn national_opacity(&self) -> f32 {
        if rune::is_headless() { self.national_target() } else { self.national_mix }
    }

    fn hear_national(&mut self, update: mosaic::Update) {
        match update {
            mosaic::Update::Pictures(mosaics, complete) => {
                if !mosaics.is_empty() {
                    self.national_link = Link::Live;
                }
                self.national_history = if complete { History::Complete } else { History::Loading };
                self.mosaics = mosaics;
            }
            mosaic::Update::Offline => (self.national_link, self.national_history) = (Link::Offline, History::Failed),
        }
    }

    // ---- tilt

    pub fn tilt_index(&self) -> Option<usize> {
        self.tilts.iter().position(|&t| same_tilt(t, self.tilt))
    }

    pub fn step_tilt(&mut self, by: i32) {
        let Some(index) = self.tilt_index() else { return };
        let to = index.saturating_add_signed(by as isize).min(self.tilts.len() - 1);
        if to != index {
            self.set_tilt(self.tilts[to]);
        }
    }

    fn set_tilt(&mut self, tilt: f32) {
        self.tilt = tilt;
        self.prune();
        self.ask();
    }

    fn ask(&mut self) {
        self.site_history = History::Loading;
        if let Some(feed) = &self.feed {
            feed.ask(feed::Ask { site: self.site, tilt: self.tilt });
        }
    }

    /// Drops scans older than the loop, and past ones at tilts out of view.
    fn prune(&mut self) {
        let Some(newest) = self.scans.iter().map(|s| s.start_ms).max() else { return };
        let mut newer: Vec<f32> = Vec::new();
        let tilt = self.tilt;
        for i in (0..self.scans.len()).rev() {
            let s = &self.scans[i];
            let latest = !newer.iter().any(|&t| same_tilt(t, s.tilt));
            newer.push(s.tilt);
            if s.start_ms < newest - feed::HISTORY_SECONDS * 1000 || !(latest || same_tilt(s.tilt, tilt)) {
                self.scans.remove(i);
            }
        }
    }

    // ---- storm motion

    /// How storms here are moving: as the selected warning says, else the nearest one, else with
    /// the wind.
    pub fn storm_motion(&self) -> Option<Motion> {
        const NEAR_M: f64 = 230_000.0;
        let away = |w: &Warning| geo::distance_bearing(self.site.at, w.center()).0;
        let near = || {
            let moving = self.warnings.iter().filter_map(|w| Some((away(w), w.motion?)));
            moving.filter(|(m, _)| *m < NEAR_M).min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, motion)| motion)
        };
        let wind = || {
            let winds = self.scans.iter().filter_map(|s| s.sweeps[Moment::Velocity as usize].as_ref()?.wind);
            winds.max_by(|a, b| a.gates.total_cmp(&b.gates)).map(|w| Motion::Wind([w.east, w.north]))
        };
        self.selected_warning().filter(|w| away(w) < NEAR_M).and_then(|w| w.motion).or_else(near).map(Motion::Storm).or_else(wind)
    }

    /// The motion taken off the velocities on show.
    pub fn motion_removed(&self) -> [f32; 2] {
        match self.storm_motion().filter(|_| self.product == Product::StormRelative) {
            Some(Motion::Storm(v) | Motion::Wind(v)) => v,
            None => [0.0; 2],
        }
    }

    // ---- where the user is

    pub fn locate(&mut self) {
        if self.here.is_some() {
            self.go_here();
        } else if let Some(locator) = &self.locator {
            self.locating = true;
            locator.request();
        }
    }

    fn hear_location(&mut self, found: Result<Point, &'static str>) {
        if !std::mem::take(&mut self.locating) {
            return;
        }
        match found {
            Ok(here) => {
                self.here = Some(here);
                self.go_here();
            }
            Err(why) => self.notice = Some((why, self.now + NOTICE_SECONDS)),
        }
    }

    fn go_here(&mut self) {
        let Some(here) = self.here else { return };
        let site = geo::nearest_site(here);
        if geo::distance_bearing(site.at, here).0 > geo::RANGE_M {
            self.notice = Some(("No radar here covers your location", self.now + NOTICE_SECONDS));
            return;
        }
        (self.picker, self.favorites_panel, self.selected) = (None, None, None);
        self.follow(site);
        self.fly(Camera::around(here, 90_000.0, self.size));
    }

    pub fn notice(&self) -> Option<&'static str> {
        let empty = self.measure.as_ref().is_some_and(|m| m.from.is_none());
        self.notice.map(|n| n.0).or(empty.then_some("Click two points to measure between them"))
    }

    pub fn radar_opacity(&self) -> f32 {
        if rune::is_headless() {
            return 1.0;
        }
        let t = self.shown_at.map_or(0.0, |at| ((self.now - at) / FADE_SECONDS).clamp(0.0, 1.0)) as f32;
        t * (2.0 - t)
    }

    /// The feed behind what's on show.
    pub fn shown_link(&self) -> Link {
        if self.national { self.national_link } else { self.link }
    }

    /// Seconds since the newest national picture, or the newest radial at this tilt.
    pub fn age(&self) -> Option<i64> {
        let newest = match self.national {
            true => self.mosaics.last()?.ms,
            false => self.frames().next_back()?.sweeps[self.product.moment() as usize].as_ref()?.newest_ms,
        };
        Some(((jiff::Timestamp::now().as_millisecond() - newest) / 1000).max(0))
    }

    pub fn is_live(&self) -> bool {
        self.shown_link() == Link::Live && self.age().is_some_and(|age| age < STALE_SECONDS)
    }

    pub fn selected_warning(&self) -> Option<&Warning> {
        self.warnings.iter().find(|w| Some(&w.key) == self.selected.as_ref())
    }

    /// Favorites and radars for the picker: matches for the query, else favorites and the radars
    /// nearest the view.
    pub fn choices(&self) -> Vec<Choice> {
        const RADARS: usize = 7;
        const FAVORITES: usize = 6;
        let query = self.picker.as_ref().map(|p| p.query.text.trim().to_lowercase()).unwrap_or_default();
        let from = self.camera.center;
        let rank = |s: &Site| {
            let (id, name) = (s.id.to_lowercase(), s.name.to_lowercase());
            if id == query || id.get(1..) == Some(&query) {
                Some(0)
            } else if name.starts_with(&query) {
                Some(1)
            } else if id.contains(&query) || name.contains(&query) {
                Some(2)
            } else {
                None
            }
        };
        let mut found: Vec<(i32, f64, &Site)> =
            SITES.iter().filter_map(|s| Some((rank(s)?, geo::distance_bearing(from, s.at).0, s))).collect();
        found.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let mut choices: Vec<Choice> = self
            .favorites
            .iter()
            .enumerate()
            .filter(|(_, favorite)| favorite.matches(&query))
            .take(FAVORITES)
            .map(|(i, _)| Choice::Favorite(i))
            .collect();
        choices.extend(found.into_iter().take(RADARS).map(|f| Choice::Radar(f.2)));
        choices
    }

    fn fly(&mut self, to: Camera) {
        self.zooming = None;
        self.drift = None;
        self.flight = Some(Flight::new(self.camera, to, self.now));
    }

    fn home(&self) -> Camera {
        Camera::around(self.site.at, 190_000.0, self.size)
    }

    fn follow(&mut self, site: &'static Site) {
        if std::ptr::eq(site, self.site) {
            return;
        }
        self.site = site;
        (self.scans, self.tilts, self.tilt) = (Vec::new(), Vec::new(), LOWEST_TILT);
        (self.at, self.next_frame) = (None, None);
        self.shown_at = None;
        self.link = Link::Connecting;
        self.ask();
        // Tests have no feed, and must leave the user's radar alone.
        if self.feed.is_some() {
            save(SITE_FILE, site.id);
        }
    }

    pub fn open_site(&mut self, site: &'static Site) {
        (self.picker, self.favorites_panel) = (None, None);
        self.follow(site);
        let home = self.home();
        self.fly(home);
    }

    pub fn open_choice(&mut self, choice: Choice) {
        match choice {
            Choice::Favorite(index) => self.open_favorite(index),
            Choice::Radar(site) => self.open_site(site),
        }
    }

    // ---- favorite locations

    pub fn open_favorites(&mut self, tx: &mut Tx) {
        self.picker = None;
        self.favorites_panel = Some(FavoritesPanel { name: TextEdit::default(), index: 0, naming: false, confirm_delete: None, confirm_choice: 0 });
        tx.focus_when_shown("favorites-menu", false);
    }

    pub fn toggle_favorites(&mut self, tx: &mut Tx) {
        if self.favorites_panel.is_some() {
            self.favorites_panel = None;
        } else {
            self.open_favorites(tx);
        }
    }

    /// Asks for a name, filled with a nearby city or the radar.
    pub fn begin_save_favorite(&mut self, tx: &mut Tx) {
        self.start_naming_favorite();
        tx.focus("favorite-name", false);
        tx.focus_when_shown("favorite-name", false);
    }

    fn start_naming_favorite(&mut self) {
        self.picker = None;
        let mut name = TextEdit::default();
        name.replace_text(favorites::suggested_name(self.camera, self.site, self.national));
        name.focused = true;
        self.favorites_panel = Some(FavoritesPanel { name, index: 0, naming: true, confirm_delete: None, confirm_choice: 0 });
    }

    /// Leaves the name prompt and puts the menu back, with Save this view highlighted.
    fn cancel_save_favorite(&mut self) {
        if let Some(panel) = &mut self.favorites_panel {
            (panel.naming, panel.name, panel.index, panel.confirm_delete, panel.confirm_choice) = (false, TextEdit::default(), 0, None, 0);
        }
    }

    pub fn ask_delete_favorite(&mut self, index: usize) {
        if index < self.favorites.len()
            && let Some(panel) = &mut self.favorites_panel
        {
            (panel.confirm_delete, panel.confirm_choice) = (Some(index), 1);
        }
    }

    pub fn cancel_delete_favorite(&mut self) {
        if let Some(panel) = &mut self.favorites_panel {
            (panel.confirm_delete, panel.confirm_choice) = (None, 0);
        }
    }

    pub fn confirm_delete_favorite(&mut self) {
        let Some(index) = self.favorites_panel.as_ref().and_then(|p| p.confirm_delete) else { return };
        self.remove_favorite(index);
        self.cancel_delete_favorite();
    }

    pub fn save_favorite(&mut self) {
        let Some(panel) = self.favorites_panel.as_ref().filter(|p| p.naming) else { return };
        let name = favorites::clip_name(panel.name.text.clone());
        let name = if name.is_empty() { favorites::suggested_name(self.camera, self.site, self.national) } else { name };
        favorites::remember(&mut self.favorites, Favorite::capture(name, self.camera, self.site, self.national));
        self.favorites_panel = Some(FavoritesPanel { name: TextEdit::default(), index: 0, naming: false, confirm_delete: None, confirm_choice: 0 });
        self.persist_favorites();
    }

    pub fn remove_favorite(&mut self, index: usize) {
        if index < self.favorites.len() {
            self.favorites.remove(index);
            if let Some(panel) = &mut self.favorites_panel {
                panel.index = panel.index.min(self.favorites.len());
            }
            self.persist_favorites();
        }
    }

    /// Flies to a favorite and brings up the radar that belongs with it.
    pub fn open_favorite(&mut self, index: usize) {
        let Some(favorite) = self.favorites.get(index).cloned() else { return };
        (self.picker, self.favorites_panel, self.selected) = (None, None, None);
        if favorite.national {
            self.fly(favorite.camera());
            return;
        }
        self.follow(favorite.radar());
        self.fly(favorite.camera());
    }

    fn persist_favorites(&self) {
        // Tests have no feed, and must leave the user's favorites alone.
        if self.feed.is_some() {
            favorites::save(&self.favorites);
        }
    }

    pub fn select(&mut self, key: &str) {
        let Some(warning) = self.warnings.iter().find(|w| w.key == key) else { return };
        let center = warning.center();
        let across = (warning.max.x - warning.min.x).max(warning.max.y - warning.min.y);
        let radius = (across / center.per_metre()).max(70_000.0);
        self.selected = Some(key.into());
        self.list_open = true;
        // Watch it from a radar that sees it well.
        if geo::distance_bearing(self.site.at, center).0 > 150_000.0 {
            self.follow(geo::nearest_site(center));
        }
        let mut to = Camera::around(center, radius, self.size);
        // Centre it in the part of the map the list leaves clear.
        to.pan(-ui::PANEL_W / 2.0, 0.0);
        self.fly(to);
    }

    pub fn open_picker(&mut self, tx: &mut Tx) {
        self.favorites_panel = None;
        self.picker = Some(Picker { query: TextEdit::default(), index: 0 });
        tx.focus_when_shown("search", false);
    }

    fn site_at(&self, at: [f32; 2]) -> Option<&'static Site> {
        let away = |s: &Site| self.away(s.at, at);
        SITES.iter().filter(|s| away(s) < 10.0).min_by(|a, b| away(a).total_cmp(&away(b)))
    }

    // ---- measuring

    pub fn toggle_measure(&mut self) {
        self.picker = None;
        self.measure = if self.measure.is_some() { None } else { Some(Measure::default()) };
    }

    /// The points being measured between.
    pub fn measured(&self) -> Option<(Point, Point)> {
        let m = self.measure.as_ref()?;
        Some((m.from?, m.to.or_else(|| self.pointer.map(|at| self.snap(at)))?))
    }

    /// The ground at a point on the map, or the radar or user's location it's close to.
    fn snap(&self, at: [f32; 2]) -> Point {
        let here = self.here.filter(|&p| self.away(p, at) < 10.0);
        here.or_else(|| self.site_at(at).map(|s| s.at)).unwrap_or_else(|| self.camera.unproject(at, self.size))
    }

    fn away(&self, p: Point, at: [f32; 2]) -> f32 {
        let [x, y] = self.camera.project(p, self.size);
        (x - at[0]).hypot(y - at[1])
    }

    /// The end of the measurement close enough to `at` to take hold of.
    fn end_at(&self, at: [f32; 2]) -> Option<End> {
        const REACH: f32 = 14.0;
        let m = self.measure.as_ref()?;
        let away = |p: Option<Point>| p.map_or(f32::INFINITY, |p| self.away(p, at));
        let (from, to) = (away(m.from), away(m.to));
        if from.min(to) > REACH { None } else { Some(if to <= from { End::To } else { End::From }) }
    }

    pub fn measuring_cursor(&self) -> Option<Cursor> {
        let gripping = self.measure.as_ref()?.grip.is_some();
        let over = self.pointer.and_then(|at| self.end_at(at)).is_some();
        Some(if gripping { Cursor::Grabbing } else if over { Cursor::Grab } else { Cursor::Crosshair })
    }

    /// Drags an end of the measurement, or a new one out from the first point. Anything else is
    /// left to pan the map.
    fn drag_measure(&mut self, phase: Phase, at: [f32; 2]) -> bool {
        let (ground, end) = (self.snap(at), self.end_at(at));
        let together = self.measured().is_some_and(|(from, to)| self.away(from, self.camera.project(to, self.size)) < 4.0);
        let Some(m) = &mut self.measure else { return false };
        match phase {
            Phase::Down if m.from.is_none() => *m = Measure { from: Some(ground), to: Some(ground), grip: Some(End::To) },
            Phase::Down => m.grip = end,
            Phase::Move => match m.grip {
                Some(End::From) => m.from = Some(ground),
                Some(End::To) => m.to = Some(ground),
                None => return false,
            },
            Phase::Up => {
                let gripped = m.grip.take().is_some();
                // A click rather than a drag: the second point is still to come.
                if gripped && together {
                    m.to = None;
                }
                return gripped;
            }
        }
        if m.grip.is_some() {
            self.pointer = Some(at);
        }
        self.measure.as_ref().is_some_and(|m| m.grip.is_some())
    }

    fn click(&mut self, at: [f32; 2], clicks: u32) {
        let ground = self.camera.unproject(at, self.size);
        let snapped = self.snap(at);
        if let Some(m) = &mut self.measure {
            // With both points set, a click starts over from there.
            *m = match m.to {
                None => Measure { to: Some(snapped), ..std::mem::take(m) },
                Some(_) => Measure { from: Some(snapped), ..Measure::default() },
            };
        } else if clicks == 2 {
            let mut to = self.camera;
            to.zoom_about(1.0, at, self.size);
            self.fly(to);
        } else if let Some(site) = self.site_at(at) {
            self.open_site(site);
        } else if let Some(key) = self.warnings.iter().find(|w| w.contains(ground)).map(|w| w.key.clone()) {
            // Already in view: show its details without moving the map.
            self.selected = Some(key);
            self.list_open = true;
        } else {
            self.selected = None;
        }
    }

    // ---- map input

    pub fn on_drag(&mut self, d: &mut Drag, tx: &mut Tx) {
        tx.instant();
        let at = [d.x, d.y];
        if self.drag_measure(d.phase, at) {
            (self.flight, self.zooming, self.drift) = (None, None, None);
            return;
        }
        match d.phase {
            Phase::Down => {
                (self.flight, self.zooming, self.drift) = (None, None, None);
                self.drag = Some(DragTrack { last: at, at: tx.clock(), velocity: [0.0; 2] });
            }
            Phase::Move => {
                let Some(track) = &mut self.drag else { return };
                let (moved, dt) = ([at[0] - track.last[0], at[1] - track.last[1]], (tx.clock() - track.at) as f32);
                if dt > 0.0 {
                    let blend = 1.0 - (-dt / 0.04).exp();
                    for (velocity, moved) in track.velocity.iter_mut().zip(moved) {
                        *velocity += (moved / dt - *velocity) * blend;
                    }
                }
                (track.last, track.at) = (at, tx.clock());
                self.camera.pan(moved[0], moved[1]);
                self.pointer = Some(at);
            }
            Phase::Up => {
                let Some(track) = self.drag.take() else { return };
                if d.dx.hypot(d.dy) < 4.0 {
                    self.click(at, d.clicks);
                } else if tx.clock() - track.at < 0.05 && track.velocity[0].hypot(track.velocity[1]) > 60.0 {
                    self.drift = Some(track.velocity);
                }
            }
        }
        tx.request_poll();
    }

    /// Two fingers on a trackpad pan, as in Maps. A mouse wheel, or a scroll with ⌘ held, zooms.
    pub fn on_wheel(&mut self, e: WheelEvent, tx: &mut Tx) -> bool {
        tx.instant();
        tx.request_poll();
        (self.flight, self.drift) = (None, None);
        let at = [e.x, e.y];
        if e.precise && !e.mods.cmd {
            self.camera.pan(e.dx, e.dy);
        } else if e.precise {
            self.camera.zoom_about(e.dy as f64 / 160.0, at, self.size);
        } else {
            let left = self.zooming.map_or(0.0, |z| z.0);
            self.zooming = Some(((left + e.dy as f64 / 110.0).clamp(-3.0, 3.0), at));
            tx.request_poll();
        }
        true
    }

    pub fn on_magnify(&mut self, e: MagnifyEvent, tx: &mut Tx) -> bool {
        tx.instant();
        tx.request_poll();
        (self.flight, self.drift, self.zooming) = (None, None, None);
        self.camera.zoom_about((1.0 + e.delta as f64).max(0.2).log2(), [e.x, e.y], self.size);
        true
    }

    pub fn on_pointer(&mut self, e: PointerEvent, tx: &mut Tx) {
        tx.instant();
        self.pointer = Some([e.x, e.y]);
        self.hovered_site = self.site_at([e.x, e.y]);
    }

    pub fn on_resize(&mut self, [_, _, w, h]: [f32; 4]) {
        let first = self.size[0] == 0.0;
        self.size = [w, h];
        if first {
            self.camera = if self.national { geo::country(self.size) } else { self.home() };
        }
    }

    // ---- frames and keys

    fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        let dt = (now - self.now).clamp(0.0, 0.05);
        // Ages and expiry times count along while nothing else moves.
        let ticked = now.floor() != self.now.floor();
        self.now = now;
        let mut moving = false;
        if let Some(flight) = self.flight {
            let (camera, landed) = flight.at(now);
            self.camera = camera;
            self.flight = (!landed).then_some(flight);
            moving = true;
        }
        if let Some((left, at)) = self.zooming {
            let step = if left.abs() < 0.002 { left } else { left * (1.0 - (-dt / 0.07).exp()) };
            self.camera.zoom_about(step, at, self.size);
            self.zooming = (left != step).then_some((left - step, at));
            moving = true;
        }
        if let Some(v) = self.drift {
            self.camera.pan(v[0] * dt as f32, v[1] * dt as f32);
            let keep = (-dt / 0.28).exp() as f32;
            let v = v.map(|v| v * keep);
            self.drift = (v[0].hypot(v[1]) > 8.0).then_some(v);
            moving = true;
        }
        let was_national = self.national;
        self.update_view();
        let (target, step) = (self.national_target(), (dt / FADE_SECONDS) as f32);
        let mixing = self.national_mix != target;
        self.national_mix += (target - self.national_mix).clamp(-step, step);
        let turned = self.next_frame.is_some_and(|at| now >= at);
        if turned {
            self.advance();
            tx.instant();
        }
        self.notice = self.notice.filter(|n| now < n.1);
        let fading = self.shown_at.is_some_and(|at| now - at <= FADE_SECONDS + 0.05);
        if moving {
            tx.instant();
        }
        if moving || fading || mixing {
            tx.wake_after(Duration::ZERO);
        } else {
            tx.wake_at(self.next_frame.unwrap_or(f64::INFINITY).min(now.floor() + 1.0));
        }
        moving || fading || mixing || ticked || turned || was_national != self.national
    }

    fn on_key(&mut self, e: &KeyEvent, tx: &mut Tx) -> bool {
        if e.is_command('k') {
            self.open_picker(tx);
            return true;
        }
        if e.is_command('d') {
            self.begin_save_favorite(tx);
            return true;
        }
        if e.mods.cmd || e.mods.ctrl {
            return false;
        }
        if self.favorites_holds_key(&e.key) {
            return self.on_favorites_key(e, tx);
        }
        let middle = [self.size[0] / 2.0, self.size[1] / 2.0];
        match &e.key {
            Key::Text(t) => match t.as_str() {
                "1" => self.choose(Product::Reflectivity),
                "2" => self.choose(Product::Velocity),
                "3" => self.choose(Product::StormRelative),
                "4" => self.choose(Product::Correlation),
                " " => self.toggle_play(tx),
                "d" => self.unfold = !self.unfold,
                "f" => self.toggle_favorites(tx),
                "l" => self.locate(),
                "m" => self.toggle_measure(),
                "n" => self.toggle_national(),
                "s" => self.smooth = !self.smooth,
                "t" => self.toggle_theme(tx),
                "w" => self.list_open = !self.list_open,
                "0" => {
                    let home = self.home();
                    self.fly(home);
                }
                "=" | "+" => self.zooming = Some((self.zooming.map_or(0.0, |z| z.0) + 0.7, middle)),
                "-" => self.zooming = Some((self.zooming.map_or(0.0, |z| z.0) - 0.7, middle)),
                _ => return false,
            },
            Key::Left => self.step(-1),
            Key::Right => self.step(1),
            Key::Up if !self.national => self.step_tilt(1),
            Key::Down if !self.national => self.step_tilt(-1),
            Key::Escape if self.picker.is_some() => self.picker = None,
            Key::Escape if self.measure.is_some() => self.measure = None,
            Key::Escape if self.selected.is_some() => self.selected = None,
            Key::Escape if self.list_open => self.list_open = false,
            _ => return false,
        }
        true
    }

    pub fn on_picker_key(&mut self, e: &KeyEvent) -> bool {
        let found = self.choices();
        let Some(picker) = &mut self.picker else { return false };
        match e.key {
            Key::Down => picker.index = (picker.index + 1).min(found.len().saturating_sub(1)),
            Key::Up => picker.index = picker.index.saturating_sub(1),
            Key::Escape => self.picker = None,
            Key::Enter => {
                if let Some(&choice) = found.get(picker.index).or(found.first()) {
                    self.open_choice(choice);
                }
            }
            _ => {
                picker.index = 0;
                return false;
            }
        }
        true
    }

    fn favorites_nav_key(key: &Key) -> bool {
        matches!(key, Key::Up | Key::Down | Key::Left | Key::Right | Key::Enter | Key::Escape)
    }

    /// Keys the open favorites menu keeps. Backspace and Delete edit the name while it is being typed.
    fn favorites_holds_key(&self, key: &Key) -> bool {
        let Some(panel) = &self.favorites_panel else { return false };
        Self::favorites_nav_key(key) || (!panel.naming && matches!(key, Key::Backspace | Key::Delete))
    }

    /// Rows in the favorites menu: Save this view, then each saved place.
    fn favorites_last(&self) -> usize {
        self.favorites.len()
    }

    pub fn on_favorites_key(&mut self, e: &KeyEvent, tx: &mut Tx) -> bool {
        let start_naming = self.favorites_panel.as_ref().is_some_and(|p| !p.naming && p.index == 0) && e.key == Key::Enter;
        if !self.apply_favorites_key(&e.key) {
            return false;
        }
        if start_naming {
            tx.focus("favorite-name", false);
            tx.focus_when_shown("favorite-name", false);
        } else if e.key == Key::Escape && self.favorites_panel.as_ref().is_some_and(|p| !p.naming) {
            tx.focus_when_shown("favorites-menu", false);
        }
        true
    }

    /// Moves, activates or backs out of the favorites menu. True when the key belongs to it.
    fn apply_favorites_key(&mut self, key: &Key) -> bool {
        let Some(panel) = &self.favorites_panel else { return false };
        let (naming, index, confirming) = (panel.naming, panel.index, panel.confirm_delete.is_some());
        let last = self.favorites_last();
        match key {
            Key::Down if !naming && !confirming => self.favorites_panel.as_mut().unwrap().index = (index + 1).min(last),
            Key::Up if !naming && !confirming => self.favorites_panel.as_mut().unwrap().index = index.saturating_sub(1),
            Key::Left if confirming => self.favorites_panel.as_mut().unwrap().confirm_choice = 0,
            Key::Right if confirming => self.favorites_panel.as_mut().unwrap().confirm_choice = 1,
            Key::Up | Key::Down if naming || confirming => {}
            Key::Left | Key::Right if naming => {}
            Key::Left | Key::Right => {}
            Key::Backspace | Key::Delete if naming => return false,
            Key::Backspace | Key::Delete if confirming => {}
            Key::Backspace | Key::Delete if index > 0 => self.ask_delete_favorite(index - 1),
            Key::Backspace | Key::Delete => {}
            Key::Escape if confirming => self.cancel_delete_favorite(),
            Key::Escape if naming => self.cancel_save_favorite(),
            Key::Escape => self.favorites_panel = None,
            Key::Enter if confirming && self.favorites_panel.as_ref().is_some_and(|p| p.confirm_choice == 0) => self.cancel_delete_favorite(),
            Key::Enter if confirming => self.confirm_delete_favorite(),
            Key::Enter if naming => self.save_favorite(),
            Key::Enter if index == 0 => self.start_naming_favorite(),
            Key::Enter => self.open_favorite(index - 1),
            _ => return false,
        }
        true
    }

    // ---- feeds

    fn hear_radar(&mut self, site: &'static Site, update: feed::Update) {
        if !std::ptr::eq(site, self.site) {
            return;
        }
        match update {
            feed::Update::Scans(scans) => {
                for scan in scans {
                    match self.scans.binary_search_by_key(&scan.id, |s| s.id) {
                        Ok(i) => self.scans[i] = scan,
                        Err(i) => self.scans.insert(i, scan),
                    }
                }
                self.prune();
                self.link = Link::Live;
                if self.sweep().is_some() {
                    self.shown_at.get_or_insert(self.now);
                }
            }
            feed::Update::Tilts(tilts) => {
                let nearest = tilts.iter().copied().min_by(|a, b| (a - self.tilt).abs().total_cmp(&(b - self.tilt).abs()));
                self.tilts = tilts;
                // Some radars start lower, and a radar can change its pattern.
                if let Some(nearest) = nearest.filter(|&t| !same_tilt(t, self.tilt)) {
                    self.set_tilt(nearest);
                }
            }
            feed::Update::HistoryDone(tilt) if same_tilt(tilt, self.tilt) => self.site_history = History::Complete,
            feed::Update::HistoryDone(_) => {}
            feed::Update::HistoryFailed => self.site_history = History::Failed,
            feed::Update::Offline => self.link = Link::Offline,
        }
    }

    fn hear_warnings(&mut self, warnings: Option<Vec<Warning>>) {
        self.warnings_link = if warnings.is_some() { Link::Live } else { Link::Offline };
        if let Some(warnings) = warnings.filter(|w| *w != *self.warnings) {
            self.warnings = Arc::new(warnings);
            if self.selected_warning().is_none() {
                self.selected = None;
            }
        }
    }
}

const SITE_FILE: &str = "site";
const THEME_FILE: &str = "theme";

fn file(name: &str) -> Option<PathBuf> {
    Some(rune::dirs::AppDirs::new("doppler")?.data().join(name))
}

fn saved(name: &str) -> Option<String> {
    Some(std::fs::read_to_string(file(name)?).ok()?.trim().to_owned())
}

fn saved_theme() -> Theme {
    saved(THEME_FILE).and_then(|id| Theme::from_id(&id)).unwrap_or(Theme::Dark)
}

/// Remembers a choice for the next launch. Losing it costs only a trip back to the default.
fn save(name: &str, value: &str) {
    if let Some(file) = file(name) {
        file.parent().map(std::fs::create_dir_all);
        std::fs::write(file, value).ok();
    }
}

fn start_feeds(app: AppHandle<State>) {
    let radar = app.clone();
    let feed = feed::start(move |site, update| radar.update(move |s, _| s.hear_radar(site, update)));
    let warnings = app.clone();
    alerts::start(move |list| warnings.update(move |s, _| s.hear_warnings(list)));
    let national = app.clone();
    let national_feed = mosaic::start(move |update| national.update(move |s, _| s.hear_national(update)));
    let located = app.clone();
    app.update(move |s, _| {
        s.locator = Some(Locator::new(move |found| located.update(move |s, _| s.hear_location(found))));
        s.feed = Some(feed);
        national_feed.send(s.national_wanted).ok();
        s.national_feed = Some(national_feed);
        s.ask();
    });
}

fn main() {
    let spec = AppSpec {
        min_size: Some((920.0, 560.0)),
        poll: Some(State::poll),
        on_key: Some(State::on_key),
        scenes: ui::SCENES,
        ..AppSpec::new("Doppler", (1280.0, 820.0), State::new, ui::view)
    };
    let app = App::new(spec)
        .titlebar(Titlebar::new(52.0).traffic_lights(20.0, 19.0))
        .color_scheme(saved_theme().scheme())
        .standard_menus()
        .compositor(gpu::Map::default())
        .settle_ready(Duration::from_secs(20), |s: &State| {
            s.warnings_link == Link::Live
                && (!s.national || !s.mosaics.is_empty())
                && s.scan().is_some_and(|s| s.sweeps.iter().all(|s| s.as_ref().is_some_and(|s| s.complete())))
        });
    start_feeds(app.handle());
    app.run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use sweep::Format;

    fn scan(minute: i64, tilt: f32) -> Scan {
        let format = Format { rows: 360, gates: 1, first_gate_m: 0.0, gate_m: 250.0, scale: 2.0, offset: 66.0, interval: 0.0 };
        let sweep = Some(Arc::new(Sweep::new(Moment::Reflectivity, format)));
        Scan { id: (minute as u64, 0), tilt, start_ms: minute * 60_000, sweeps: [sweep, None, None] }
    }

    fn hear(s: &mut State, scans: Vec<Scan>) {
        s.hear_radar(s.site, feed::Update::Scans(scans));
    }

    fn minutes(s: &State) -> Vec<u64> {
        s.frames().map(|s| s.id.0).collect()
    }

    #[test]
    fn a_loop_keeps_an_hour_in_order_at_the_tilt_in_view() {
        let mut s = State::new();
        hear(&mut s, vec![scan(100, 0.5), scan(101, 1.8)]);
        hear(&mut s, vec![scan(90, 0.48), scan(91, 1.8), scan(39, 0.5), scan(45, 0.5)]);
        assert_eq!(minutes(&s), [45, 90, 100], "39 is over an hour before the newest scan");
        s.tilt = 1.8;
        assert_eq!(minutes(&s), [101], "other tilts keep only their newest scan");
    }

    #[test]
    fn new_scans_move_the_view_only_while_it_follows_the_newest() {
        let mut s = State::new();
        hear(&mut s, vec![scan(80, 0.5), scan(90, 0.5), scan(100, 0.5)]);
        let shown = |s: &State| s.scan().unwrap().id.0;
        hear(&mut s, vec![scan(110, 0.5)]);
        assert_eq!(shown(&s), 110);
        s.step(-2);
        assert_eq!(shown(&s), 90);
        hear(&mut s, vec![scan(120, 0.5)]);
        assert_eq!(shown(&s), 90);
        // Once the scan on show is over an hour old, the oldest one left takes its place.
        hear(&mut s, vec![scan(155, 0.5)]);
        assert_eq!(shown(&s), 100);
        s.step(9);
        assert!(s.at_newest() && shown(&s) == 155);
    }

    #[test]
    fn zooming_in_from_the_country_picks_the_radar_being_pointed_at() {
        let mut s = State::new();
        s.site = geo::site("KTLX").unwrap();
        s.size = [1280.0, 820.0];
        s.camera = geo::country(s.size);
        s.update_view();
        assert!(s.national);

        // Pointing away from the centre: the pointer says where the user is heading.
        let miami = geo::site("KAMX").unwrap();
        s.camera = Camera::around(Point::from_lat_lon(27.5, -82.0), 300_000.0, s.size);
        s.pointer = Some(s.camera.project(miami.at, s.size));
        s.update_view();
        assert!(!s.national);
        assert_eq!(s.site.id, "KAMX");
    }

    #[test]
    fn measuring_takes_two_clicks_or_a_drag_and_its_ends_can_be_moved() {
        let mut s = State::new();
        s.size = [1280.0, 820.0];
        s.camera = Camera::around(Point::from_lat_lon(39.0, -98.0), 200_000.0, s.size);
        s.toggle_measure();
        let press = |s: &mut State, from: [f32; 2], to: [f32; 2]| {
            s.drag_measure(Phase::Down, from);
            s.drag_measure(Phase::Move, to);
            if !s.drag_measure(Phase::Up, to) {
                s.click(to, 1);
            }
        };
        let ends = |s: &State| {
            let m = s.measure.as_ref().unwrap();
            [m.from, m.to].map(|p| p.map(|p| s.camera.project(p, s.size).map(f32::round)))
        };

        // A hand moves a little during a click.
        press(&mut s, [500.0, 300.0], [502.0, 301.0]);
        assert_eq!(ends(&s), [Some([500.0, 300.0]), None]);
        press(&mut s, [800.0, 420.0], [800.0, 420.0]);
        assert_eq!(ends(&s), [Some([500.0, 300.0]), Some([800.0, 420.0])]);
        press(&mut s, [800.0, 420.0], [900.0, 240.0]);
        assert_eq!(ends(&s), [Some([500.0, 300.0]), Some([900.0, 240.0])]);

        press(&mut s, [400.0, 500.0], [400.0, 500.0]);
        assert_eq!(ends(&s), [Some([400.0, 500.0]), None], "a click starts over");
        s.measure = Some(Measure::default());
        press(&mut s, [400.0, 500.0], [600.0, 550.0]);
        assert_eq!(ends(&s), [Some([400.0, 500.0]), Some([600.0, 550.0])]);
    }

    #[test]
    fn the_national_picture_is_only_for_where_it_reaches() {
        let mut s = State::new();
        s.size = [1280.0, 820.0];
        s.camera = Camera::around(Point::from_lat_lon(61.2, -150.0), 900_000.0, s.size);
        s.update_view();
        assert!(!s.national, "Alaska has no national picture");
    }

    fn place(s: &mut State, site: &'static Site) {
        s.site = site;
        s.size = [1280.0, 820.0];
        s.camera = Camera::around(site.at, 90_000.0, s.size);
        s.national = false;
    }

    #[test]
    fn saving_a_favorite_keeps_the_view_and_the_radar() {
        let mut s = State::new();
        s.favorites.clear();
        place(&mut s, geo::site("KTLX").unwrap());
        s.favorites_panel = Some(FavoritesPanel { name: TextEdit::default(), index: 0, naming: true, confirm_delete: None, confirm_choice: 0 });
        s.favorites_panel.as_mut().unwrap().name.replace_text("Home");
        s.save_favorite();
        assert_eq!(s.favorites.len(), 1);
        assert_eq!(s.favorites[0].name, "Home");
        assert_eq!(s.favorites[0].site.as_deref(), Some("KTLX"));
        assert!(!s.favorites[0].national);
        assert!((s.favorites[0].camera().zoom - s.camera.zoom).abs() < 1e-9);
        assert!(s.favorites[0].showing(s.camera, s.national));
    }

    #[test]
    fn opening_a_favorite_flies_there_and_follows_its_radar() {
        let mut s = State::new();
        s.favorites.clear();
        place(&mut s, geo::site("KTLX").unwrap());
        let miami = geo::site("KAMX").unwrap();
        s.favorites.push(Favorite::capture("Miami", Camera::around(miami.at, 90_000.0, s.size), miami, false));
        s.open_favorite(0);
        assert_eq!(s.site.id, "KAMX");
        let flight = s.flight.expect("the map flies to the favorite");
        assert!((flight.to.center.lat() - miami.at.lat()).abs() < 0.05);
        assert!((flight.to.center.lon() - miami.at.lon()).abs() < 0.05);
    }

    #[test]
    fn a_national_favorite_returns_to_the_saved_country_view() {
        let mut s = State::new();
        s.favorites.clear();
        s.size = [1280.0, 820.0];
        s.camera = geo::country(s.size);
        s.national = true;
        s.favorites_panel = Some(FavoritesPanel { name: TextEdit::default(), index: 0, naming: true, confirm_delete: None, confirm_choice: 0 });
        s.favorites_panel.as_mut().unwrap().name.replace_text("United States");
        s.save_favorite();
        place(&mut s, geo::site("KTLX").unwrap());
        s.open_favorite(0);
        let flight = s.flight.expect("the map flies to the country");
        assert!((flight.to.zoom - geo::country(s.size).zoom).abs() < 0.2);
        s.camera = flight.to;
        s.update_view();
        assert!(s.national);
    }

    #[test]
    fn the_switcher_lists_matching_favorites_ahead_of_radars() {
        let mut s = State::new();
        s.favorites.clear();
        place(&mut s, geo::site("KTLX").unwrap());
        s.favorites.push(Favorite::capture("Home", s.camera, s.site, false));
        s.picker = Some(Picker { query: TextEdit::default(), index: 0 });
        s.picker.as_mut().unwrap().query.replace_text("home");
        match s.choices().first() {
            Some(Choice::Favorite(0)) => {}
            other => panic!("expected Home first, got {:?}", other.map(|c| match c {
                Choice::Favorite(i) => format!("favorite {i}"),
                Choice::Radar(site) => site.id.to_string(),
            })),
        }
        s.picker.as_mut().unwrap().query.replace_text("KTLX");
        assert!(s.choices().iter().any(|c| matches!(c, Choice::Radar(site) if site.id == "KTLX")));
        assert!(!s.choices().iter().any(|c| matches!(c, Choice::Favorite(_))));
    }

    #[test]
    fn removing_a_favorite_drops_it_from_the_list() {
        let mut s = State::new();
        s.favorites.clear();
        place(&mut s, geo::site("KTLX").unwrap());
        s.favorites.push(Favorite::capture("Home", s.camera, s.site, false));
        s.favorites.push(Favorite::capture("Work", s.camera, s.site, false));
        s.remove_favorite(0);
        assert_eq!(s.favorites.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Work"]);
    }

    fn press(s: &mut State, key: Key) -> bool {
        s.apply_favorites_key(&key)
    }

    #[test]
    fn arrows_move_through_save_and_favorites_without_leaving_the_menu() {
        let mut s = State::new();
        s.favorites.clear();
        place(&mut s, geo::site("KTLX").unwrap());
        s.favorites.push(Favorite::capture("Home", s.camera, s.site, false));
        s.favorites.push(Favorite::capture("Work", s.camera, s.site, false));
        s.favorites_panel = Some(FavoritesPanel { name: TextEdit::default(), index: 0, naming: false, confirm_delete: None, confirm_choice: 0 });
        s.tilts = vec![0.5, 1.8];
        s.tilt = 0.5;
        assert!(press(&mut s, Key::Down));
        assert_eq!(s.favorites_panel.as_ref().unwrap().index, 1);
        assert!(press(&mut s, Key::Down));
        assert_eq!(s.favorites_panel.as_ref().unwrap().index, 2);
        assert!(press(&mut s, Key::Down));
        assert_eq!(s.favorites_panel.as_ref().unwrap().index, 2, "the last favorite stays highlighted");
        assert!(press(&mut s, Key::Up));
        assert_eq!(s.favorites_panel.as_ref().unwrap().index, 1);
        assert!(press(&mut s, Key::Left) && press(&mut s, Key::Right));
        assert_eq!(s.tilt, 0.5, "tilt stays put while the menu is open");
        assert!(s.at_newest());
    }

    #[test]
    fn enter_on_save_this_view_opens_the_name_prompt() {
        let mut s = State::new();
        s.favorites.clear();
        place(&mut s, geo::site("KTLX").unwrap());
        s.favorites_panel = Some(FavoritesPanel { name: TextEdit::default(), index: 0, naming: false, confirm_delete: None, confirm_choice: 0 });
        assert!(press(&mut s, Key::Enter));
        let panel = s.favorites_panel.as_ref().unwrap();
        assert!(panel.naming);
        assert!(panel.name.focused);
        assert!(!panel.name.text.is_empty());
    }

    #[test]
    fn enter_opens_the_highlighted_favorite() {
        let mut s = State::new();
        s.favorites.clear();
        place(&mut s, geo::site("KTLX").unwrap());
        let miami = geo::site("KAMX").unwrap();
        s.favorites.push(Favorite::capture("Miami", Camera::around(miami.at, 90_000.0, s.size), miami, false));
        s.favorites_panel = Some(FavoritesPanel { name: TextEdit::default(), index: 1, naming: false, confirm_delete: None, confirm_choice: 0 });
        assert!(press(&mut s, Key::Enter));
        assert!(s.favorites_panel.is_none());
        assert_eq!(s.site.id, "KAMX");
    }

    #[test]
    fn escape_leaves_the_name_prompt_then_closes_the_menu() {
        let mut s = State::new();
        s.favorites.clear();
        place(&mut s, geo::site("KTLX").unwrap());
        s.start_naming_favorite();
        assert!(s.favorites_panel.as_ref().unwrap().naming);
        assert!(press(&mut s, Key::Escape));
        let panel = s.favorites_panel.as_ref().expect("escape from the prompt returns to the menu");
        assert!(!panel.naming);
        assert_eq!(panel.index, 0);
        assert!(press(&mut s, Key::Escape));
        assert!(s.favorites_panel.is_none());
    }

    #[test]
    fn enter_saves_the_name_prompt() {
        let mut s = State::new();
        s.favorites.clear();
        place(&mut s, geo::site("KTLX").unwrap());
        s.start_naming_favorite();
        s.favorites_panel.as_mut().unwrap().name.replace_text("Home");
        assert!(press(&mut s, Key::Enter));
        assert_eq!(s.favorites[0].name, "Home");
        assert!(!s.favorites_panel.as_ref().unwrap().naming);
    }

    #[test]
    fn navigation_keys_stay_with_the_favorites_menu() {
        for key in [Key::Up, Key::Down, Key::Left, Key::Right, Key::Enter, Key::Escape] {
            assert!(State::favorites_nav_key(&key));
        }
        assert!(!State::favorites_nav_key(&Key::Text("f".into())));
    }

    #[test]
    fn enter_saves_from_the_name_prompt_and_closes_it() {
        let mut s = State::new();
        s.favorites.clear();
        place(&mut s, geo::site("KTLX").unwrap());
        s.start_naming_favorite();
        s.favorites_panel.as_mut().unwrap().name.replace_text("Cabin");
        assert!(press(&mut s, Key::Enter));
        assert_eq!(s.favorites.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Cabin"]);
        let panel = s.favorites_panel.as_ref().expect("saving returns to the menu");
        assert!(!panel.naming);
    }

    #[test]
    fn delete_asks_before_removing_the_highlighted_favorite() {
        let mut s = State::new();
        s.favorites.clear();
        place(&mut s, geo::site("KTLX").unwrap());
        s.favorites.push(Favorite::capture("Home", s.camera, s.site, false));
        s.favorites.push(Favorite::capture("Work", s.camera, s.site, false));
        s.favorites_panel = Some(FavoritesPanel { name: TextEdit::default(), index: 0, naming: false, confirm_delete: None, confirm_choice: 0 });
        assert!(press(&mut s, Key::Delete));
        assert!(s.favorites_panel.as_ref().unwrap().confirm_delete.is_none(), "Save this view ignores Delete");
        assert_eq!(s.favorites.len(), 2);
        press(&mut s, Key::Down);
        assert!(press(&mut s, Key::Backspace));
        assert_eq!(s.favorites_panel.as_ref().unwrap().confirm_delete, Some(0));
        assert_eq!(s.favorites_panel.as_ref().unwrap().confirm_choice, 1, "Delete is highlighted by default");
        assert_eq!(s.favorites.len(), 2, "the favorite stays until the prompt is confirmed");
        assert!(press(&mut s, Key::Escape));
        assert!(s.favorites_panel.as_ref().unwrap().confirm_delete.is_none());
        assert_eq!(s.favorites.len(), 2);
        assert!(press(&mut s, Key::Delete));
        assert!(press(&mut s, Key::Left));
        assert_eq!(s.favorites_panel.as_ref().unwrap().confirm_choice, 0);
        assert!(press(&mut s, Key::Enter));
        assert_eq!(s.favorites.len(), 2, "Enter on Cancel leaves the favorite");
        assert!(s.favorites_panel.as_ref().unwrap().confirm_delete.is_none());
        assert!(press(&mut s, Key::Delete));
        assert_eq!(s.favorites_panel.as_ref().unwrap().confirm_choice, 1);
        assert!(press(&mut s, Key::Right));
        assert_eq!(s.favorites_panel.as_ref().unwrap().confirm_choice, 1);
        assert!(press(&mut s, Key::Enter));
        assert_eq!(s.favorites.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Work"]);
        assert!(s.favorites_panel.as_ref().unwrap().confirm_delete.is_none());
    }

    #[test]
    fn confirmation_arrows_and_enter_stay_in_the_dialog() {
        let mut s = State::new();
        s.favorites.clear();
        place(&mut s, geo::site("KTLX").unwrap());
        s.favorites.push(Favorite::capture("Home", s.camera, s.site, false));
        s.favorites_panel = Some(FavoritesPanel { name: TextEdit::default(), index: 1, naming: false, confirm_delete: None, confirm_choice: 0 });
        s.tilts = vec![0.5, 1.8];
        s.tilt = 0.5;
        s.ask_delete_favorite(0);
        assert_eq!(s.favorites_panel.as_ref().unwrap().confirm_choice, 1);
        assert!(s.favorites_holds_key(&Key::Left) && s.favorites_holds_key(&Key::Right) && s.favorites_holds_key(&Key::Enter));
        assert!(press(&mut s, Key::Left) && press(&mut s, Key::Up) && press(&mut s, Key::Down));
        assert_eq!(s.favorites_panel.as_ref().unwrap().confirm_choice, 0);
        assert!(press(&mut s, Key::Right));
        assert_eq!(s.favorites_panel.as_ref().unwrap().confirm_choice, 1);
        assert_eq!(s.tilt, 0.5);
        assert!(s.at_newest());
        assert_eq!(s.favorites.len(), 1);
    }

    #[test]
    fn backspace_and_delete_edit_the_name_instead_of_the_menu() {
        let mut s = State::new();
        s.favorites.clear();
        place(&mut s, geo::site("KTLX").unwrap());
        s.favorites.push(Favorite::capture("Home", s.camera, s.site, false));
        s.start_naming_favorite();
        assert!(!press(&mut s, Key::Backspace));
        assert!(!press(&mut s, Key::Delete));
        assert!(!s.favorites_holds_key(&Key::Backspace));
        assert!(!s.favorites_holds_key(&Key::Delete));
        assert!(s.favorites_panel.as_ref().unwrap().naming);
        assert_eq!(s.favorites.len(), 1);
        s.cancel_save_favorite();
        assert!(s.favorites_holds_key(&Key::Delete));
    }
}
