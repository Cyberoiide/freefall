//! Fork (MYS-410): draw lines, `point` and `ink.draw` on the overlay. The
//! macOS client's `runDraw` / `show` (ClientSession.swift): place the
//! drawing, check it (password fields, the board's limits), tell the overlay
//! through `notify`, acknowledge with `observed.via overlay`. Nothing here
//! posts input.
//!
//! Overlay events (JSON, see `packaging/sway/freefall-overlay`):
//! `draw {uid, shape, rect, points, anchor, placed, on_element, text, color,
//! width, icon, step, straight, life, draw_time}`, `draw.erase {uids}`,
//! `draw.clear`, `point {x, y}`.

use serde_json::{Value, json};

use super::Client;
use crate::draw::{self, Item, Place, Shape, Show, Spec};
use crate::plan::Mapping;
use crate::privacy::AxNode;
use crate::protocol::{InkDraw, WireCommand, ev};
use crate::transport::Transport;

/// Seconds an `ink.draw` shape shows when the brain gives no ttl.
const INK_TTL: f64 = 1.2;
/// The longest it shows (it is off the board, so off its limits).
const INK_MAX_TTL: f64 = 10.0;

impl<T: Transport> Client<T> {
    /// A draw line or `point`: shown on the overlay, acknowledged as
    /// `via overlay`, or refused with draw_limit / draw_secure_field.
    pub(super) fn show_drawing(&mut self, c: &WireCommand, show: Show) -> Result<Value, String> {
        let now = self.now();
        self.board.expire(now);
        let mapping = self.mapping_for(c);
        let spec = match show {
            Show::Clear => {
                self.board.clear();
                self.tell(json!({ "ev": "draw.clear" }));
                return Ok(json!({ "via": "overlay" }));
            }
            Show::Point { at, element, label } => return self.point(c, mapping, at, element, label),
            Show::Draw(spec) => spec,
        };
        if spec.shape == Shape::Erase {
            let gone = match &spec.id {
                Some(name) => self.board.erase_name(name),
                None => {
                    let m = mapping.ok_or("no_frame_mapping")?;
                    let place = draw::place(&spec, &m)?.ok_or("no_frame_mapping")?;
                    self.board.erase_touching(place.rect)
                }
            };
            self.erase(gone);
            return Ok(json!({ "via": "overlay" }));
        }
        let bounds = self.b.capture.display_bounds(self.cfg.scope.display());
        let (place, on_element) = match spec.element {
            Some(n) => {
                let el = self.element_rect(c, n, mapping)?;
                (
                    Some(draw::place_on(&spec, el, bounds).ok_or("bad_command: no such drawing on an element")?),
                    true,
                )
            }
            None => (draw::place(&spec, &mapping.ok_or("no_frame_mapping")?)?, false),
        };
        // An answer with no place: the overlay's top-right corner.
        let placed = place.is_some();
        let place = match place {
            Some(p) => p,
            None => {
                let [bx, by, bw, _] = bounds.unwrap_or([0.0, 0.0, 1920.0, 1080.0]);
                let [w, h] = draw::ANSWER_SIZE;
                let rect = [bx + bw - 16.0 - w, by + 40.0, w, h];
                Place {
                    rect,
                    points: Vec::new(),
                    anchor: [rect[0], rect[1]],
                }
            }
        };
        self.add_drawing(&spec, place, placed, on_element)?;
        Ok(json!({ "via": "overlay" }))
    }

    /// Guide's `point`: the companion flies there (the real pointer never
    /// moves), an element gets a box, and the label shows under it.
    fn point(
        &mut self,
        c: &WireCommand,
        mapping: Option<Mapping>,
        at: Option<(i64, i64)>,
        element: Option<u32>,
        label: Option<String>,
    ) -> Result<Value, String> {
        let (p, rect) = match (at, element) {
            (_, Some(n)) => {
                let r = self.element_rect(c, n, mapping)?;
                ([r[0] + r[2] / 2.0, r[1] + r[3] / 2.0], Some(r))
            }
            (Some((x, y)), None) => {
                let (x, y) = mapping.ok_or("no_frame_mapping")?.to_global(x, y)?;
                ([x, y], None)
            }
            (None, None) => return Ok(json!({ "via": "noop" })),
        };
        let mut shows = Vec::new();
        // Under the companion, which lands on the point, and its state pill
        // (the Mac puts it at +34, where the sway overlay's pill is).
        let mut below = p[1] + 68.0;
        if let Some(r) = rect.filter(|r| r[2] > 2.0 && r[3] > 2.0) {
            let place = Place {
                rect: [r[0] - 4.0, r[1] - 4.0, r[2] + 8.0, r[3] + 8.0],
                points: Vec::new(),
                anchor: [p[0], r[1] + r[3] + 4.0],
            };
            shows.push((Spec::new(Shape::Box), place, true));
            below = below.max(r[1] + r[3] + 8.0);
        }
        if let Some(text) = label {
            let mut spec = Spec::new(Shape::Label);
            spec.text = Some(text);
            let place = Place {
                rect: [p[0], p[1], 0.0, 0.0],
                points: Vec::new(),
                anchor: [p[0], below],
            };
            shows.push((spec, place, false));
        }
        // Checked before the companion flies: nothing shows if one is refused.
        let mut label = Spec::new(Shape::Label);
        label.text = Some(String::new());
        self.check_secure(&label, &Place::new_at(p))?;
        for (spec, place, _) in &shows {
            self.check_secure(spec, place)?;
        }
        self.tell(json!({ "ev": "point", "x": p[0], "y": p[1] }));
        for (spec, place, on_element) in shows {
            self.add_drawing(&spec, place, true, on_element)?;
        }
        Ok(json!({ "via": "overlay" }))
    }

    /// Refused when what it paints would cover a password field
    /// (draw_secure_field). Every drawing goes through here first.
    fn check_secure(&mut self, spec: &Spec, place: &Place) -> Result<(), String> {
        let Some(m) = self.frames.back().map(|(_, m)| *m) else {
            return Ok(());
        };
        let fields = self
            .secure_fields(&m)
            .map_err(|e| format!("draw_secure_field: could not read the target's fields ({e})"))?;
        if draw::covers(draw::paint_bounds(spec, place), &fields) {
            return Err("draw_secure_field: never drawn over a password field".into());
        }
        Ok(())
    }

    /// Put it on the board (its limits) and on the overlay.
    fn add_drawing(&mut self, spec: &Spec, place: Place, placed: bool, on_element: bool) -> Result<(), String> {
        self.check_secure(spec, &place)?;
        let life = draw::life(spec);
        let draw_time = draw::draw_time(spec, &place);
        let uid = self.board.uid();
        let item = Item {
            uid,
            name: spec.id.clone(),
            until: life.map_or(f64::INFINITY, |l| self.now() + draw_time + l),
            rect: place.rect,
            anchor: place.anchor,
        };
        let gone = self.board.add(item)?;
        self.erase(gone);
        self.tell(json!({
            "ev": "draw",
            "uid": uid,
            "shape": spec.shape.name(),
            "rect": place.rect,
            "points": place.points,
            "anchor": place.anchor,
            "placed": placed,
            "on_element": on_element,
            "text": spec.text,
            "color": spec.color,
            "width": spec.width,
            "icon": spec.icon,
            "step": spec.step,
            "straight": spec.straight,
            "life": life,
            "draw_time": draw_time,
        }));
        Ok(())
    }

    fn erase(&mut self, uids: Vec<u64>) {
        if !uids.is_empty() {
            self.tell(json!({ "ev": "draw.erase", "uids": uids }));
        }
    }

    /// Every drawing goes. `by_user` (Esc, the clear key): the brain hears
    /// it (`draw.event cleared`), so the model does not draw them again.
    pub(super) fn clear_drawings(&mut self, by_user: bool) -> Result<(), String> {
        if !self.cfg.draw {
            return Ok(());
        }
        self.board.expire(self.now());
        let had = !self.board.items.is_empty();
        let mut ids = self.board.clear();
        ids.truncate(32);
        self.tell(json!({ "ev": "draw.clear" }));
        if had && by_user {
            self.send(ev::DRAW_EVENT, &json!({ "kind": "cleared", "ids": ids, "by": "user" }))?;
        }
        Ok(())
    }

    /// `ink.draw` (v1): a short-lived shape, off the board. The brain sends
    /// a dashed rect for `inspect`.
    pub(super) fn ink(&mut self, d: &InkDraw) {
        if !self.cfg.draw {
            return;
        }
        if d.shape == "clear" {
            self.board.clear();
            self.tell(json!({ "ev": "draw.clear" }));
            return;
        }
        let Some(m) = self.frames.back().map(|(_, m)| *m) else {
            return;
        };
        let n = |k: &str| d.params.get(k).and_then(Value::as_f64).map(|v| v.round() as i64);
        let g = |x: Option<i64>, y: Option<i64>| m.to_global(x?, y?).ok().map(|(x, y)| [x, y]);
        let place = match d.shape.as_str() {
            "rect" => {
                let (Some(x), Some(y), Some(w), Some(h)) = (n("x"), n("y"), n("w"), n("h")) else {
                    return;
                };
                draw::rect_to_global(&m, [x, y, w, h])
                    .ok()
                    .map(|rect| ("inspect", Place::new_rect(rect)))
            }
            "circle" => g(n("x"), n("y")).zip(n("r")).map(|(c, r)| {
                let r = r as f64 * m.region[2] / m.frame[0] as f64;
                ("circle", Place::new_rect([c[0] - r, c[1] - r, 2.0 * r, 2.0 * r]))
            }),
            "arrow" | "line" => g(n("x1"), n("y1")).zip(g(n("x2"), n("y2"))).map(|(a, b)| {
                let mut p = Place::new_rect([a[0].min(b[0]), a[1].min(b[1]), (a[0] - b[0]).abs(), (a[1] - b[1]).abs()]);
                p.points = vec![a, b];
                p.anchor = a;
                (if d.shape == "arrow" { "arrow" } else { "line" }, p)
            }),
            "text" => g(n("x"), n("y")).map(|p| ("text", Place::new_at(p))),
            _ => None,
        };
        let Some((shape, place)) = place else { return };
        let mut spec = Spec::new(if shape == "text" { Shape::Text } else { Shape::Box });
        spec.text = d.params.get("text").and_then(Value::as_str).map(str::to_string);
        if self.check_secure(&spec, &place).is_err() {
            return;
        }
        let text = d
            .params
            .get("text")
            .and_then(Value::as_str)
            .map(|t| t.chars().take(120).collect::<String>());
        let uid = self.board.uid();
        self.tell(json!({
            "ev": "draw",
            "uid": uid,
            "shape": shape,
            "rect": place.rect,
            "points": place.points,
            "anchor": place.anchor,
            "placed": true,
            "on_element": false,
            "text": text,
            "color": d.color,
            "straight": true,
            "life": d.ttl_ms.map_or(INK_TTL, |ms| (ms as f64 / 1000.0).min(INK_MAX_TTL)),
            "draw_time": 0.2,
        }));
    }

    /// The frame a line was written for, else the newest one.
    fn mapping_for(&self, c: &WireCommand) -> Option<Mapping> {
        let seq = c.frame_seq.or(c.seq);
        self.frames
            .iter()
            .find(|(s, _)| Some(*s) == seq)
            .or(self.frames.back())
            .map(|(_, m)| *m)
    }

    /// `#N` of a draw or point line: its frame in global points, from the
    /// table the line names (frame pixels of the frame it was written for).
    fn element_rect(&self, c: &WireCommand, n: u32, mapping: Option<Mapping>) -> Result<[f64; 4], String> {
        let r = c.element.as_ref().ok_or("bad_command: element line without a table")?;
        if r.n != n {
            return Err("bad_command: element id differs from the table reference".into());
        }
        let (_, table) = self.tables.iter().find(|(t, _)| *t == r.table).ok_or("stale_target")?;
        let el = table.iter().find(|e| e.n == Some(n)).ok_or("stale_target")?;
        draw::rect_to_global(&mapping.ok_or("no_frame_mapping")?, [el.x, el.y, el.w, el.h])
    }

    /// The bound target's password fields, frames only (never a value), in
    /// global points. Full screen reads no app's tree (privacy.rs), so it
    /// has none to avoid.
    fn secure_fields(&mut self, m: &Mapping) -> Result<Vec<[f64; 4]>, String> {
        let Some(target) = self.binding() else {
            return Ok(Vec::new());
        };
        let tree = self.b.ax.tree(target, m.region, m.frame)?;
        let mut out = Vec::new();
        let mut stack: Vec<&AxNode> = tree.iter().collect();
        while let Some(n) = stack.pop() {
            if n.secure {
                // By hand, not to_global: a field may run off the frame.
                let (sx, sy) = (m.region[2] / m.frame[0] as f64, m.region[3] / m.frame[1] as f64);
                let [x, y, w, h] = n.rect.map(|v| v as f64);
                out.push([m.region[0] + x * sx, m.region[1] + y * sy, w * sx, h * sy]);
                continue; // nothing under a password field is read
            }
            stack.extend(n.children.iter());
        }
        Ok(out)
    }
}
