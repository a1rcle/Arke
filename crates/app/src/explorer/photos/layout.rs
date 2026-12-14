//! The photo wall's masonry (#289), without GPUI: where each picture goes, which are on screen,
//! which the marquee reaches and where the arrow keys go. Plain `f32` logical pixels, so it can be
//! tested without a window.
//!
//! Each picture goes into the column that is shortest so far, as wide as the column and as tall as
//! its own shape asks (masonic's rule, as Afilmory uses it): nothing is cropped, and since every
//! height comes from the shape alone, laying out never waits for a picture. The columns fill the
//! width exactly (their count from the size asked for). Picture `n` always lands near the pictures
//! before it, so the list's order reads top to bottom, left to right, roughly.

/// Shapes past these are drawn letterboxed in a tile of this shape, so a panorama doesn't become a
/// sliver and a tall strip doesn't fill the screen.
pub(crate) const MIN_ASPECT: f32 = 1. / 3.;
pub(crate) const MAX_ASPECT: f32 = 3.;

/// A picture's place, in the wall's own coordinates (the top of the list is 0).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Cell {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
}

impl Cell {
    pub(crate) fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub(crate) fn right(&self) -> f32 {
        self.x + self.w
    }

    fn center_x(&self) -> f32 {
        self.x + self.w / 2.
    }

    fn center_y(&self) -> f32 {
        self.y + self.h / 2.
    }
}

/// What the wall is laid out in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Frame {
    /// The list's width.
    pub(crate) width: f32,
    /// The column width asked for; the columns come out this wide or a little wider.
    pub(crate) column: f32,
    /// Space between pictures, across and down.
    pub(crate) gap: f32,
    /// Space before the first picture at the top, and after the last at the bottom.
    pub(crate) top: f32,
    pub(crate) bottom: f32,
    /// Space at the left and right ends.
    pub(crate) side: f32,
}

/// The wall as laid out: each item's cell, in list order, and each column's items top down.
#[derive(Debug, Default)]
pub(crate) struct Wall {
    pub(crate) col_w: f32,
    pub(crate) cells: Vec<Cell>,
    columns: Vec<Vec<u32>>,
    /// Which column each item is in.
    column_of: Vec<u32>,
    /// From the top of the list to below the last picture, the bottom space included.
    pub(crate) height: f32,
}

/// Up or down the wall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Vertical {
    Up,
    Down,
}

/// The shape a picture is drawn in: its own (width over height), kept between [`MIN_ASPECT`] and
/// [`MAX_ASPECT`]; `fallback` when it isn't known (yet).
pub(crate) fn tile_aspect(aspect: Option<f32>, fallback: f32) -> f32 {
    let aspect = aspect
        .filter(|a| a.is_finite() && *a > 0.)
        .unwrap_or(fallback);
    aspect.clamp(MIN_ASPECT, MAX_ASPECT)
}

/// How many columns `frame` takes, and how wide each is.
fn columns_in(frame: &Frame) -> (usize, f32) {
    let usable = (frame.width - 2. * frame.side).max(1.);
    let column = frame.column.max(1.);
    // As many columns as fit at the width asked for; they then share what is left.
    let cols = (((usable + frame.gap) / (column + frame.gap)).floor() as usize).max(1);
    let col_w = ((usable - frame.gap * (cols - 1) as f32) / cols as f32).max(1.);
    (cols, col_w)
}

/// Where an item of a new list goes when the wall is laid out again in place ([`rearrange`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// It was item `.0` of the last list: it keeps its column and its turn in it.
    Was(usize),
    /// It comes back where it was before it went (an undone delete): in column `column`, under
    /// item `under` of the new list, or at the top.
    Back { column: usize, under: Option<usize> },
    /// It is new.
    New,
}

/// The wall `old` laid out again for a list that changed a little (`places`, one per item of the
/// new list): every picture that stays keeps its column, so only the columns that lost or gained
/// one move. A new picture goes where [`masonry`] would put it among the ones before it, in one
/// column ([`place_new`]); from `end` on (past the last picture that stays; what stays after it
/// isn't a picture), into the shortest column. `None` when `frame` doesn't take the same columns.
pub(crate) fn rearrange(
    old: &Wall,
    places: &[Place],
    aspects: &[f32],
    frame: &Frame,
    end: usize,
) -> Option<Wall> {
    let (cols, col_w) = columns_in(frame);
    if cols != old.columns.len() || places.len() != aspects.len() {
        return None;
    }
    let mut old_to_new = vec![None; old.len()];
    for (n, place) in places.iter().enumerate() {
        if let Place::Was(o) = *place {
            *old_to_new.get_mut(o)? = Some(n as u32);
        }
    }
    let mut columns: Vec<Vec<u32>> = old
        .columns
        .iter()
        .map(|c| c.iter().filter_map(|&o| old_to_new[o as usize]).collect())
        .collect();
    let mut column_of: Vec<Option<u32>> = vec![None; places.len()];
    for (c, column) in columns.iter().enumerate() {
        for &n in column {
            column_of[n as usize] = Some(c as u32);
        }
    }
    let insert = |columns: &mut Vec<Vec<u32>>,
                  column_of: &mut Vec<Option<u32>>,
                  n: usize,
                  c: usize,
                  at: usize| {
        columns[c].insert(at, n as u32);
        column_of[n] = Some(c as u32);
    };
    let height_of = |n: usize| (col_w / aspects[n].max(MIN_ASPECT)).max(1.);
    let rule = (end, frame, &height_of as &dyn Fn(usize) -> f32);
    let mut appended = Vec::new();
    for (n, place) in places.iter().enumerate() {
        match *place {
            Place::Was(_) => {}
            Place::Back { column, under } => {
                let at = match under {
                    None => Some(0),
                    Some(u) => columns
                        .get(column)
                        .and_then(|c| c.iter().position(|&i| i as usize == u))
                        .map(|p| p + 1),
                };
                match at {
                    Some(at) if column < cols => {
                        insert(&mut columns, &mut column_of, n, column, at);
                    }
                    _ => place_new(&mut columns, &mut column_of, n, rule, &mut appended),
                }
            }
            Place::New => place_new(&mut columns, &mut column_of, n, rule, &mut appended),
        }
    }
    Some(stack(columns, &appended, aspects, frame, col_w))
}

/// A new item `n`, by [`masonry`]'s own rule where it is: in each column, the place after the
/// last item there that comes before `n` in the list; it goes into the column where that place
/// is highest, under that item, and only that column moves down. Many new ones in a row spread
/// over the columns as a fresh layout would spread them. From `end` on, they are saved in
/// `appended` for the shortest columns.
fn place_new(
    columns: &mut [Vec<u32>],
    column_of: &mut [Option<u32>],
    n: usize,
    (end, frame, height_of): (usize, &Frame, &dyn Fn(usize) -> f32),
    appended: &mut Vec<usize>,
) {
    if n >= end {
        appended.push(n);
        return;
    }
    let mut best: Option<(f32, usize, usize)> = None;
    for (c, column) in columns.iter().enumerate() {
        let (mut y, mut at, mut acc) = (frame.top, 0, frame.top);
        for (i, &k) in column.iter().enumerate() {
            acc += height_of(k as usize) + frame.gap;
            if (k as usize) < n {
                (y, at) = (acc, i + 1);
            }
        }
        if best.is_none_or(|(b, ..)| y < b) {
            best = Some((y, c, at));
        }
    }
    let Some((_, c, at)) = best else {
        appended.push(n);
        return;
    };
    columns[c].insert(at, n as u32);
    column_of[n] = Some(c as u32);
}

/// The wall for items in `columns` (top down), then `appended` each into the shortest column.
fn stack(
    mut columns: Vec<Vec<u32>>,
    appended: &[usize],
    aspects: &[f32],
    frame: &Frame,
    col_w: f32,
) -> Wall {
    let height_of = |n: usize| (col_w / aspects[n].max(MIN_ASPECT)).max(1.);
    let mut heights: Vec<f32> = columns
        .iter()
        .map(|c| {
            c.iter()
                .fold(frame.top, |y, &n| y + height_of(n as usize) + frame.gap)
        })
        .collect();
    for &n in appended {
        let c = heights
            .iter()
            .enumerate()
            .fold(0, |best, (c, h)| if *h < heights[best] { c } else { best });
        columns[c].push(n as u32);
        heights[c] += height_of(n) + frame.gap;
    }
    let mut cells = vec![Cell::default(); aspects.len()];
    let mut column_of = vec![0; aspects.len()];
    for (c, column) in columns.iter().enumerate() {
        let mut y = frame.top;
        for &n in column {
            let h = height_of(n as usize);
            cells[n as usize] = Cell {
                x: frame.side + c as f32 * (col_w + frame.gap),
                y,
                w: col_w,
                h,
            };
            column_of[n as usize] = c as u32;
            y += h + frame.gap;
        }
    }
    let tallest = heights.iter().copied().fold(frame.top, f32::max);
    let height = if aspects.is_empty() {
        frame.top + frame.bottom
    } else {
        tallest - frame.gap + frame.bottom
    };
    Wall {
        col_w,
        cells,
        columns,
        column_of,
        height,
    }
}

/// Lays out items of these shapes (width over height, each already a [`tile_aspect`]).
pub(crate) fn masonry(aspects: &[f32], frame: &Frame) -> Wall {
    let (cols, col_w) = columns_in(frame);
    let mut heights = vec![frame.top; cols];
    let mut cells = Vec::with_capacity(aspects.len());
    let mut columns = vec![Vec::new(); cols];
    let mut column_of = Vec::with_capacity(aspects.len());
    for (ix, &aspect) in aspects.iter().enumerate() {
        // The shortest column; the leftmost of equal ones.
        let c = heights
            .iter()
            .enumerate()
            .fold(0, |best, (c, h)| if *h < heights[best] { c } else { best });
        let h = (col_w / aspect.max(MIN_ASPECT)).max(1.);
        cells.push(Cell {
            x: frame.side + c as f32 * (col_w + frame.gap),
            y: heights[c],
            w: col_w,
            h,
        });
        columns[c].push(ix as u32);
        column_of.push(c as u32);
        heights[c] += h + frame.gap;
    }
    let tallest = heights.iter().copied().fold(frame.top, f32::max);
    let height = if aspects.is_empty() {
        frame.top + frame.bottom
    } else {
        tallest - frame.gap + frame.bottom
    };
    Wall {
        col_w,
        cells,
        columns,
        column_of,
        height,
    }
}

impl Wall {
    #[cfg(test)]
    pub(crate) fn cols(&self) -> usize {
        self.columns.len()
    }

    pub(crate) fn len(&self) -> usize {
        self.cells.len()
    }

    /// Item `ix`'s column, and the item over it there (`None` at the top).
    pub(crate) fn slot(&self, ix: usize) -> Option<(usize, Option<usize>)> {
        let c = *self.column_of.get(ix)? as usize;
        let column = &self.columns[c];
        let at = column.iter().position(|&i| i as usize == ix)?;
        Some((c, at.checked_sub(1).map(|a| column[a] as usize)))
    }

    /// The items with any part between `top` and `bottom`, in list order.
    pub(crate) fn visible(&self, top: f32, bottom: f32) -> Vec<usize> {
        let mut out = Vec::new();
        for column in &self.columns {
            let start = column.partition_point(|&i| self.cells[i as usize].bottom() < top);
            out.extend(
                column[start..]
                    .iter()
                    .map(|&i| i as usize)
                    .take_while(|&i| self.cells[i].y <= bottom),
            );
        }
        out.sort_unstable();
        out
    }

    /// The items a marquee from `(x0, y0)` to `(x1, y1)` reaches into, in list order.
    pub(crate) fn in_box(&self, (x0, y0): (f32, f32), (x1, y1): (f32, f32)) -> Vec<usize> {
        let (left, right) = (x0.min(x1), x0.max(x1));
        let mut hits = self.visible(y0.min(y1), y0.max(y1));
        hits.retain(|&i| {
            let cell = self.cells[i];
            cell.x <= right && cell.right() >= left
        });
        hits
    }

    /// The first item (in list order) of those crossing the line `y`, or the first below it: what
    /// the top of the screen shows.
    pub(crate) fn first_at(&self, y: f32) -> Option<usize> {
        self.columns
            .iter()
            .filter_map(|column| {
                let at = column.partition_point(|&i| self.cells[i as usize].bottom() < y);
                column.get(at).map(|&i| i as usize)
            })
            .min()
    }

    /// Up or Down from `from`: the next picture in its column, or where its column has none, the
    /// nearest one that way, by distance with the sideways part counted double (so a picture
    /// straight under wins over one diagonally closer). `None` at the top or the bottom.
    pub(crate) fn step(&self, from: usize, way: Vertical) -> Option<usize> {
        let here = *self.cells.get(from)?;
        let column = &self.columns[*self.column_of.get(from)? as usize];
        let at = column.iter().position(|&i| i as usize == from)?;
        let next = match way {
            Vertical::Up => at.checked_sub(1).and_then(|a| column.get(a)),
            Vertical::Down => column.get(at + 1),
        };
        if let Some(&next) = next {
            return Some(next as usize);
        }
        let slack = 0.5;
        self.cells
            .iter()
            .enumerate()
            .filter(|&(i, cell)| {
                i != from
                    && match way {
                        Vertical::Up => cell.bottom() <= here.y + slack,
                        Vertical::Down => cell.y >= here.bottom() - slack,
                    }
            })
            .map(|(i, cell)| {
                let dy = match way {
                    Vertical::Up => here.y - cell.bottom(),
                    Vertical::Down => cell.y - here.bottom(),
                };
                let dx = (cell.center_x() - here.center_x()).abs();
                (dy.max(0.) + 2. * dx, i)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
            .map(|(_, i)| i)
    }

    /// Page Up or Down from `from`, `by` down (negative: up): the picture in the same column at
    /// that height, or the column's last or first one past its end.
    pub(crate) fn page(&self, from: usize, by: f32) -> usize {
        let (Some(here), Some(&c)) = (self.cells.get(from), self.column_of.get(from)) else {
            return from;
        };
        let column = &self.columns[c as usize];
        let target = here.center_y() + by;
        let at = column.partition_point(|&i| self.cells[i as usize].bottom() < target);
        column
            .get(at.min(column.len().saturating_sub(1)))
            .map_or(from, |&i| i as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`rearrange`] with the end after the last item that stays.
    fn rearranged(old: &Wall, places: &[Place], aspects: &[f32], frame: &Frame) -> Option<Wall> {
        let end = places
            .iter()
            .rposition(|p| matches!(p, Place::Was(_)))
            .map_or(0, |k| k + 1);
        rearrange(old, places, aspects, frame, end)
    }

    fn frame(width: f32, column: f32) -> Frame {
        Frame {
            width,
            column,
            gap: 4.,
            top: 0.,
            bottom: 0.,
            side: 0.,
        }
    }

    /// Each picture goes into the shortest column, keeps its shape, and the columns fill the
    /// width: 4 columns of 100 at 412 wide with 4 px gaps.
    #[test]
    fn pictures_go_into_the_shortest_column_at_their_own_shape() {
        // Portrait, landscape, square, landscape, then one more.
        let wall = masonry(&[0.5, 2., 1., 2., 1.], &frame(412., 100.));
        assert_eq!(wall.cols(), 4);
        assert!((wall.col_w - 100.).abs() < 0.01);
        let at = |i: usize| (wall.cells[i].x, wall.cells[i].y, wall.cells[i].h);
        assert_eq!(at(0), (0., 0., 200.));
        assert_eq!(at(1), (104., 0., 50.));
        assert_eq!(at(2), (208., 0., 100.));
        assert_eq!(at(3), (312., 0., 50.));
        // Columns 1 and 3 end at 54; the leftmost of them takes the next one.
        assert_eq!(at(4), (104., 54., 100.));
        assert_eq!(wall.height, 200.);
    }

    /// A narrow list still gets one column, as wide as it is; columns get wider rather than leave
    /// a gap at the end.
    #[test]
    fn the_columns_fill_the_width() {
        let one = masonry(&[1.], &frame(80., 200.));
        assert_eq!((one.cols(), one.col_w), (1, 80.));
        let wide = masonry(&[1.; 3], &frame(500., 160.));
        assert_eq!(wide.cols(), 3);
        let used = wide.col_w * 3. + 4. * 2.;
        assert!((used - 500.).abs() < 0.01);
        assert!(wide.col_w >= 160.);
        let empty = masonry(&[], &frame(500., 160.));
        assert_eq!((empty.len(), empty.height), (0, 0.));
    }

    #[test]
    fn shapes_are_kept_within_bounds() {
        assert_eq!(tile_aspect(Some(10.), 1.), MAX_ASPECT);
        assert_eq!(tile_aspect(Some(0.01), 1.), MIN_ASPECT);
        assert_eq!(tile_aspect(None, 4. / 3.), 4. / 3.);
        assert_eq!(tile_aspect(Some(f32::NAN), 1.5), 1.5);
        assert_eq!(tile_aspect(Some(1.5), 1.), 1.5);
    }

    /// Only the pictures crossing the band are drawn; the marquee takes those it reaches.
    #[test]
    fn visible_pictures_and_the_marquee() {
        let wall = masonry(&[1.; 12], &frame(308., 100.));
        // 3 columns of 100 at 0, 104 and 208; 4 rows of 100 with 4 px gaps: at 0, 104, 208, 312.
        assert_eq!(wall.visible(110., 200.), vec![3, 4, 5]);
        assert_eq!(wall.visible(0., 1000.).len(), 12);
        assert_eq!(wall.visible(500., 600.), Vec::<usize>::new());
        // A box from the middle of the first picture to the gap after the second row's second.
        assert_eq!(wall.in_box((50., 50.), (205., 150.)), vec![0, 1, 3, 4]);
        assert_eq!(wall.first_at(150.), Some(3));
        assert_eq!(wall.first_at(102.), Some(3), "in the gap: the row below");
    }

    /// Shapes for the in-place tests: mixed, so the columns end at different heights.
    const MIXED: [f32; 12] = [1., 0.75, 1.5, 1., 2., 0.75, 1., 1.5, 0.75, 1., 2., 1.];

    /// The columns (as lists of items, top down) and every cell, for comparing walls.
    fn cells_of(wall: &Wall) -> Vec<(usize, f32, f32)> {
        wall.cells
            .iter()
            .enumerate()
            .map(|(i, c)| (wall.column_of[i] as usize, c.x, c.y))
            .collect()
    }

    /// A picture gone: the ones under it in its column move up, every other column stays put.
    #[test]
    fn a_picture_gone_moves_only_its_column() {
        let f = frame(308., 100.);
        let old = masonry(&MIXED, &f);
        let gone = 4;
        let (column, _) = old.slot(gone).expect("laid out");
        let places: Vec<Place> = (0..MIXED.len())
            .filter(|&o| o != gone)
            .map(Place::Was)
            .collect();
        let aspects: Vec<f32> = (0..MIXED.len())
            .filter(|&o| o != gone)
            .map(|o| MIXED[o])
            .collect();
        let new = rearranged(&old, &places, &aspects, &f).expect("same columns");
        for (n, place) in places.iter().enumerate() {
            let Place::Was(o) = *place else {
                unreachable!()
            };
            let (was, now) = (old.cells[o], new.cells[n]);
            assert_eq!(new.column_of[n], old.column_of[o], "{o} keeps its column");
            if old.column_of[o] as usize != column || was.y < old.cells[gone].y {
                assert_eq!(was, now, "{o} doesn't move");
            } else {
                assert!(now.y < was.y, "{o} under it moves up");
            }
        }
        // A full layout of the same list would have moved pictures in other columns.
        let fresh = masonry(&aspects, &f);
        assert_ne!(cells_of(&fresh), cells_of(&new));
    }

    /// New pictures past the end go into the shortest columns, as a fresh layout would put them;
    /// one in the middle goes under the one before it, in that one's column. Nothing else moves.
    #[test]
    fn new_pictures_go_under_the_one_before_or_at_the_end() {
        let f = frame(308., 100.);
        let old = masonry(&MIXED, &f);
        // Two more at the end.
        let mut places: Vec<Place> = (0..MIXED.len()).map(Place::Was).collect();
        places.extend([Place::New, Place::New]);
        let mut aspects = MIXED.to_vec();
        aspects.extend([1., 1.]);
        let appended = rearranged(&old, &places, &aspects, &f).expect("same columns");
        assert_eq!(cells_of(&appended), cells_of(&masonry(&aspects, &f)));

        // One between 5 and 6.
        let mut places: Vec<Place> = (0..MIXED.len()).map(Place::Was).collect();
        places.insert(6, Place::New);
        let mut aspects = MIXED.to_vec();
        aspects.insert(6, 1.);
        let new = rearranged(&old, &places, &aspects, &f).expect("same columns");
        // Masonry's rule among 0 to 5: where 6 went; 6 is now right under it.
        let (column, _) = new.slot(6).expect("placed");
        assert_eq!(
            (new.cells[6].x, new.cells[6].y),
            (old.cells[6].x, old.cells[6].y)
        );
        assert_eq!(new.slot(7), Some((column, Some(6))), "the old 6 under it");
        for (n, place) in places.iter().enumerate() {
            if let Place::Was(o) = *place
                && old.column_of[o] as usize != column
            {
                assert_eq!(old.cells[o], new.cells[n], "{o} in another column stays");
            }
        }
    }

    /// Many new pictures in the middle at once (a big copy) spread over the columns, as a fresh
    /// layout of what is before them would place them, instead of piling up in one column.
    #[test]
    fn many_new_pictures_in_the_middle_spread_over_the_columns() {
        let f = frame(308., 100.);
        let old = masonry(&MIXED, &f);
        let mut places: Vec<Place> = (0..MIXED.len()).map(Place::Was).collect();
        let mut aspects = MIXED.to_vec();
        for _ in 0..9 {
            places.insert(3, Place::New);
            aspects.insert(3, 1.);
        }
        let new = rearranged(&old, &places, &aspects, &f).expect("same columns");
        let columns: std::collections::HashSet<u32> = (3..12).map(|n| new.column_of[n]).collect();
        assert_eq!(columns.len(), 3, "in every column");
        // The first three stay where they were.
        for n in 0..3 {
            assert_eq!(old.cells[n], new.cells[n]);
        }
    }

    /// A delete undone: the picture comes back to its own place, and the wall is as it was.
    #[test]
    fn a_picture_put_back_returns_to_its_place() {
        let f = frame(308., 100.);
        let old = masonry(&MIXED, &f);
        let gone = 7;
        let (column, over) = old.slot(gone).expect("laid out");
        let without: Vec<Place> = (0..MIXED.len())
            .filter(|&o| o != gone)
            .map(Place::Was)
            .collect();
        let aspects: Vec<f32> = (0..MIXED.len())
            .filter(|&o| o != gone)
            .map(|o| MIXED[o])
            .collect();
        let mid = rearranged(&old, &without, &aspects, &f).expect("same columns");
        // Back: the new list is the old one again; `over` keeps its index (it is before 7).
        let places: Vec<Place> = (0..MIXED.len())
            .map(|n| match n.cmp(&gone) {
                std::cmp::Ordering::Less => Place::Was(n),
                std::cmp::Ordering::Equal => Place::Back {
                    column,
                    under: over,
                },
                std::cmp::Ordering::Greater => Place::Was(n - 1),
            })
            .collect();
        let back = rearranged(&mid, &places, &MIXED, &f).expect("same columns");
        assert_eq!(cells_of(&back), cells_of(&old));
    }

    /// Another width takes other columns: no laying out in place.
    #[test]
    fn another_width_is_laid_out_anew() {
        let old = masonry(&MIXED, &frame(308., 100.));
        let places: Vec<Place> = (0..MIXED.len()).map(Place::Was).collect();
        assert!(rearranged(&old, &places, &MIXED, &frame(412., 100.)).is_none());
        // The same width and shapes that changed (a header read): columns kept, heights new.
        let mut aspects = MIXED.to_vec();
        aspects[0] = 0.5;
        let new = rearranged(&old, &places, &aspects, &frame(308., 100.)).expect("same");
        assert_eq!(new.column_of, old.column_of);
        assert!(new.cells[0].h > old.cells[0].h);
    }

    /// Up and Down stay in the column; past its end they go to the nearest picture that way.
    #[test]
    fn up_and_down_go_to_the_nearest_picture_that_way() {
        // Column 0: a tall one (0); column 1: two short ones (1, 2) stacked.
        let wall = masonry(&[0.5, 2., 2.], &frame(204., 100.));
        assert_eq!(wall.cols(), 2);
        assert_eq!(wall.step(1, Vertical::Down), Some(2));
        assert_eq!(wall.step(2, Vertical::Up), Some(1));
        assert_eq!(wall.step(1, Vertical::Up), None, "the top");
        // Below the short ones' column end there's nothing; from the tall one neither.
        assert_eq!(wall.step(0, Vertical::Down), None);
        // 0 in column 0 (100 tall); 1 in column 1 (a third of that), 2 under it in column 1
        // (which ends at 141 then); 3 under 0 in column 0, at 104.
        let wall = masonry(&[1., 3., 1., 1.], &frame(204., 100.));
        assert_eq!((wall.cells[3].x, wall.cells[3].y), (0., 104.));
        assert_eq!(wall.step(0, Vertical::Down), Some(3));
        assert_eq!(wall.step(3, Vertical::Up), Some(0));
        // Down from 2 (column 1's last): nothing lies wholly below it.
        assert_eq!(wall.step(2, Vertical::Down), None);
        // Page Down moves a screen within the column.
        let tall = masonry(&[1.; 30], &frame(308., 100.));
        assert_eq!(tall.page(0, 312.), 9, "three rows down, same column");
        assert_eq!(tall.page(9, -1000.), 0, "past the top: the column's first");
        assert_eq!(tall.page(27, 1000.), 27, "past the end: the column's last");
    }
}
