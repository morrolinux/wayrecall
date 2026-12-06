//! What a label such as "Password" or "PIN" points to: the word after it on
//! the same line, or the line to its right or under it, as in forms and
//! password managers.

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

use crate::model::{words, Model};
use crate::rules::wordy;

const LABEL: &str = r"(?:password|passwort|passwd|passcode|passphrase|pin(?: code)?|otp|one[- ]time (?:code|password)|verification code|security code|codice(?: di verifica| otp| pin)?|mot de passe|contrase(?:ñ|n)a|senha|parola d'ordine|cvv|cvc|api key|secret key|token)";

/// A label ending the line: what it names is elsewhere.
static ALONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(?i)(?:^|[^\w'])(?:{LABEL})[ \t]*[:*]?[ \t]*$")).expect("pattern")
});

/// A label and one word ending the line: a field read with its label.
static WITH_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)(?:^|[^\w'])(?:{LABEL})[ \t]*[:*]?[ \t]+(?P<s>\S+)[ \t]*$"
    ))
    .expect("pattern")
});

pub(crate) fn alone(line: &str) -> bool {
    ALONE.is_match(line)
}

/// The word after a label on the same line.
pub(crate) fn with_value(line: &str) -> Option<Range<usize>> {
    WITH_VALUE
        .captures(line)
        .map(|c| c.name("s").expect("group").range())
}

/// The first word of a line a label points to.
pub(crate) fn value(line: &str) -> Option<Range<usize>> {
    words(line).next().map(|(range, _)| range)
}

/// Whether the word near a label is likely what it names: a PIN or a code,
/// letters with digits or signs, or surprising enough. Not dots hiding a
/// password, nor an ordinary word: "Password Reset".
pub(crate) fn likely(word: &str, model: Option<&Model>, bits: f64) -> bool {
    let chars = word.chars().count();
    if word.chars().all(|c| "•●*·∙⋅◦".contains(c)) || chars < 4 {
        return false;
    }
    if word.chars().all(|c| c.is_ascii_digit()) {
        return chars <= 10;
    }
    let letters = word.chars().any(char::is_alphabetic);
    let digits = word.chars().any(|c| c.is_ascii_digit());
    let signs = word.chars().any(|c| !c.is_alphanumeric());
    if (letters && digits) || signs {
        return true;
    }
    match model.filter(|m| m.ready()) {
        Some(model) => model.surprise(word) >= bits,
        None => !wordy(word),
    }
}

/// Left, top, width and height in pixels.
pub type Place = [u32; 4];

/// The line a label on its own points to: the nearest to its right on the
/// same row, or under it within a few rows and roughly aligned.
pub(crate) fn pointed(label: Place, others: &[(usize, Place)]) -> Option<usize> {
    let [lx, ly, lw, lh] = label.map(i64::from);
    let (l_mid, l_right, l_bottom) = (ly + lh / 2, lx + lw, ly + lh);
    others
        .iter()
        .filter_map(|&(i, place)| {
            let [x, y, w, h] = place.map(i64::from);
            let mid = y + h / 2;
            let right_of = (mid - l_mid).abs() <= lh.max(h) / 2 && x >= l_right - lh / 2;
            let under = y >= l_bottom - lh / 4
                && y - l_bottom <= 3 * lh
                && x < lx + lw.max(10 * lh)
                && x + w > lx - 2 * lh;
            let distance = if right_of {
                x - l_right
            } else if under {
                y - l_bottom
            } else {
                return None;
            };
            Some((distance.max(0), i))
        })
        .min()
        .map(|(_, i)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert!(alone("Password"));
        assert!(alone("  Password:"));
        assert!(alone("Codice di verifica *"));
        assert!(!alone("Forgot your password?"));
        assert!(!alone("Change password now"));
        assert_eq!(
            with_value("Password: x9!kQ").map(|r| &"Password: x9!kQ"[r]),
            Some("x9!kQ")
        );
        assert!(with_value("Password must be long").is_none());
    }

    #[test]
    fn likely_values() {
        for yes in ["364wh0d5", "hunter2", "1234", "481920", "Juventus2019!"] {
            assert!(likely(yes, None, 4.5), "{yes}");
        }
        for no in ["••••••••", "Reset", "Show", "123", "12345678901"] {
            assert!(!likely(no, None, 4.5), "{no}");
        }
    }

    #[test]
    fn right_of_or_under() {
        let label = [100, 100, 80, 20];
        let right = (1, [200, 102, 120, 20]);
        let under = (2, [100, 126, 200, 20]);
        let far = (3, [100, 400, 200, 20]);
        let left = (4, [0, 100, 60, 20]);
        assert_eq!(pointed(label, &[under, right, far, left]), Some(2));
        assert_eq!(pointed(label, &[right, far, left]), Some(1));
        assert_eq!(pointed(label, &[far, left]), None);
    }
}
