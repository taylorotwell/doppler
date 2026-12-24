//! Named places the map can return to, kept with the rest of Doppler's data.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::geo::{self, Camera, MAX_ZOOM, MIN_ZOOM, PLACES, Point, Site};

const FILE: &str = "favorites";
/// Longest name a favorite keeps.
pub const NAME_LIMIT: usize = 40;
/// How close the camera must sit to count as already showing a favorite.
const SAME_M: f64 = 1_500.0;
const SAME_ZOOM: f64 = 0.25;

/// A saved view: a name, where the map was looking, and the radar that belonged with it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Favorite {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    pub zoom: f64,
    /// The radar on show, if the view was not the whole country.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(default)]
    pub national: bool,
}

impl Favorite {
    /// The view as it stands, under `name`.
    pub fn capture(name: impl Into<String>, camera: Camera, site: &Site, national: bool) -> Self {
        Self {
            name: clip_name(name),
            lat: camera.center.lat(),
            lon: camera.center.lon(),
            zoom: camera.zoom.clamp(MIN_ZOOM, MAX_ZOOM),
            site: (!national).then(|| site.id.to_string()),
            national,
        }
    }

    pub fn at(&self) -> Point {
        Point::from_lat_lon(self.lat, self.lon)
    }

    pub fn camera(&self) -> Camera {
        Camera { center: self.at(), zoom: self.zoom.clamp(MIN_ZOOM, MAX_ZOOM) }
    }

    /// The radar to follow: the one saved with the view, else the nearest to it.
    pub fn radar(&self) -> &'static Site {
        self.site.as_deref().and_then(geo::site).unwrap_or_else(|| geo::nearest_site(self.at()))
    }

    pub fn matches(&self, query: &str) -> bool {
        query.is_empty() || self.name.to_lowercase().contains(query)
    }

    /// Whether the map is already looking at this favorite.
    pub fn showing(&self, camera: Camera, national: bool) -> bool {
        self.national == national && (self.zoom - camera.zoom).abs() <= SAME_ZOOM && geo::distance_bearing(self.at(), camera.center).0 <= SAME_M
    }

    fn sane(&self) -> bool {
        !self.name.trim().is_empty()
            && self.lat.is_finite()
            && self.lon.is_finite()
            && (-90.0..=90.0).contains(&self.lat)
            && (-180.0..=180.0).contains(&self.lon)
            && self.zoom.is_finite()
    }
}

/// A short name for the view: the whole country, a nearby city, or the radar.
pub fn suggested_name(camera: Camera, site: &Site, national: bool) -> String {
    if national {
        return "United States".into();
    }
    const CITY: u32 = 20_000;
    const NEAR_M: f64 = 80_000.0;
    let city = PLACES
        .iter()
        .take_while(|p| p.population >= CITY)
        .min_by(|a, b| geo::distance_bearing(a.at, camera.center).0.total_cmp(&geo::distance_bearing(b.at, camera.center).0));
    match city.filter(|p| geo::distance_bearing(p.at, camera.center).0 < NEAR_M) {
        Some(place) => place.name.to_string(),
        None => site.name.to_string(),
    }
}

pub fn clip_name(name: impl Into<String>) -> String {
    name.into().trim().chars().take(NAME_LIMIT).collect()
}

/// Adds `favorite`, replacing one already saved under the same name.
pub fn remember(favorites: &mut Vec<Favorite>, favorite: Favorite) {
    if favorite.name.is_empty() {
        return;
    }
    if let Some(existing) = favorites.iter_mut().find(|f| f.name.eq_ignore_ascii_case(&favorite.name)) {
        *existing = favorite;
    } else {
        favorites.push(favorite);
    }
}

pub fn file() -> Option<PathBuf> {
    Some(rune::dirs::AppDirs::new("doppler")?.data().join(FILE))
}

pub fn load() -> Vec<Favorite> {
    file().map(|path| load_from(&path)).unwrap_or_default()
}

pub fn load_from(path: &Path) -> Vec<Favorite> {
    let Ok(bytes) = std::fs::read(path) else { return Vec::new() };
    serde_json::from_slice::<Vec<Favorite>>(&bytes).unwrap_or_default().into_iter().filter(Favorite::sane).map(clean).collect()
}

/// Remembers the list for the next launch. Losing it costs only the names.
pub fn save(favorites: &[Favorite]) {
    if let Some(path) = file() {
        save_to(&path, favorites);
    }
}

pub fn save_to(path: &Path, favorites: &[Favorite]) {
    path.parent().map(std::fs::create_dir_all);
    if let Ok(json) = serde_json::to_vec_pretty(favorites) {
        std::fs::write(path, json).ok();
    }
}

fn clean(mut favorite: Favorite) -> Favorite {
    favorite.name = clip_name(favorite.name);
    favorite.zoom = favorite.zoom.clamp(MIN_ZOOM, MAX_ZOOM);
    favorite
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo;

    fn camera() -> Camera {
        Camera { center: geo::site("KTLX").unwrap().at, zoom: 15.0 }
    }

    #[test]
    fn a_saved_view_round_trips_through_json() {
        let dir = std::env::temp_dir().join(format!("doppler-favorites-{}", std::process::id()));
        let path = dir.join("favorites");
        let site = geo::site("KTLX").unwrap();
        let saved = vec![Favorite::capture("Home", camera(), site, false), Favorite::capture("United States", geo::country([1280.0, 820.0]), site, true)];
        save_to(&path, &saved);
        let loaded = load_from(&path);
        assert_eq!(loaded.len(), saved.len());
        for (got, want) in loaded.iter().zip(&saved) {
            assert_eq!((&got.name, &got.site, got.national), (&want.name, &want.site, want.national));
            assert!((got.lat - want.lat).abs() < 1e-12 && (got.lon - want.lon).abs() < 1e-12);
            assert!((got.zoom - want.zoom).abs() < 1e-12);
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn load_skips_broken_entries_and_missing_files() {
        let dir = std::env::temp_dir().join(format!("doppler-favorites-bad-{}", std::process::id()));
        let path = dir.join("favorites");
        assert!(load_from(&path).is_empty());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, r#"[{"name":"","lat":0,"lon":0,"zoom":15},{"name":"Home","lat":35.3,"lon":-97.3,"zoom":15,"site":"KTLX"}]"#).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "Home");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn remembering_replaces_the_same_name() {
        let site = geo::site("KTLX").unwrap();
        let mut favorites = Vec::new();
        remember(&mut favorites, Favorite::capture("Home", camera(), site, false));
        remember(&mut favorites, Favorite::capture("home", Camera { zoom: 14.0, ..camera() }, site, false));
        assert_eq!(favorites.len(), 1);
        assert_eq!(favorites[0].zoom, 14.0);
        assert_eq!(favorites[0].name, "home");
    }

    #[test]
    fn a_nearby_city_names_the_view() {
        let site = geo::site("KTLX").unwrap();
        let name = suggested_name(Camera { center: site.at, zoom: 15.0 }, site, false);
        assert!(!name.is_empty());
        assert_eq!(suggested_name(geo::country([1280.0, 820.0]), site, true), "United States");
    }

    #[test]
    fn a_favorite_picks_its_saved_radar_or_the_nearest() {
        let site = geo::site("KTLX").unwrap();
        let mut favorite = Favorite::capture("Home", camera(), site, false);
        assert_eq!(favorite.radar().id, "KTLX");
        favorite.site = Some("NONE".into());
        assert_eq!(favorite.radar().id, geo::nearest_site(favorite.at()).id);
        favorite.site = None;
        assert_eq!(favorite.radar().id, "KTLX");
    }
}
