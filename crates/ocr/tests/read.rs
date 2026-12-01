use wayrecall_ocr::{Line, Ocr, Picture};

struct Image {
    data: Vec<u8>,
    width: usize,
    height: usize,
}

impl Image {
    fn load(name: &str) -> Self {
        let path = format!("{}/tests/{name}.png", env!("CARGO_MANIFEST_DIR"));
        let image = image::open(path).unwrap().to_rgb8();
        Self {
            width: image.width() as usize,
            height: image.height() as usize,
            data: image.into_raw(),
        }
    }

    fn plain(width: usize, height: usize) -> Self {
        Self {
            data: vec![255; width * height * 3],
            width,
            height,
        }
    }

    fn picture(&self) -> Picture<'_> {
        Picture {
            data: &self.data,
            width: self.width,
            height: self.height,
        }
    }

    /// Copies `rows` rows from `from` to `to`.
    fn copy_rows(&mut self, from: usize, to: usize, rows: usize) {
        let stride = self.width * 3;
        self.data
            .copy_within(from * stride..(from + rows) * stride, to * stride);
    }
}

fn text(lines: &[Line]) -> String {
    lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

const EXPECTED: [&str; 5] = [
    "Perché la città è più bella di lunedì",
    "Fattura n. 2026/0412 totale € 1.250,00",
    "git commit -m \"corregge il backup\"",
    "mario.rossi@example.com 02 1234567",
    "Università, qualità e attività virtù",
];

#[test]
fn reads_italian_light_and_dark() {
    for threads in [1, 3] {
        let mut ocr = Ocr::new(threads).unwrap();
        for name in ["light", "dark"] {
            let image = Image::load(name);
            let lines = ocr.read(&image.picture()).unwrap();
            let words: Vec<&str> = EXPECTED.iter().flat_map(|l| l.split(' ')).collect();
            let got = text(&lines);
            let found = words.iter().filter(|w| got.contains(**w)).count();
            assert!(
                found + 2 >= words.len(),
                "{found} of {}:\n{got}",
                words.len()
            );
            assert!(lines.is_sorted_by_key(|l| l.place.top));
            for l in &lines {
                assert!(l.place.right <= image.width && l.place.bottom <= image.height);
            }
        }
    }
}

#[test]
fn only_changed_lines_are_read_again() {
    let mut ocr = Ocr::new(2).unwrap();
    let image = Image::load("light");
    let first = ocr.read(&image.picture()).unwrap();
    assert!(ocr.lines_read() >= 5, "{}", ocr.lines_read());
    assert_eq!(ocr.read(&image.picture()).unwrap(), first);
    assert_eq!(ocr.lines_read(), 0);

    // One line replaced by a copy of another, at the same place.
    let mut changed = Image::load("light");
    changed.copy_rows(14, 14 + 34, 30);
    let second = ocr.read(&changed.picture()).unwrap();
    assert!(ocr.lines_read() <= 1, "{}", ocr.lines_read());
    assert_eq!(second.iter().filter(|l| l.text == first[0].text).count(), 2);

    // Scrolled by an odd number of rows: nothing new to read.
    let mut scrolled = Image::load("light");
    let height = scrolled.height;
    scrolled.copy_rows(7, 0, height - 7);
    let third = ocr.read(&scrolled.picture()).unwrap();
    assert!(ocr.lines_read() <= 1, "{} read", ocr.lines_read());
    assert_eq!(text(&third), text(&first));
}

#[test]
fn a_single_changed_pixel_is_not_mistaken_for_a_known_line() {
    let mut ocr = Ocr::new(1).unwrap();
    let mut image = Image::load("light");
    let lines = ocr.read(&image.picture()).unwrap();
    let p = lines[1].place;
    let at = ((p.top + p.bottom) / 2 * image.width + (p.left + p.right) / 2) * 3;
    image.data[at] ^= 0x40;
    ocr.read(&image.picture()).unwrap();
    assert!(ocr.lines_read() >= 1);
}

#[test]
fn odd_pictures() {
    let mut ocr = Ocr::new(1).unwrap();
    for (w, h) in [(1, 1), (3, 2000), (2000, 3), (33, 31), (640, 480)] {
        let image = Image::plain(w, h);
        assert!(ocr.read(&image.picture()).unwrap().is_empty(), "{w}x{h}");
    }
    let image = Image::plain(10, 10);
    for (width, height) in [(0, 10), (10, 0), (11, 10), (10, 9)] {
        let bad = Picture {
            data: &image.data,
            width,
            height,
        };
        assert!(ocr.read(&bad).is_err());
    }
    assert!(Ocr::new(0).is_err());
}

/// A dense terminal scrolled by three lines of 16 pixels.
#[test]
fn scrolling_text_is_not_read_again() {
    let mut ocr = Ocr::new(2).unwrap();
    let before = ocr.read(&Image::load("scroll-a").picture()).unwrap();
    assert!(ocr.lines_read() >= 20, "{}", ocr.lines_read());
    let after = ocr.read(&Image::load("scroll-b").picture()).unwrap();
    assert!(
        ocr.lines_read() <= 6,
        "{} of {} read again",
        ocr.lines_read(),
        after.len()
    );
    // What was not read again is still the right text.
    let known = text(&before);
    let kept = after.iter().filter(|l| known.contains(&l.text)).count();
    assert!(kept + 6 >= after.len(), "{kept} of {}", after.len());
}
