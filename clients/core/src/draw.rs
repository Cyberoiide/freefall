//! Fork (MYS-410): draw lines and `point` for an on-screen overlay, the
//! macOS client's drawing (`app/Sources/FreefallCore/Draw.swift`,
//! `DrawGeometry.swift`) in Rust. Pure: parsing, placement in global points,
//! and the board that holds the client's limits. The session sends what is
//! placed to the overlay (`session/drawing.rs`); nothing here posts input.
//!
//! The brain sends draw lines in their canonical form (`draw.format_line`):
//!
//! ```text
//! box X Y W H ["label"] | box #N       circle X Y R | circle #N
//! ellipse X Y W H | ellipse #N         line X1 Y1 X2 Y2
//! arrow X1 Y1 X2 Y2 ["label"] | arrow #N    stroke X1 Y1 X2 Y2 ...
//! step K X Y ["label"] | step K #N     label X Y "text" | label #N "text"
//! card X Y "text" | card #N "text"     text X Y "text"
//! pen X Y DX DY ...    marker X Y DX DY ...
//! erase @id | erase X Y W H            clear
//! answer "markdown" | answer #N "..." | answer X Y "..."
//! point X Y ["label"] | point #N ["label"]
//! ```
//!
//! Options: `@id`, `color=NAME|#RRGGBB[AA]` (or a bare colour name), `keep`,
//! `icon=NAME`, `width=N`, `speed=N|slow|normal|fast`, `straight`.

use crate::lines;
use crate::plan::Mapping;

/// Seconds a drawing stays before it fades, and the fade (DrawItem).
pub const LIFE: f64 = 6.0;
pub const FADE_OUT: f64 = 0.8;
/// Drawings on screen at once (the oldest one not kept goes first) and kept ones.
pub const MAX_ON_SCREEN: usize = 24;
pub const MAX_KEPT: usize = 8;
const MAX_LABEL: usize = 120;
const MAX_TEXT: usize = 120;
const MAX_CARD: usize = 600;
const MAX_ANSWER: usize = 4000;
const MAX_STROKE_POINTS: usize = 48;
const MAX_INK_MOVES: usize = 64;
const MAX_STEP: i64 = 99;
const MAX_WIDTH: i64 = 24;
const MIN_ALPHA: u32 = 0x40;
const COLORS: [&str; 15] = [
    "red", "orange", "yellow", "green", "mint", "teal", "cyan", "blue", "indigo", "purple", "pink", "brown", "gray",
    "white", "black",
];
const REFUSED_ICONS: [&str; 2] = ["apple.logo", "applelogo"];
/// The answer card where the model gave it no place: the display's top-right
/// corner (`OverlayGeometry.placeCard`: 16 pt in, 40 pt from the top), 380 pt
/// wide and at most 420 tall.
pub const ANSWER_SIZE: [f64; 2] = [380.0, 420.0];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Box,
    Highlight,
    Circle,
    Ellipse,
    Line,
    Arrow,
    Stroke,
    Step,
    Label,
    Card,
    Text,
    Pen,
    Marker,
    Erase,
    Answer,
}

impl Shape {
    fn from_verb(verb: &str) -> Option<Shape> {
        Some(match verb {
            "box" | "rect" | "rectangle" => Shape::Box,
            "highlight" => Shape::Highlight,
            "circle" => Shape::Circle,
            "ellipse" | "oval" => Shape::Ellipse,
            "line" => Shape::Line,
            "arrow" => Shape::Arrow,
            "stroke" | "polyline" => Shape::Stroke,
            "step" | "badge" => Shape::Step,
            "label" => Shape::Label,
            "card" | "callout" => Shape::Card,
            "text" => Shape::Text,
            "pen" => Shape::Pen,
            "marker" | "highlighter" => Shape::Marker,
            "erase" | "eraser" => Shape::Erase,
            "answer" => Shape::Answer,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Shape::Box => "box",
            Shape::Highlight => "highlight",
            Shape::Circle => "circle",
            Shape::Ellipse => "ellipse",
            Shape::Line => "line",
            Shape::Arrow => "arrow",
            Shape::Stroke => "stroke",
            Shape::Step => "step",
            Shape::Label => "label",
            Shape::Card => "card",
            Shape::Text => "text",
            Shape::Pen => "pen",
            Shape::Marker => "marker",
            Shape::Erase => "erase",
            Shape::Answer => "answer",
        }
    }

    fn takes_element(self) -> bool {
        use Shape::*;
        matches!(
            self,
            Box | Highlight | Circle | Ellipse | Arrow | Step | Label | Card | Answer
        )
    }
    fn takes_label(self) -> bool {
        use Shape::*;
        matches!(self, Box | Highlight | Circle | Ellipse | Arrow | Step)
    }
    fn needs_text(self) -> bool {
        matches!(self, Shape::Label | Shape::Card | Shape::Text | Shape::Answer)
    }
    fn takes_width(self) -> bool {
        use Shape::*;
        matches!(
            self,
            Line | Arrow | Stroke | Pen | Marker | Box | Highlight | Circle | Ellipse
        )
    }
    fn takes_icon(self) -> bool {
        matches!(self, Shape::Label | Shape::Card | Shape::Step | Shape::Answer)
    }
    fn paced(self) -> bool {
        matches!(self, Shape::Stroke | Shape::Pen | Shape::Marker)
    }
    /// Drawn at a pace along its points.
    pub fn is_ink(self) -> bool {
        self.paced()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Spec {
    pub shape: Shape,
    /// Frame pixels as written (empty with `element` or for `answer "..."`).
    pub nums: Vec<i64>,
    pub element: Option<u32>,
    /// K of `step K ...`.
    pub step: Option<i64>,
    /// The label, or the text of label, card, text and answer.
    pub text: Option<String>,
    pub id: Option<String>,
    pub color: Option<String>,
    pub keep: bool,
    pub icon: Option<String>,
    pub width: Option<i64>,
    pub speed: Option<i64>,
    pub straight: bool,
}

impl Spec {
    pub fn new(shape: Shape) -> Spec {
        Spec {
            shape,
            nums: Vec::new(),
            element: None,
            step: None,
            text: None,
            id: None,
            color: None,
            keep: false,
            icon: None,
            width: None,
            speed: None,
            straight: false,
        }
    }
}

/// What a show line asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum Show {
    Draw(Spec),
    Clear,
    /// Guide's `point`: the companion flies there, with a label pill and,
    /// on an element, a box around it.
    Point {
        at: Option<(i64, i64)>,
        element: Option<u32>,
        label: Option<String>,
    },
}

/// A draw or point line, or None for every other line (they go to
/// `lines::parse`). `point "instruction"` (no place) is None too.
pub fn parse(line: &str) -> Option<Result<Show, String>> {
    let line = line.trim();
    let end = line.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(line.len());
    let (word, rest) = line.split_at(end);
    if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
        return None;
    }
    let verb = word.to_ascii_lowercase();
    let rest = rest.trim();
    if verb == "clear" {
        return rest.is_empty().then_some(Ok(Show::Clear));
    }
    if verb == "point" {
        return point(rest);
    }
    let shape = Shape::from_verb(&verb)?;
    Some(draw(shape, rest))
}

fn point(rest: &str) -> Option<Result<Show, String>> {
    let toks = tokens(rest).ok()?;
    let (at, element, i) = match toks.first() {
        Some(t) if element_ref(t).is_some() => (None, element_ref(t), 1),
        Some(t) if number(t).is_some() => match toks.get(1).and_then(|t| number(t)) {
            Some(y) => (Some((number(t)?, y)), None, 2),
            None => return Some(Err("point needs X Y".into())),
        },
        _ => return None, // `point "Open the menu"`: an instruction, nothing to show
    };
    let label = match toks.get(i) {
        Some(t) if quoted(t) => match one_line(t, MAX_LABEL) {
            Ok(s) => Some(s).filter(|s| !s.is_empty()),
            Err(e) => return Some(Err(e)),
        },
        Some(t) => return Some(Err(format!("unknown point option {t:?}"))),
        None => None,
    };
    if toks.len() > i + label.is_some() as usize {
        return Some(Err("point takes X Y or #N and one label".into()));
    }
    Some(Ok(Show::Point { at, element, label }))
}

/// Split on spaces and commas outside quotes (mirror of `draw.tokens`).
fn tokens(rest: &str) -> Result<Vec<&str>, String> {
    let mut out = Vec::new();
    let b = rest.as_bytes();
    let mut i = 0;
    loop {
        while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\n' | b',') {
            i += 1;
        }
        if i >= b.len() {
            return Ok(out);
        }
        let start = i;
        if b[i] == b'"' || b[i] == b'\'' {
            let q = b[i];
            i += 1;
            loop {
                match b.get(i) {
                    None => return Err("unterminated quoted string".into()),
                    Some(b'\\') => i += 2,
                    Some(&c) if c == q => break,
                    Some(_) => i += 1,
                }
            }
            i += 1;
        } else {
            while i < b.len() && !matches!(b[i], b' ' | b'\t' | b'\n' | b',' | b'"' | b'\'') {
                i += 1;
            }
        }
        out.push(&rest[start..i.min(b.len())]);
    }
}

fn quoted(t: &str) -> bool {
    t.len() >= 2 && t.starts_with(['"', '\'']) && t.chars().next() == t.chars().last()
}

fn number(t: &str) -> Option<i64> {
    lines::int(Some(t)).ok()
}

fn element_ref(t: &str) -> Option<u32> {
    let d = t.strip_prefix('#')?;
    if d.is_empty() || d.len() > 6 || !d.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    d.parse().ok().filter(|n| *n >= 1)
}

fn printable(s: &str, newlines: bool) -> bool {
    !s.chars()
        .any(|c| c.is_control() && !(newlines && (c == '\n' || c == '\t')))
}

/// A label or short text: one line, whitespace collapsed.
fn one_line(raw: &str, limit: usize) -> Result<String, String> {
    let s = lines::unquote(raw)?.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > limit || !printable(&s, false) {
        return Err(format!("text must be 1-{limit} printable chars on one line"));
    }
    Ok(s)
}

fn text(raw: &str, shape: Shape) -> Result<String, String> {
    let verb = shape.name();
    if matches!(shape, Shape::Card | Shape::Answer) {
        let limit = if shape == Shape::Card { MAX_CARD } else { MAX_ANSWER };
        let s = lines::unquote(raw)?.trim().to_string();
        if s.is_empty() {
            return Err(format!("{verb} needs text"));
        }
        if s.chars().count() > limit {
            return Err(format!("{verb} text longer than {limit} chars"));
        }
        if !printable(&s, true) {
            return Err(format!("{verb} text has control characters"));
        }
        return Ok(s);
    }
    let s = one_line(raw, if shape == Shape::Text { MAX_TEXT } else { MAX_LABEL })?;
    if shape.needs_text() && s.is_empty() {
        return Err(format!("{verb} needs text"));
    }
    Ok(s)
}

fn options(spec: &mut Spec, opts: &[&str]) -> Result<(), String> {
    let verb = spec.shape.name();
    for o in opts {
        let (key, value) = o.split_once('=').map_or((*o, None), |(k, v)| (k, Some(v)));
        let key = key.to_ascii_lowercase();
        let valid_id = |n: &str| {
            (1..=24).contains(&n.len()) && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        };
        if let Some(name) = o.strip_prefix('@').or(value.filter(|_| key == "id")) {
            if !valid_id(name) {
                return Err(format!("bad id {o:?}: 1-24 letters, digits, - or _"));
            }
            spec.id = Some(name.to_string());
        } else if key == "keep" && value.is_none() {
            spec.keep = true;
        } else if key == "straight" && value.is_none() && spec.shape == Shape::Arrow {
            spec.straight = true;
        } else if (matches!(key.as_str(), "color" | "colour") && value.is_some())
            || (value.is_none() && COLORS.contains(&key.as_str()))
        {
            let c = value.unwrap_or(&key).to_ascii_lowercase();
            let hex = c
                .strip_prefix('#')
                .filter(|h| matches!(h.len(), 6 | 8) && h.bytes().all(|b| b.is_ascii_hexdigit()));
            if let Some(h) = hex {
                if h.len() == 8 && u32::from_str_radix(&h[6..], 16).unwrap_or(0) < MIN_ALPHA {
                    return Err(format!("color {c:?} is nearly invisible"));
                }
            } else if !COLORS.contains(&c.as_str()) {
                return Err(format!("unknown color {c:?}"));
            }
            spec.color = Some(c);
        } else if key == "icon"
            && spec.shape.takes_icon()
            && let Some(v) = value
        {
            let ok = (1..=48).contains(&v.len())
                && v.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.');
            if !ok || REFUSED_ICONS.contains(&v) {
                return Err(format!("bad icon {v:?}"));
            }
            spec.icon = Some(v.to_string());
        } else if key == "width"
            && spec.shape.takes_width()
            && let Some(v) = value
        {
            match number(v) {
                Some(w) if (1..=MAX_WIDTH).contains(&w) => spec.width = Some(w),
                _ => return Err(format!("width must be 1-{MAX_WIDTH}")),
            }
        } else if key == "speed"
            && spec.shape.paced()
            && let Some(v) = value
        {
            let s = match v.to_ascii_lowercase().as_str() {
                "slow" => Some(300),
                "normal" => Some(700),
                "fast" => Some(1600),
                _ => number(v),
            };
            match s {
                Some(s) if (50..=4000).contains(&s) => spec.speed = Some(s),
                _ => return Err("speed must be slow, normal, fast or 50-4000".into()),
            }
        } else {
            return Err(format!("unknown {verb} option {o:?}"));
        }
    }
    Ok(())
}

fn draw(shape: Shape, rest: &str) -> Result<Show, String> {
    let verb = shape.name();
    let toks = tokens(rest)?;
    let mut spec = Spec::new(shape);
    let mut i = 0;
    if shape == Shape::Step {
        let k = toks.first().and_then(|t| number(t)).ok_or("step needs K X Y or K #N")?;
        if !(1..=MAX_STEP).contains(&k) {
            return Err(format!("step number must be 1-{MAX_STEP}"));
        }
        spec.step = Some(k);
        i = 1;
    }
    let mut nums = Vec::new();
    if let Some(n) = toks.get(i).and_then(|t| element_ref(t)) {
        if !shape.takes_element() {
            return Err(format!("{verb} takes coordinates, not #N"));
        }
        spec.element = Some(n);
        i += 1;
    } else {
        while let Some(v) = toks.get(i).and_then(|t| number(t)) {
            nums.push(v);
            i += 1;
        }
    }
    if let Some(t) = toks.get(i).filter(|t| quoted(t)) {
        if !(shape.takes_label() || shape.needs_text()) {
            return Err(format!("{verb} takes no text"));
        }
        spec.text = Some(text(t, shape)?).filter(|s| !s.is_empty());
        i += 1;
    }
    options(&mut spec, &toks[i..])?;
    if shape.needs_text() && spec.text.is_none() {
        return Err(format!("{verb} needs text"));
    }
    if spec.element.is_none() {
        let n = nums.len();
        let ok = match shape {
            Shape::Box | Shape::Highlight | Shape::Ellipse | Shape::Line | Shape::Arrow => n == 4,
            Shape::Circle => n == 3 && nums[2] > 0,
            Shape::Label | Shape::Card | Shape::Text | Shape::Step => n == 2,
            Shape::Stroke => n % 2 == 0 && (4..=2 * MAX_STROKE_POINTS).contains(&n),
            Shape::Pen | Shape::Marker => n % 2 == 0 && (4..=2 + 2 * MAX_INK_MOVES).contains(&n),
            Shape::Erase => (n == 0 && spec.id.is_some()) || (n == 4 && spec.id.is_none()),
            Shape::Answer => n == 0 || n == 2,
        };
        if !ok {
            return Err(format!("bad {verb} line: wrong numbers"));
        }
        if matches!(shape, Shape::Box | Shape::Highlight | Shape::Ellipse | Shape::Erase)
            && n == 4
            && (nums[2] <= 0 || nums[3] <= 0)
        {
            return Err(format!("{verb} needs positive W H"));
        }
        spec.nums = nums;
    }
    Ok(Show::Draw(spec))
}

// ------------------------------------------------------------- placement

/// Where a drawing lands, in global points (DrawPlacement).
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    /// Bounds of the shape: a box, the circle's square, the path's bounds.
    pub rect: [f64; 4],
    /// Line and arrow ends, stroke and ink points.
    pub points: Vec<[f64; 2]>,
    /// Where text, badges and cards attach.
    pub anchor: [f64; 2],
}

impl Place {
    pub fn new_rect(rect: [f64; 4]) -> Place {
        Place {
            rect,
            points: Vec::new(),
            anchor: [rect[0] + rect[2] / 2.0, rect[1] + rect[3]],
        }
    }
    pub fn new_at(p: [f64; 2]) -> Place {
        Place {
            rect: [p[0] - 13.0, p[1] - 13.0, 26.0, 26.0],
            points: Vec::new(),
            anchor: p,
        }
    }
    fn path(points: Vec<[f64; 2]>) -> Place {
        let mut p = Place::new_rect(bounding(&points));
        p.points = points;
        p
    }
}

fn bounding(pts: &[[f64; 2]]) -> [f64; 4] {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for p in pts {
        (x0, y0, x1, y1) = (x0.min(p[0]), y0.min(p[1]), x1.max(p[0]), y1.max(p[1]));
    }
    [x0, y0, x1 - x0, y1 - y0]
}

/// A frame-pixel rect (corner and size) in global points.
pub fn rect_to_global(m: &Mapping, r: [i64; 4]) -> Result<[f64; 4], String> {
    let (sx, sy) = scale(m);
    let (x, y) = m.to_global(r[0], r[1])?;
    Ok([x - sx / 2.0, y - sy / 2.0, r[2] as f64 * sx, r[3] as f64 * sy])
}

fn scale(m: &Mapping) -> (f64, f64) {
    (m.region[2] / m.frame[0] as f64, m.region[3] / m.frame[1] as f64)
}

/// Where `spec` lands on the frame it was written for. None for an answer
/// with no place (the overlay puts it top right). A point outside the frame
/// is an error, as for a click.
pub fn place(spec: &Spec, m: &Mapping) -> Result<Option<Place>, String> {
    let n = &spec.nums;
    let g = |x: i64, y: i64| m.to_global(x, y).map(|(x, y)| [x, y]);
    let (sx, _) = scale(m);
    Ok(Some(match spec.shape {
        Shape::Box | Shape::Highlight | Shape::Ellipse | Shape::Erase => {
            Place::new_rect(rect_to_global(m, [n[0], n[1], n[2], n[3]])?)
        }
        Shape::Circle => {
            let c = g(n[0], n[1])?;
            let r = n[2] as f64 * sx;
            Place::new_rect([c[0] - r, c[1] - r, 2.0 * r, 2.0 * r])
        }
        Shape::Line | Shape::Arrow => {
            let (a, b) = (g(n[0], n[1])?, g(n[2], n[3])?);
            let mut p = Place::path(vec![a, b]);
            p.anchor = a;
            p
        }
        Shape::Stroke => Place::path(n.chunks(2).map(|c| g(c[0], c[1])).collect::<Result<_, _>>()?),
        Shape::Pen | Shape::Marker => {
            let (mut x, mut y) = (n[0], n[1]);
            let mut pts = vec![g(x, y)?];
            for d in n[2..].chunks(2) {
                (x, y) = (x + d[0], y + d[1]);
                pts.push(g(x, y)?);
            }
            Place::path(pts)
        }
        Shape::Step | Shape::Label | Shape::Card | Shape::Text | Shape::Answer => match n.as_slice() {
            [x, y] => Place::new_at(g(*x, *y)?),
            _ => return Ok(None),
        },
    }))
}

/// Where `spec` lands on an element whose frame is `el` (global points).
/// `bounds`: its display, so an arrow starts inside it.
pub fn place_on(spec: &Spec, el: [f64; 4], bounds: Option<[f64; 4]>) -> Option<Place> {
    let [x, y, w, h] = el;
    let inset = |dx: f64, dy: f64| [x - dx, y - dy, w + 2.0 * dx, h + 2.0 * dy];
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    Some(match spec.shape {
        Shape::Box | Shape::Highlight => Place::new_rect(inset(4.0, 4.0)),
        Shape::Ellipse => Place::new_rect(inset(10.0, 8.0)),
        Shape::Circle => {
            let r = w.hypot(h) / 2.0 + 4.0;
            Place::new_rect([cx - r, cy - r, 2.0 * r, 2.0 * r])
        }
        Shape::Arrow => {
            let (a, b) = arrow_to_element(el, bounds);
            let mut p = Place::path(vec![a, b]);
            p.anchor = a;
            p
        }
        // Pinned to the element's left edge, like a margin number.
        Shape::Step => Place::new_at([x - 4.0, cy]),
        Shape::Label => Place {
            rect: el,
            points: Vec::new(),
            anchor: [cx, y + h + 6.0],
        },
        Shape::Card | Shape::Answer => Place {
            rect: el,
            points: Vec::new(),
            anchor: [x + w + 12.0, y],
        },
        _ => return None,
    })
}

/// An arrow that comes in from outside the element (up-left first, then the
/// other corners) and stops just short of its edge.
fn arrow_to_element(el: [f64; 4], bounds: Option<[f64; 4]>) -> ([f64; 2], [f64; 2]) {
    const REACH: f64 = 90.0;
    let [x, y, w, h] = el;
    let mut start = [x - REACH, y - REACH * 0.6];
    for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let s = [
            if dx < 0.0 { x } else { x + w } + dx * REACH,
            if dy < 0.0 { y } else { y + h } + dy * REACH * 0.6,
        ];
        let inside = bounds.is_none_or(|b| {
            s[0] >= b[0] + 12.0 && s[0] <= b[0] + b[2] - 12.0 && s[1] >= b[1] + 12.0 && s[1] <= b[1] + b[3] - 12.0
        });
        if inside {
            start = s;
            break;
        }
    }
    (start, edge_point([x - 6.0, y - 6.0, w + 12.0, h + 12.0], start))
}

/// Where the segment from `p` to the centre of `r` enters `r`.
fn edge_point(r: [f64; 4], p: [f64; 2]) -> [f64; 2] {
    let c = [r[0] + r[2] / 2.0, r[1] + r[3] / 2.0];
    let (dx, dy) = (p[0] - c[0], p[1] - c[1]);
    if dx == 0.0 && dy == 0.0 {
        return c;
    }
    let tx = if dx == 0.0 {
        f64::INFINITY
    } else {
        r[2] / 2.0 / dx.abs()
    };
    let ty = if dy == 0.0 {
        f64::INFINITY
    } else {
        r[3] / 2.0 / dy.abs()
    };
    let t = tx.min(ty).min(1.0);
    [c[0] + dx * t, c[1] + dy * t]
}

fn intersects(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

fn union(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let (x0, y0) = (a[0].min(b[0]), a[1].min(b[1]));
    [
        x0,
        y0,
        (a[0] + a[2]).max(b[0] + b[2]) - x0,
        (a[1] + a[3]).max(b[1] + b[3]) - y0,
    ]
}

/// Everything the overlay may paint for it, with room to spare: the shape
/// with its stroke and glow, a label pill on any side the overlay may pick
/// (at most 320 x 48), a note card or the answer card on any side of its
/// target (DrawMetrics: 280 x 340, 380 x 420). Wider than SecureFields.covers
/// on the Mac, which checks only the anchor: here the overlay lays cards and
/// labels out after the check, so the check takes every place they can go.
pub fn paint_bounds(spec: &Spec, place: &Place) -> [f64; 4] {
    const PILL: [f64; 2] = [320.0, 48.0];
    const CARD: [f64; 2] = [280.0, 340.0];
    let [ax, ay] = place.anchor;
    let around = |w: f64, h: f64, gap: f64| [ax - gap - w, ay - gap - h, 2.0 * (w + gap), 2.0 * (h + gap)];
    let [x, y, w, h] = place.rect;
    let pad = spec.width.unwrap_or(16) as f64 / 2.0 + 12.0;
    let shape = [x - pad, y - pad, w + 2.0 * pad, h + 2.0 * pad];
    match spec.shape {
        Shape::Label | Shape::Step | Shape::Text => union(shape, around(PILL[0], PILL[1], 26.0)),
        Shape::Card => union(shape, around(CARD[0], CARD[1], 14.0)),
        Shape::Answer => union(shape, around(ANSWER_SIZE[0], ANSWER_SIZE[1], 14.0)),
        _ if spec.text.is_some() => union(
            shape,
            [
                x - PILL[0] - 10.0,
                y - PILL[1] - 8.0,
                w + 2.0 * (PILL[0] + 10.0),
                h + 2.0 * (PILL[1] + 8.0),
            ],
        ),
        _ => shape,
    }
}

/// True when what it paints would cover part of a password field.
pub fn covers(bounds: [f64; 4], fields: &[[f64; 4]]) -> bool {
    fields.iter().any(|f| intersects(*f, bounds))
}

/// Seconds to draw it: ink at its pace (0.2-6 s), shapes a short stroke-in.
pub fn draw_time(spec: &Spec, place: &Place) -> f64 {
    if !spec.shape.is_ink() {
        return 0.45;
    }
    let speed = spec.speed.unwrap_or(match spec.shape {
        Shape::Marker => 900,
        Shape::Stroke => 1400,
        _ => 700,
    }) as f64;
    let len: f64 = place
        .points
        .windows(2)
        .map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]))
        .sum();
    (len / speed.max(1.0)).clamp(0.2, 6.0)
}

/// How long a drawing stays before it fades; None while kept. Fork: on the
/// Mac an answer stays until its close button or Esc; the sway overlay
/// takes no clicks, so an answer stays long enough to read (20 s, plus a
/// third of a second a word, at most 2 min), then fades.
pub fn life(spec: &Spec) -> Option<f64> {
    if spec.keep {
        return None;
    }
    if spec.shape == Shape::Answer {
        let words = spec.text.as_deref().unwrap_or_default().split_whitespace().count();
        return Some((10.0 + words as f64 / 3.0).clamp(20.0, 120.0));
    }
    Some(LIFE)
}

// ------------------------------------------------------------- the board

/// One drawing on screen, as the client counts it.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub uid: u64,
    pub name: Option<String>,
    /// When it starts fading; infinity while kept.
    pub until: f64,
    pub rect: [f64; 4],
    pub anchor: [f64; 2],
}

impl Item {
    pub fn keep(&self) -> bool {
        self.until == f64::INFINITY
    }
}

/// Every drawing on screen, with the client's limits (DrawBoard).
#[derive(Debug, Default)]
pub struct Board {
    pub items: Vec<Item>,
    next: u64,
}

impl Board {
    pub fn uid(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    pub fn expire(&mut self, now: f64) {
        self.items.retain(|i| now <= i.until + FADE_OUT);
    }

    fn kept(&self) -> usize {
        self.items.iter().filter(|i| i.keep()).count()
    }

    /// Add it, or replace the drawing with the same @id. Returns the uids
    /// that leave the screen: the one it replaced, or the oldest drawings
    /// not kept when the screen is full.
    pub fn add(&mut self, item: Item) -> Result<Vec<u64>, String> {
        if let Some(name) = &item.name
            && let Some(i) = self.items.iter().position(|o| o.name.as_ref() == Some(name))
        {
            if item.keep() && !self.items[i].keep() && self.kept() >= MAX_KEPT {
                return Err(format!("draw_limit: at most {MAX_KEPT} kept drawings"));
            }
            let old = std::mem::replace(&mut self.items[i], item);
            return Ok(vec![old.uid]);
        }
        if item.keep() && self.kept() >= MAX_KEPT {
            return Err(format!(
                "draw_limit: at most {MAX_KEPT} kept drawings; erase some first"
            ));
        }
        let mut gone = Vec::new();
        while self.items.len() >= MAX_ON_SCREEN {
            let i = self
                .items
                .iter()
                .position(|o| !o.keep())
                .ok_or(format!("draw_limit: {MAX_ON_SCREEN} drawings on screen; clear first"))?;
            gone.push(self.items.remove(i).uid);
        }
        self.items.push(item);
        Ok(gone)
    }

    pub fn erase_name(&mut self, name: &str) -> Vec<u64> {
        self.take(|i| i.name.as_deref() == Some(name))
    }

    /// The eraser: every drawing whose bounds touch `r` goes.
    pub fn erase_touching(&mut self, r: [f64; 4]) -> Vec<u64> {
        self.take(|i| {
            let [x, y, w, h] = i.rect;
            let [ax, ay] = i.anchor;
            intersects([x - 2.0, y - 2.0, w + 4.0, h + 4.0], r)
                || (ax >= r[0] && ax <= r[0] + r[2] && ay >= r[1] && ay <= r[1] + r[3])
        })
    }

    fn take(&mut self, hit: impl Fn(&Item) -> bool) -> Vec<u64> {
        let (gone, keep): (Vec<Item>, Vec<Item>) = self.items.drain(..).partition(|i| hit(i));
        self.items = keep;
        gone.into_iter().map(|i| i.uid).collect()
    }

    /// Every drawing goes; returns the @ids of the named ones.
    pub fn clear(&mut self) -> Vec<String> {
        self.items.drain(..).filter_map(|i| i.name).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(line: &str) -> Spec {
        match parse(line) {
            Some(Ok(Show::Draw(s))) => s,
            other => panic!("{line}: {other:?}"),
        }
    }

    #[test]
    fn canonical_lines_parse_like_the_brain_writes_them() {
        let s = spec(r#"box 10 20 30 40 "Save" @save color=red width=4 keep"#);
        assert_eq!((s.shape, s.nums.clone()), (Shape::Box, vec![10, 20, 30, 40]));
        assert_eq!(
            (s.text.as_deref(), s.id.as_deref(), s.color.as_deref(), s.width, s.keep),
            (Some("Save"), Some("save"), Some("red"), Some(4), true)
        );
        let a = spec(r##"answer "# Steps\n1. Open\n- \"quoted\"""##);
        assert_eq!(a.text.as_deref(), Some("# Steps\n1. Open\n- \"quoted\""));
        assert_eq!(spec("step 3 #4 \"Here\"").step, Some(3));
        assert_eq!(spec("step 3 #4").element, Some(4));
        assert!(spec("arrow 1 2 3 4 straight").straight);
        assert_eq!(spec("pen 5 5 10 0 0 10 speed=fast").speed, Some(1600));
        assert_eq!(spec("erase @save").id.as_deref(), Some("save"));
        assert_eq!(parse("clear"), Some(Ok(Show::Clear)));
        assert_eq!(
            parse(r#"point 5 6 "Click here""#),
            Some(Ok(Show::Point {
                at: Some((5, 6)),
                element: None,
                label: Some("Click here".into())
            }))
        );
        assert_eq!(
            parse("point #3"),
            Some(Ok(Show::Point {
                at: None,
                element: Some(3),
                label: None
            }))
        );
    }

    #[test]
    fn other_lines_are_not_drawings_and_bad_ones_are_refused() {
        for line in [
            "click 1 2",
            "type \"x\"",
            "point \"Open the menu\"",
            "clearall",
            "clear now",
            "say \"hi\"",
        ] {
            assert!(parse(line).is_none(), "{line}");
        }
        for line in [
            "box 1 2 3",
            "circle 1 2 0",
            "line 1 2 3 4 \"x\"",
            "label 1 2",
            "box 1 2 3 4 color=#ff000010",
            "box 1 2 3 4 icon=apple.logo",
            "text 1 2 \"unterminated",
            "stroke 1 2",
            "erase 1 2 3 4 @x",
            "step 100 1 2",
            "arrow 1 2 3 4 bogus",
        ] {
            assert!(matches!(parse(line), Some(Err(_))), "{line}: {:?}", parse(line));
        }
    }

    #[test]
    fn placement_maps_frame_pixels_to_points() {
        // A 1000x500 frame of a 2000x1000 point display at 100,0: 2 points a pixel.
        let m = Mapping {
            region: [100.0, 0.0, 2000.0, 1000.0],
            frame: [1000, 500],
        };
        let b = place(&spec("box 10 20 30 40"), &m).unwrap().unwrap();
        assert_eq!(b.rect, [120.0, 40.0, 60.0, 80.0]);
        let c = place(&spec("circle 10 10 5"), &m).unwrap().unwrap();
        assert_eq!(c.rect, [111.0, 11.0, 20.0, 20.0]);
        let p = place(&spec("pen 0 0 10 0 0 10"), &m).unwrap().unwrap();
        assert_eq!(p.points, vec![[101.0, 1.0], [121.0, 1.0], [121.0, 21.0]]);
        assert!(
            place(&spec("answer \"hi\""), &m).unwrap().is_none(),
            "the overlay places it"
        );
        assert!(place(&spec("box 999 499 5 5"), &m).is_ok());
        assert!(place(&spec("line 0 0 1000 10"), &m).is_err(), "outside the frame");
        let arrow = place_on(
            &spec("arrow #1"),
            [500.0, 500.0, 40.0, 20.0],
            Some([0.0, 0.0, 1920.0, 1200.0]),
        )
        .unwrap();
        assert_eq!(arrow.points[0], [410.0, 446.0], "comes in from the top left");
    }

    #[test]
    fn the_board_keeps_the_limits() {
        let mut b = Board::default();
        let item = |b: &mut Board, name: Option<&str>, keep: bool| Item {
            uid: b.uid(),
            name: name.map(str::to_string),
            until: if keep { f64::INFINITY } else { 6.0 },
            rect: [0.0, 0.0, 10.0, 10.0],
            anchor: [5.0, 10.0],
        };
        for _ in 0..MAX_KEPT {
            let i = item(&mut b, None, true);
            b.add(i).unwrap();
        }
        let extra = item(&mut b, None, true);
        assert!(b.add(extra).unwrap_err().starts_with("draw_limit"));
        let first = item(&mut b, Some("a"), false);
        let first_uid = first.uid;
        b.add(first).unwrap();
        let again = item(&mut b, Some("a"), false);
        assert_eq!(b.add(again).unwrap(), vec![first_uid], "same @id replaces");
        for _ in b.items.len()..MAX_ON_SCREEN {
            let i = item(&mut b, None, false);
            b.add(i).unwrap();
        }
        let more = item(&mut b, None, false);
        let gone = b.add(more).unwrap();
        assert_eq!(gone.len(), 1, "the oldest one not kept goes");
        assert_eq!(b.items.len(), MAX_ON_SCREEN);
        assert_eq!(b.erase_touching([100.0, 100.0, 5.0, 5.0]), Vec::<u64>::new());
        b.expire(7.0);
        assert_eq!(b.items.len(), MAX_KEPT, "faded ones go, kept ones stay");
        assert_eq!(b.clear(), Vec::<String>::new());
    }

    #[test]
    fn a_drawing_over_a_password_field_is_caught() {
        let field = |x: f64, y: f64| [[x, y, 100.0, 20.0]];
        let b = paint_bounds(&spec("box 0 0 1 1"), &Place::new_rect([100.0, 100.0, 50.0, 20.0]));
        assert!(covers(b, &field(155.0, 110.0)), "the glow reaches it");
        assert!(!covers(b, &field(300.0, 110.0)));
        let labeled = paint_bounds(
            &spec(r#"box 0 0 1 1 "Save""#),
            &Place::new_rect([100.0, 100.0, 50.0, 20.0]),
        );
        assert!(covers(labeled, &field(300.0, 110.0)), "its label may go beside it");
        let at = Place::new_at([500.0, 500.0]);
        assert!(covers(
            paint_bounds(&spec(r#"label 0 0 "x""#), &at),
            &field(600.0, 520.0)
        ));
        assert!(
            covers(paint_bounds(&spec(r#"card 0 0 "x""#), &at), &field(200.0, 700.0)),
            "a card left and below"
        );
        assert!(!covers(
            paint_bounds(&spec(r#"card 0 0 "x""#), &at),
            &field(1000.0, 1000.0)
        ));
    }
}
