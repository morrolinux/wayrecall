//! What was recorded, cut into scenes: stretches of time in which the same
//! thing went on. No user interface here.

mod catalog;
mod cut;
mod search;
pub mod video;

pub use catalog::{Catalog, Day, Page, Said, Shot, Sound};
pub use cut::{cut, Params, Scene};
pub use search::{search, spans, Filter, Match, Result as SceneHit};

/// Text from the screen is whatever was there: it must not control what shows
/// it.
pub fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            let hidden = c.is_control()
                || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
            if hidden {
                '\u{fffd}'
            } else {
                c
            }
        })
        .collect()
}
