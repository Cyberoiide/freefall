//! Fork (MYS-410): draw lines and `point` in a whole session against a
//! scripted brain in memory: the `draw` capability, what reaches the overlay
//! (`notify`), the client's limits and the user's Esc. Nothing is posted.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use freefall_client_core::fakes::{self, FakeHandles};
use freefall_client_core::privacy::{AxNode, CaptureScope, TargetBinding};
use freefall_client_core::protocol::*;
use freefall_client_core::safety::{UserEvent, UserEventKind};
use freefall_client_core::transport::{Incoming, MemTransport, Transport, mem_pair};
use freefall_client_core::{Client, ClientConfig};
use serde_json::{Value, json};

const APP: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};
const T: Duration = Duration::from_millis(200);

struct Brain(MemTransport);

impl Brain {
    fn say(&mut self, kind: &str, data: Value) {
        let env = json!({"type": kind, "id": "evt_b", "session": "s_1", "ts": 1.0, "data": data});
        self.0.send_text(env.to_string()).unwrap();
    }
    /// The next text event (frames skipped).
    fn expect(&mut self, kind: &str) -> Value {
        loop {
            match self.0.recv(T).unwrap().expect("client sent nothing") {
                Incoming::Text(t) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    assert_eq!(v["type"], kind, "{v}");
                    return v["data"].clone();
                }
                Incoming::Binary(_) => continue,
                Incoming::Closed => panic!("closed"),
            }
        }
    }
}

type Shown = Rc<RefCell<Vec<Value>>>;

fn session(mode: Mode, private: bool, draw: bool) -> (Client<MemTransport>, Brain, FakeHandles, Shown, Value) {
    let (client_end, brain_end) = mem_pair();
    let (backends, handles) = fakes::backends(private.then_some(APP));
    let mut cfg = ClientConfig::new("freefall-linux/0.3");
    cfg.mode = mode;
    cfg.draw = draw;
    if private {
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
    }
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    let shown: Shown = Rc::default();
    let sink = shown.clone();
    c.notify = Some(Box::new(move |v| {
        sink.borrow_mut().push(v);
        true
    }));
    c.start(Duration::from_secs(1)).unwrap();
    let create = brain.expect("session.create");
    assert!(c.capture_once().unwrap());
    brain.expect(ev::FRAME_META);
    if private {
        brain.expect(ev::AX_ELEMENTS);
    }
    (c, brain, handles, shown, create)
}

fn run(brain: &mut Brain, c: &mut Client<MemTransport>, mode: Mode, lines: &[&str]) -> Vec<Value> {
    let cmds: Vec<Value> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| json!({"cmd_id": format!("c{i}"), "line": l, "frame_seq": 1, "mode": mode.as_str()}))
        .collect();
    brain.say(ev::COMMANDS, json!({ "cmds": cmds }));
    c.pump(T).unwrap();
    brain.expect(ev::COMMAND_RESULTS)["results"].as_array().unwrap().clone()
}

fn draws(shown: &Shown) -> Vec<Value> {
    shown.borrow().iter().filter(|v| v["ev"] == "draw").cloned().collect()
}

#[test]
fn the_draw_capability_is_sent_only_when_the_client_draws() {
    let (.., create) = session(Mode::Guide, false, true);
    assert!(
        create["capabilities"].as_array().unwrap().contains(&json!("draw")),
        "{create}"
    );
    let (.., create) = session(Mode::Guide, false, false);
    assert!(
        !create["capabilities"].as_array().unwrap().contains(&json!("draw")),
        "{create}"
    );
}

#[test]
fn draw_lines_show_on_the_overlay_in_every_mode_and_post_nothing() {
    for mode in [Mode::Guide, Mode::DryRun, Mode::Drive] {
        let (mut c, mut brain, h, shown, _) = session(mode, false, true);
        let r = run(
            &mut brain,
            &mut c,
            mode,
            &[
                r#"box 10 20 30 40 "Save" @save"#,
                r##"answer "# Steps\n1. Open it""##,
                r#"point 100 200 "Here""#,
                "pen 5 5 10 0 0 10",
            ],
        );
        assert!(
            r.iter().all(|r| r["ok"] == true && r["observed"]["via"] == "overlay"),
            "{mode:?} {r:?}"
        );
        assert!(h.posted.borrow().is_empty(), "{mode:?}: a drawing never posts input");
        let d = draws(&shown);
        assert_eq!(d[0]["shape"], "box");
        assert_eq!(
            d[0]["rect"],
            json!([10.0, 20.0, 30.0, 40.0]),
            "fixture: one point a pixel"
        );
        assert_eq!(d[0]["text"], "Save");
        assert_eq!(
            (d[1]["shape"].as_str(), d[1]["placed"].as_bool()),
            (Some("answer"), Some(false))
        );
        assert_eq!(d[1]["text"], "# Steps\n1. Open it");
        assert!(d[1]["life"].as_f64().unwrap() >= 20.0, "an answer stays to be read");
        assert!(shown.borrow().iter().any(|v| v["ev"] == "point" && v["x"] == 100.5));
        assert_eq!(
            (d[2]["shape"].as_str(), d[2]["text"].as_str()),
            (Some("label"), Some("Here"))
        );
        assert_eq!(d[3]["points"].as_array().unwrap().len(), 3);
    }
}

#[test]
fn a_client_without_draw_keeps_the_old_answers() {
    let (mut c, mut brain, _h, shown, _) = session(Mode::Guide, false, false);
    let r = run(&mut brain, &mut c, Mode::Guide, &["circle 10 10 5", r#"point 1 2 "x""#]);
    assert_eq!(r[0]["ok"], false, "{r:?}");
    assert_eq!(r[1]["observed"]["via"], "noop");
    assert!(shown.borrow().is_empty());
}

#[test]
fn same_id_replaces_erase_removes_and_bad_lines_are_refused() {
    let (mut c, mut brain, _h, shown, _) = session(Mode::Guide, false, true);
    run(
        &mut brain,
        &mut c,
        Mode::Guide,
        &["box 10 10 20 20 @a", "box 50 50 20 20 @a"],
    );
    let first = draws(&shown)[0]["uid"].clone();
    assert!(
        shown
            .borrow()
            .iter()
            .any(|v| v["ev"] == "draw.erase" && v["uids"] == json!([first]))
    );
    shown.borrow_mut().clear();
    let r = run(
        &mut brain,
        &mut c,
        Mode::Guide,
        &["erase @a", "box 1 2 3", "line 0 0 5000 5"],
    );
    assert_eq!(r[0]["ok"], true);
    assert!(shown.borrow().iter().any(|v| v["ev"] == "draw.erase"));
    assert!(r[1]["error"].as_str().unwrap().starts_with("bad_command"), "{r:?}");
    assert_eq!(r[2]["ok"], false, "outside the frame");
}

#[test]
fn kept_drawings_have_a_limit() {
    let (mut c, mut brain, _h, _shown, _) = session(Mode::Guide, false, true);
    let lines: Vec<String> = (0..9).map(|i| format!("box {} 10 5 5 keep", 10 * i + 1)).collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let r = run(&mut brain, &mut c, Mode::Guide, &refs);
    assert!(r[..8].iter().all(|r| r["ok"] == true));
    assert!(r[8]["error"].as_str().unwrap().starts_with("draw_limit"), "{:?}", r[8]);
}

#[test]
fn never_over_a_password_field() {
    let (mut c, mut brain, h, _shown, _) = session(Mode::Guide, true, true);
    h.tree.borrow_mut().push(AxNode {
        role: "field".into(),
        secure: true,
        enabled: true,
        owner: Some(APP),
        rect: [100, 100, 200, 30],
        ..Default::default()
    });
    let r = run(
        &mut brain,
        &mut c,
        Mode::Guide,
        &[r#"label 150 110 "Type it here""#, "box 600 600 20 20"],
    );
    assert!(
        r[0]["error"].as_str().unwrap().starts_with("draw_secure_field"),
        "{r:?}"
    );
    assert_eq!(r[1]["ok"], true);
}

#[test]
fn one_esc_clears_the_drawings_and_tells_the_brain() {
    let (mut c, mut brain, _h, shown, _) = session(Mode::Guide, false, true);
    run(&mut brain, &mut c, Mode::Guide, &["box 10 10 20 20 @a keep"]);
    let esc = UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t: 1.0,
    };
    c.on_user_event(esc).unwrap();
    assert_eq!(shown.borrow().last().unwrap()["ev"], "draw.clear");
    assert_eq!(
        brain.expect(ev::DRAW_EVENT),
        json!({"kind": "cleared", "ids": ["a"], "by": "user"})
    );
    assert!(!c.stopped(), "one Esc only clears");
}

#[test]
fn esc_twice_still_stops_when_the_brain_is_gone() {
    let (mut c, mut brain, _h, _shown, _) = session(Mode::Guide, false, true);
    run(&mut brain, &mut c, Mode::Guide, &["box 10 10 20 20 keep"]);
    drop(brain);
    let esc = |t| UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    };
    let _ = c.on_user_event(esc(1.0));
    let _ = c.on_user_event(esc(1.1));
    assert!(c.stopped(), "the drawings' draw.event failing must not skip the stop");
}
