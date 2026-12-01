//! The screens in their places. Dragging an edge makes what is on one side of
//! it larger; nothing ever overlaps.

use eframe::egui::{pos2, Pos2, Rect};

/// A place on the desktop, and a name.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub name: String,
    pub place: [i32; 4],
}

/// Without known places: side by side.
pub fn in_a_row(names: &[String]) -> Vec<Placed> {
    let columns = (names.len() as f64).sqrt().ceil().max(1.0) as usize;
    names
        .iter()
        .enumerate()
        .map(|(i, name)| Placed {
            name: name.clone(),
            place: [
                (i % columns) as i32 * 1920,
                (i / columns) as i32 * 1080,
                1920,
                1080,
            ],
        })
        .collect()
}

/// Edges along one axis, and how large each step between them is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Axis {
    edges: Vec<i32>,
    sizes: Vec<f32>,
    /// In the desktop's own units.
    length: f32,
}

const SMALLEST: f32 = 0.04;

impl Axis {
    /// From start and end of every screen. Where there is none, as between two
    /// with another left out, no room is taken.
    fn new(spans: &[(i32, i32)]) -> Self {
        let mut edges: Vec<i32> = spans.iter().flat_map(|(a, b)| [*a, *b]).collect();
        edges.sort_unstable();
        edges.dedup();
        let sizes: Vec<f32> = edges
            .windows(2)
            .map(|w| {
                let covered = spans.iter().any(|(a, b)| *a <= w[0] && *b >= w[1]);
                if covered {
                    w[1].saturating_sub(w[0]) as f32
                } else {
                    0.0
                }
            })
            .collect();
        let length = sizes.iter().sum();
        let mut axis = Self {
            edges,
            sizes,
            length,
        };
        axis.normalize();
        axis
    }

    fn normalize(&mut self) {
        let total: f32 = self.sizes.iter().sum();
        if total > 0.0 {
            self.sizes.iter_mut().for_each(|s| *s /= total);
        }
    }

    /// From 0 to 1.
    fn at(&self, edge: i32) -> f32 {
        let i = self.edges.iter().position(|e| *e == edge).unwrap_or(0);
        self.sizes[..i].iter().sum()
    }

    /// Moves inner edge `i`: what is before grows, what is after shrinks.
    fn drag(&mut self, i: usize, by: f32) {
        // Steps without room stay so.
        let before = (0..i.min(self.sizes.len()))
            .rev()
            .find(|k| self.sizes[*k] > 0.0);
        let after = (i..self.sizes.len()).find(|k| self.sizes[*k] > 0.0);
        let (Some(before), Some(after)) = (before, after) else {
            return;
        };
        let (a, b) = (self.sizes[before], self.sizes[after]);
        let by = by.clamp((SMALLEST - a).min(0.0), (b - SMALLEST).max(0.0));
        self.sizes[before] += by;
        self.sizes[after] -= by;
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub screens: Vec<Placed>,
    x: Axis,
    y: Axis,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edge {
    /// Between left and right.
    X(usize),
    Y(usize),
}

impl Layout {
    pub fn new(screens: Vec<Placed>) -> Self {
        let spans = |i: usize| -> Vec<(i32, i32)> {
            screens
                .iter()
                .map(|s| (s.place[i], s.place[i].saturating_add(s.place[i + 2].max(1))))
                .collect()
        };
        Self {
            x: Axis::new(&spans(0)),
            y: Axis::new(&spans(1)),
            screens,
        }
    }

    /// Width to height of the whole desktop.
    fn ratio(&self) -> f32 {
        self.x.length.max(1.0) / self.y.length.max(1.0)
    }

    /// As large as fits.
    pub fn area(&self, within: Rect) -> Rect {
        let width = within.width().min(within.height() * self.ratio());
        Rect::from_center_size(
            within.center(),
            eframe::egui::vec2(width, width / self.ratio()),
        )
    }

    pub fn rect(&self, screen: &Placed, area: Rect) -> Rect {
        let [x, y, w, h] = screen.place;
        let at = |x: i32, y: i32| -> Pos2 {
            pos2(
                area.left() + self.x.at(x) * area.width(),
                area.top() + self.y.at(y) * area.height(),
            )
        };
        Rect::from_min_max(
            at(x, y),
            at(x.saturating_add(w.max(1)), y.saturating_add(h.max(1))),
        )
    }

    /// Edges that can be dragged, each with where it is.
    pub fn edges(&self, area: Rect) -> Vec<(Edge, Rect)> {
        const REACH: f32 = 4.0;
        let mut out = Vec::new();
        for (i, edge) in self.x.edges.iter().enumerate() {
            if i > 0 && i < self.x.sizes.len() {
                let x = area.left() + self.x.at(*edge) * area.width();
                // Only as long as some screen ends there.
                for s in &self.screens {
                    let r = self.rect(s, area);
                    if s.place[0] == *edge || s.place[0].saturating_add(s.place[2].max(1)) == *edge
                    {
                        let bar = Rect::from_x_y_ranges(x - REACH..=x + REACH, r.y_range());
                        out.push((Edge::X(i), bar));
                    }
                }
            }
        }
        for (i, edge) in self.y.edges.iter().enumerate() {
            if i > 0 && i < self.y.sizes.len() {
                let y = area.top() + self.y.at(*edge) * area.height();
                for s in &self.screens {
                    let r = self.rect(s, area);
                    if s.place[1] == *edge || s.place[1].saturating_add(s.place[3].max(1)) == *edge
                    {
                        let bar = Rect::from_x_y_ranges(r.x_range(), y - REACH..=y + REACH);
                        out.push((Edge::Y(i), bar));
                    }
                }
            }
        }
        out
    }

    /// By a share of the whole.
    pub fn drag(&mut self, edge: Edge, by: f32) {
        match edge {
            Edge::X(i) => self.x.drag(i, by),
            Edge::Y(i) => self.y.drag(i, by),
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(std::mem::take(&mut self.screens));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(name: &str, place: [i32; 4]) -> Placed {
        Placed {
            name: name.into(),
            place,
        }
    }

    /// Three in a row and one above, off the grid.
    fn four() -> Layout {
        Layout::new(vec![
            screen("DP-2", [0, 0, 1920, 1080]),
            screen("DP-1", [1920, 0, 1920, 1080]),
            screen("DP-4", [3840, 0, 1920, 1080]),
            screen("DP-3", [2304, -864, 1536, 864]),
        ])
    }

    fn area() -> Rect {
        Rect::from_min_max(pos2(10.0, 20.0), pos2(586.0, 214.4))
    }

    fn overlap(l: &Layout) -> bool {
        let rects: Vec<Rect> = l.screens.iter().map(|s| l.rect(s, area())).collect();
        rects.iter().enumerate().any(|(i, a)| {
            rects[..i]
                .iter()
                .any(|b| a.shrink(0.1).intersects(b.shrink(0.1)))
        })
    }

    #[test]
    fn as_on_the_desktop() {
        let l = four();
        let r = l.rect(&l.screens[3], area());
        assert!((r.left() - (10.0 + 230.4)).abs() < 0.1 && (r.top() - 20.0).abs() < 0.1);
        assert!((r.width() / r.height() - 1536.0 / 864.0).abs() < 0.01);
        assert!(!overlap(&l));
        // It fits, whatever the window.
        let wide = Rect::from_min_max(pos2(0.0, 0.0), pos2(5000.0, 100.0));
        assert!(wide.contains_rect(l.area(wide).shrink(0.1)));
    }

    #[test]
    fn dragging_never_overlaps_or_hides() {
        let mut l = four();
        let edges = l.edges(area());
        assert!(!edges.is_empty());
        for (edge, _) in edges {
            for by in [0.5, -3.0, 0.2, 9.0] {
                l.drag(edge, by);
                assert!(!overlap(&l));
                for s in &l.screens {
                    let r = l.rect(s, area());
                    assert!(r.width() > 1.0 && r.height() > 1.0);
                    assert!(area().expand(0.1).contains_rect(r));
                }
            }
        }
        l.reset();
        assert_eq!(l, four());
    }

    #[test]
    fn those_left_out_leave_no_hole() {
        // Without the one in the middle of the row.
        let mut l = Layout::new(vec![
            screen("DP-2", [0, 0, 1920, 1080]),
            screen("DP-4", [3840, 0, 1920, 1080]),
        ]);
        let area = l.area(area());
        let rects = |l: &Layout| [l.rect(&l.screens[0], area), l.rect(&l.screens[1], area)];
        let [a, b] = rects(&l);
        assert!((a.right() - b.left()).abs() < 0.1 && (a.width() - b.width()).abs() < 0.1);
        assert!((a.width() / a.height() - 16.0 / 9.0).abs() < 0.01);
        // Still in order, and still resized together.
        for (edge, _) in l.edges(area) {
            l.drag(edge, 0.1);
            let [a, b] = rects(&l);
            assert!((a.right() - b.left()).abs() < 0.1);
        }
        assert!(rects(&l)[0].width() > a.width() + 1.0);
        // One alone fills its place.
        let l = Layout::new(vec![screen("DP-3", [2304, -864, 1536, 864])]);
        assert_eq!(l.rect(&l.screens[0], area), area);
    }

    #[test]
    fn strange_screens_do_no_harm() {
        let l = Layout::new(vec![
            screen("a", [0, 0, 0, 0]),
            screen("b", [i32::MAX - 5, 0, 100, -7]),
            screen("c", [0, 0, 1920, 1080]),
        ]);
        for s in &l.screens {
            assert!(l.rect(s, area()).is_finite());
        }
        assert!(Layout::new(Vec::new()).area(area()).is_finite());
        assert_eq!(in_a_row(&["a".into(), "b".into(), "c".into()]).len(), 3);
    }
}
