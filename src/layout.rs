#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub fn aspect(self) -> f64 {
        f64::from(self.w) / f64::from(self.h)
    }

    pub fn area(self) -> f64 {
        f64::from(self.w) * f64::from(self.h)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Tile {
    pub image: usize,
    pub rect: Rect,
}

fn crop_fraction(source: f64, frame: f64) -> f64 {
    1.0 - (source / frame).min(frame / source)
}

#[derive(Clone, Copy)]
pub enum Fill {
    Contain,
    Gentle,
}

impl Fill {
    pub fn can_crop(self, source: f64, frame: f64) -> bool {
        let (horizontal, vertical) = self.crop_limits(source);
        let limit = if frame > source { vertical } else { horizontal };
        !matches!(self, Self::Contain) && crop_fraction(source, frame) <= limit + 1e-9
    }

    fn crop_limits(self, aspect: f64) -> (f64, f64) {
        let (horizontal, portrait_vertical) = match self {
            Self::Contain => (0.0, 0.0),
            Self::Gentle => (0.23, 0.18),
        };
        (
            horizontal,
            if aspect < 0.92 {
                portrait_vertical
            } else {
                horizontal
            },
        )
    }
}

pub fn contain(tile: Rect, aspect: f64) -> Rect {
    let w = ((f64::from(tile.h) * aspect).round() as u32).clamp(1, tile.w);
    let h = ((f64::from(tile.w) / aspect).round() as u32).clamp(1, tile.h);
    Rect {
        x: tile.x + (tile.w - w) / 2,
        y: tile.y + (tile.h - h) / 2,
        w,
        h,
    }
}

pub const MAX_IMAGES: usize = 16;

pub fn choose_single(
    aspects: &[f64],
    target: f64,
    probability: u32,
    seed: u64,
    enough_pixels: impl Fn(usize) -> bool,
) -> Option<usize> {
    let mut rng = Random(seed ^ 0xBF58_476D_1CE4_E5B9);
    if rng.index(100) >= probability as usize {
        return None;
    }
    let mut selected = None;
    let mut matches = 0;
    for (i, &aspect) in aspects.iter().enumerate() {
        if crop_fraction(aspect, target) <= 0.05 + 1e-9 && enough_pixels(i) {
            matches += 1;
            if rng.index(matches) == 0 {
                selected = Some(i);
            }
        }
    }
    selected
}

pub fn choose_count(minimum: usize, maximum: usize, available: usize, seed: u64) -> usize {
    if available == 0 {
        return 0;
    }
    let limit = available.min(MAX_IMAGES);
    let high = maximum.clamp(1, limit);
    let low = minimum.clamp(1, high);
    low + Random(seed ^ 0x6281_72C1_083D_5294).index(high - low + 1)
}

pub fn generate(
    aspects: &[f64],
    size: (u32, u32),
    gap: u32,
    count: usize,
    emphasis: u32,
    fill: Fill,
    seed: u64,
) -> Vec<Tile> {
    if aspects.is_empty() {
        return Vec::new();
    }
    let count = count.clamp(1, aspects.len().min(MAX_IMAGES));

    let (width, height) = size;
    let canvas = Rect {
        x: gap,
        y: gap,
        w: width - 2 * gap,
        h: height - 2 * gap,
    };
    let (portraits, others): (Vec<_>, Vec<_>) =
        (0..aspects.len()).partition(|&index| aspects[index] <= 0.91);
    let mut rng = Random(seed);
    let mut best = Vec::new();
    let mut best_score = Score {
        empty: f64::INFINITY,
        style: f64::INFINITY,
    };
    let mut candidate = Vec::with_capacity(count);
    for _ in 0..4 {
        let mut images = choose_images(count, &portraits, &others, &mut rng);
        let hero = images[0];
        for trial in 0..120 {
            rng.shuffle(&mut images);
            let strip = (trial < 6).then_some(trial % 2 == 0);
            let tree = Tree::new(&images, aspects, hero, strip, fill, &mut rng);
            for balance in [0.0, 0.17, 0.34] {
                candidate.clear();
                if !tree.place(canvas, gap, emphasis, balance, &mut candidate) {
                    continue;
                }
                let cost = score(&candidate, aspects, canvas, hero, emphasis, fill);
                if cost.better_than(best_score) {
                    best_score = cost;
                    best.clone_from(&candidate);
                }
            }
        }
    }
    best
}

fn choose_images(
    count: usize,
    portraits: &[usize],
    others: &[usize],
    rng: &mut Random,
) -> Vec<usize> {
    let mut images = Vec::with_capacity(count);
    while images.len() < count {
        let (first, second) = if rng.next() % 100 < 72 {
            (portraits, others)
        } else {
            (others, portraits)
        };
        let used = images
            .iter()
            .filter(|index| first.binary_search(index).is_ok())
            .count();
        let pool = if used < first.len() { first } else { second };
        loop {
            let image = pool[rng.index(pool.len())];
            if !images.contains(&image) {
                images.push(image);
                break;
            }
        }
    }
    images
}

struct Tree {
    natural: Proportions,
    narrow: Proportions,
    wide: Proportions,
    count: usize,
    hero: bool,
    node: Node,
}

#[derive(Clone, Copy)]
struct Proportions {
    aspect: f64,
    gap_width: f64,
}

impl Proportions {
    // Each edge of a subtree's feasible range follows width = aspect * height + gap_width * gap.
    fn join(self, other: Self, across: bool) -> Self {
        if across {
            Self {
                aspect: self.aspect + other.aspect,
                gap_width: self.gap_width + other.gap_width + 1.0,
            }
        } else {
            let aspect = 1.0 / (1.0 / self.aspect + 1.0 / other.aspect);
            Self {
                aspect,
                gap_width: aspect
                    * (self.gap_width / self.aspect + other.gap_width / other.aspect - 1.0),
            }
        }
    }

    fn span(self, across: bool, cross: f64, gap: f64) -> f64 {
        let offset = self.gap_width * gap;
        if across {
            self.aspect * cross + offset
        } else {
            (cross - offset) / self.aspect
        }
    }
}

enum Node {
    Image(usize),
    Split {
        across: bool,
        first: Box<Tree>,
        second: Box<Tree>,
        bias: f64,
    },
}

impl Tree {
    fn new(
        images: &[usize],
        aspects: &[f64],
        hero: usize,
        strip: Option<bool>,
        fill: Fill,
        rng: &mut Random,
    ) -> Self {
        if images.len() == 1 {
            let aspect = aspects[images[0]];
            let (horizontal, vertical) = fill.crop_limits(aspect);
            let proportions = |aspect| Proportions {
                aspect,
                gap_width: 0.0,
            };
            return Self {
                natural: proportions(aspect),
                narrow: proportions(aspect * (1.0 - horizontal)),
                wide: proportions(aspect / (1.0 - vertical)),
                count: 1,
                hero: images[0] == hero,
                node: Node::Image(images[0]),
            };
        }

        let split = rng.index(images.len() - 1) + 1;
        let first = Box::new(Self::new(&images[..split], aspects, hero, strip, fill, rng));
        let second = Box::new(Self::new(&images[split..], aspects, hero, strip, fill, rng));
        let across = strip.unwrap_or_else(|| rng.next() % 100 < 53);
        Self {
            natural: first.natural.join(second.natural, across),
            narrow: first.narrow.join(second.narrow, across),
            wide: first.wide.join(second.wide, across),
            count: images.len(),
            hero: first.hero || second.hero,
            node: Node::Split {
                across,
                first,
                second,
                bias: (rng.index(101) as f64 - 50.0) * 0.003,
            },
        }
    }

    fn place(
        &self,
        area: Rect,
        gap: u32,
        emphasis: u32,
        balance: f64,
        tiles: &mut Vec<Tile>,
    ) -> bool {
        if area.w < 12 || area.h < 12 {
            return false;
        }
        let Node::Split {
            across,
            first,
            second,
            bias,
        } = &self.node
        else {
            if let Node::Image(image) = self.node {
                tiles.push(Tile { image, rect: area });
            }
            return true;
        };

        let span = if *across { area.w } else { area.h };
        if span < gap + 24 {
            return false;
        }
        let span = span - gap;
        let cross = f64::from(if *across { area.h } else { area.w });
        let extent = |proportions: Proportions| proportions.span(*across, cross, f64::from(gap));
        let first_span = extent(first.natural).max(12.0);
        let natural = first_span / (first_span + extent(second.natural).max(12.0));
        let extra = f64::from(emphasis) * 0.045;
        let weight = |tree: &Tree| tree.count as f64 + if tree.hero { extra } else { 0.0 };
        let weighted = weight(first) / (weight(first) + weight(second));
        let ratio = ((1.0 - balance) * natural + balance * (weighted + bias)).clamp(0.04, 0.96);
        let limits = |tree: &Tree| {
            if *across {
                (extent(tree.narrow), extent(tree.wide))
            } else {
                (extent(tree.wide), extent(tree.narrow))
            }
        };
        let (first_min, first_max) = limits(first);
        let (second_min, second_max) = limits(second);
        let proposed = ((f64::from(span) * ratio).round() as u32).clamp(12, span - 12);
        let min = ((first_min.max(f64::from(span) - second_max) - 1e-9).ceil() as u32).max(12);
        let max =
            ((first_max.min(f64::from(span) - second_min) + 1e-9).floor() as u32).min(span - 12);
        let a = if min <= max {
            proposed.clamp(min, max)
        } else {
            proposed
        };
        let b = span - a;
        let (a, b) = if *across {
            (
                Rect { w: a, ..area },
                Rect {
                    x: area.x + a + gap,
                    w: b,
                    ..area
                },
            )
        } else {
            (
                Rect { h: a, ..area },
                Rect {
                    y: area.y + a + gap,
                    h: b,
                    ..area
                },
            )
        };
        first.place(a, gap, emphasis, balance, tiles)
            && second.place(b, gap, emphasis, balance, tiles)
    }
}

#[derive(Clone, Copy)]
struct Score {
    empty: f64,
    style: f64,
}

impl Score {
    fn better_than(self, other: Self) -> bool {
        self.empty < other.empty || self.empty == other.empty && self.style < other.style
    }
}

fn score(
    tiles: &[Tile],
    aspects: &[f64],
    canvas: Rect,
    hero: usize,
    emphasis: u32,
    fill: Fill,
) -> Score {
    let total = tiles.iter().map(|tile| tile.rect.area()).sum::<f64>();
    let count = tiles.len() as f64;
    let hero_target = (1.0 / count + f64::from(emphasis) * 0.0027).min(0.79);
    let secondary_target = (1.0 - hero_target) / (count - 1.0).max(1.0);
    let mut cost = (1.0 - total / canvas.area()) * 0.65;
    let mut empty = 0.0;
    let mut hero_area = 0.0;
    let mut biggest_secondary: f64 = 0.0;

    for tile in tiles {
        let area = tile.rect.area() / total;
        let source = aspects[tile.image];
        let frame = tile.rect.aspect();
        let mismatch = crop_fraction(source, frame);
        let importance = (area + 1.0 / count) * 0.5;
        let loses_portrait_height = source < 0.92 && frame > source;
        let mismatch_cost = if fill.can_crop(source, frame) {
            if loses_portrait_height { 1.38 } else { 0.90 }
        } else {
            empty += tile.rect.area() - contain(tile.rect, source).area();
            1.46
        };
        if source <= 0.91 {
            cost -= 0.045 * importance;
        }
        cost += importance * mismatch * (mismatch_cost + mismatch * 1.7);
        cost += (0.46 / count - area).max(0.0) * 2.6;

        if tile.image == hero {
            hero_area = area;
            cost += (area - hero_target).powi(2) * 3.4;
        } else {
            biggest_secondary = biggest_secondary.max(area);
            cost += (area - secondary_target).powi(2) * 0.78;
        }
    }

    cost += (biggest_secondary - hero_area).max(0.0) * 0.55;
    // Discourage long repeated grid lines when two independent branches line up.
    let aligned = |a: u32, b: u32, tolerance: u32| a.abs_diff(b) <= tolerance.max(1);
    for (i, a) in tiles.iter().enumerate() {
        for b in &tiles[i + 1..] {
            let a = a.rect;
            let b = b.rect;
            if (a.y != b.y && aligned(a.x, b.x, canvas.w / 90) && aligned(a.w, b.w, canvas.w / 90))
                || (a.x != b.x
                    && aligned(a.y, b.y, canvas.h / 90)
                    && aligned(a.h, b.h, canvas.h / 90))
            {
                cost += 0.065 / count;
            }
        }
    }
    Score {
        empty: empty / total,
        style: cost,
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    fn index(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }

    fn shuffle(&mut self, items: &mut [usize]) {
        for i in (1..items.len()).rev() {
            items.swap(i, self.index(i + 1));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn single_probability_filters_candidates_and_respects_endpoints() {
        let target = 16.0 / 9.0;
        let aspects = [0.6, target, target, 1.75];
        let pick = |chance, seed| choose_single(&aspects, target, chance, seed, |i| i != 1);
        let mut hits = 0;
        for seed in 0..1000 {
            assert_eq!(pick(0, seed), None);
            assert!(matches!(pick(100, seed), Some(2 | 3)));
            hits += usize::from(pick(50, seed).is_some());
        }
        assert!((440..560).contains(&hits));
        assert_eq!(choose_single(&[0.6], target, 100, 1, |_| true), None);
    }

    use super::*;
    use std::collections::HashSet;

    #[test]
    fn partitions_canvas_with_no_duplicates_overlap_or_holes() {
        let aspects = [0.45, 0.64, 0.71, 0.84, 1.0, 1.24, 1.66, 2.8, 0.26, 4.2];
        for seed in 0..12 {
            for count in 1..=aspects.len() {
                let tiles = generate(&aspects, (1919, 1079), 0, count, 48, Fill::Gentle, seed);
                assert_eq!(tiles.len(), count);
                let mut images = HashSet::new();
                let mut area = 0.0;
                for (i, a) in tiles.iter().enumerate() {
                    assert!(images.insert(a.image));
                    let a = a.rect;
                    assert!(a.x + a.w <= 1919 && a.y + a.h <= 1079);
                    area += a.area();
                    for b in &tiles[i + 1..] {
                        let b = b.rect;
                        assert!(
                            a.x + a.w <= b.x
                                || b.x + b.w <= a.x
                                || a.y + a.h <= b.y
                                || b.y + b.h <= a.y
                        );
                    }
                }
                assert_eq!(area, 1919.0 * 1079.0);
            }
        }
    }

    #[test]
    fn fits_twelve_images_and_maximum_spacing_at_minimum_size() {
        for aspect in [0.09, 0.65, 1.6, 9.0] {
            let tiles = generate(&[aspect; 12], (320, 240), 32, 12, 95, Fill::Gentle, 55);
            assert_eq!(tiles.len(), 12);
            for (index, a) in tiles.iter().enumerate() {
                let a = a.rect;
                assert!(a.x >= 32 && a.y >= 32 && a.x + a.w <= 288 && a.y + a.h <= 208);
                for b in &tiles[index + 1..] {
                    let b = b.rect;
                    assert!(
                        a.x + a.w + 32 <= b.x
                            || b.x + b.w + 32 <= a.x
                            || a.y + a.h + 32 <= b.y
                            || b.y + b.h + 32 <= a.y
                    );
                }
            }
        }
    }

    #[test]
    fn count_uses_both_endpoints_and_respects_available_images() {
        let sampled: HashSet<_> = (0..128).map(|seed| choose_count(5, 8, 23, seed)).collect();
        assert_eq!(sampled, (5..=8).collect());
        assert_eq!(choose_count(6, 6, 23, 42), 6);
        assert_eq!(choose_count(6, 9, 3, 42), 3);
        assert_eq!(choose_count(1, 9, 1, 42), 1);
        assert_eq!(choose_count(5, 8, 0, 42), 0);
    }

    #[test]
    fn natural_split_accounts_for_the_gap_in_a_subtree() {
        let mut rng = Random(42);
        let aspects = [0.55, 0.75, 1.5];
        let tile = Rect {
            x: 0,
            y: 0,
            w: 856,
            h: 800,
        };
        let tree = (0..128)
            .map(|_| Tree::new(&[0, 1, 2], &aspects, 0, None, Fill::Gentle, &mut rng))
            .find(|tree| {
                matches!(&tree.node, Node::Split { across: true, first, second, .. }
                if first.count == 1 && matches!(second.node, Node::Split { across: false, .. }))
            })
            .expect("test needs a horizontal split followed by a vertical split");
        let mut placed = Vec::new();
        assert!(tree.place(tile, 32, 55, 0.0, &mut placed));
        for tile in placed {
            assert!((tile.rect.aspect() - aspects[tile.image]).abs() < 0.000001);
        }
    }

    #[test]
    fn split_uses_landscape_crop_allowance_to_preserve_a_portrait() {
        let aspects = [0.5, 1.0];
        let fill = Fill::Gentle;
        let tree = Tree::new(&[0, 1], &aspects, 0, Some(true), fill, &mut Random(42));
        let mut tiles = Vec::new();
        let canvas = Rect {
            x: 0,
            y: 0,
            w: 1875,
            h: 1000,
        };
        assert!(tree.place(canvas, 0, 55, 0.0, &mut tiles));
        assert!(
            tiles
                .iter()
                .all(|tile| fill.can_crop(aspects[tile.image], tile.rect.aspect()))
        );
        assert!(tiles[0].rect.w <= 609);
    }
}
