use std::{io::Read, time::Duration};

use jiff::ZonedDateTime;
use reqwest::{blocking::Client, redirect::Policy};

use crate::editor::{Editor, Mode, Pending};

impl Editor {
    pub fn startup_clock_row(&self, cols: usize, rows: usize) -> Option<usize> {
        (self.ghosttext_source.is_none()
            && self.path.as_os_str().is_empty()
            && self.buffer.text().is_empty()
            && matches!(self.mode(), Mode::Normal | Mode::Insert)
            && self.pending() == Pending::None
            && cols >= "2026-12-05 (Sat) 12:34".len() + 2
            && rows >= 3)
            .then_some(rows / 2)
    }
}

pub fn clock() -> (String, Duration) {
    let now = ZonedDateTime::now();
    let next = Duration::from_secs((60 - now.second()) as u64)
        - Duration::from_nanos(now.subsec_nanosecond() as u64);
    (now.strftime("%Y-%m-%d (%a) %H:%M").to_string(), next)
}

pub enum Weather<T> {
    Idle,
    Fetching(T),
    Ready(String),
    Unavailable,
}

impl<T> Weather<T> {
    pub fn line(&self) -> Option<&str> {
        match self {
            Self::Ready(line) => Some(line),
            _ => None,
        }
    }
}

impl<T> From<Option<String>> for Weather<T> {
    fn from(line: Option<String>) -> Self {
        line.map_or(Self::Unavailable, Self::Ready)
    }
}

pub fn fetch_weather() -> Option<String> {
    let client = Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(Policy::none())
        .build()
        .ok()?;
    let response = client.get("https://wttr.in/?m&format=3").send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut text = String::new();
    response.take(513).read_to_string(&mut text).ok()?;
    weather_line(&text).map(str::to_owned)
}

fn weather_line(text: &str) -> Option<&str> {
    let line = text.trim();
    if text.len() > 512 || !line.ends_with("°C") || line.chars().any(char::is_control) {
        return None;
    }
    if let Some((location, conditions)) = line.split_once(':')
        && let Some((lat, lon)) = location.split_once(',')
        && let (Ok(lat), Ok(lon)) = (lat.trim().parse::<f64>(), lon.trim().parse::<f64>())
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
    {
        return Some(conditions.trim_start());
    }
    Some(line)
}

#[test]
fn startup_weather_hides_coordinates_but_keeps_named_places() {
    assert_eq!(weather_line("37.751000,-97.822000: ☁️  +7°C\n"), Some("☁️  +7°C"));
    assert_eq!(weather_line("Tokyo, Japan: ☀️  +13°C\n"), Some("Tokyo, Japan: ☀️  +13°C"));
    assert_eq!(weather_line("Tokyo: \x1b[31m+13°C"), None);
}
