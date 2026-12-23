"""Fork (MYS-408): the sway overlay's companion follows `pointer` events."""

import importlib.machinery
import importlib.util
import pathlib

import pytest

pytest.importorskip("gi")

OVERLAY = pathlib.Path(__file__).parent.parent / "clients/linux/packaging/sway/freefall-overlay"


def load():
    try:
        loader = importlib.machinery.SourceFileLoader("freefall_overlay", str(OVERLAY))
        spec = importlib.util.spec_from_loader("freefall_overlay", loader)
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)
    except (ImportError, ValueError) as e:  # no GtkLayerShell typelib here
        pytest.skip(str(e))
    return mod


def settle(b, t, seconds=2.0):
    for _ in range(int(seconds * 60)):
        t += 1 / 60
        b.step(t)
    return t


def test_the_companion_springs_to_the_pointer_but_not_while_working():
    o = load()
    b = o.Buddy(None)
    b.w, b.h = 1920, 1200
    t = settle(b, b.last, 0.1)
    b.event({"ev": "pointer", "x": 500, "y": 400})
    t = settle(b, t)
    assert abs(b.tip[0] - (500 + o.REST[0])) < 1 and abs(b.tip[1] - (400 + o.REST[1])) < 1

    b.set_state("working")
    before = b.tip
    b.event({"ev": "pointer", "x": 900, "y": 100})
    t = settle(b, t, 0.5)
    assert b.tip == before, "no follow while the agent works"

    # Done, then idle after 4 s: back to the pointer, not to the dock.
    b.set_state("done")
    t = settle(b, t, 5.0)
    assert b.state == "idle"
    assert abs(b.tip[0] - (900 + o.REST[0])) < 1 and abs(b.tip[1] - (100 + o.REST[1])) < 1


def test_a_flight_keeps_where_the_pointer_really_is():
    # A drag: the flight goes to its start, the pointer ends elsewhere.
    o = load()
    b = o.Buddy(None)
    b.w, b.h = 1920, 1200
    t = settle(b, b.last, 0.1)
    b.event({"ev": "click", "x": 300, "y": 300})
    b.event({"ev": "pointer", "x": 800, "y": 700})
    t = settle(b, t, 3.0)
    assert b.flight is None and b.tip == (300.0, 300.0), "rests at the target while working"
    b.set_state("idle")
    settle(b, t)
    assert abs(b.tip[0] - (800 + o.REST[0])) < 1 and abs(b.tip[1] - (700 + o.REST[1])) < 1


def test_without_pointer_events_it_still_docks():
    o = load()
    b = o.Buddy(None)
    b.w, b.h = 1920, 1200
    t = settle(b, b.last, 0.1)
    b.set_state("done")
    settle(b, t, 5.0)
    assert b.pointer == b.dock()


def test_the_bubble_stays_on_screen_when_the_pointer_is_at_an_edge():
    # The pointer is an estimate from mouse motion; it can end at a corner.
    import cairo

    o = load()
    b = o.Buddy(None)
    b.w, b.h = 1920, 1200
    t = settle(b, b.last, 0.1)
    b.event({"ev": "pointer", "x": 1919, "y": 1199})
    t = settle(b, t)
    b.event({"ev": "say", "text": "I can't tell who 'her' is. Which chat should I use, and should I open WhatsApp first?"})
    t = settle(b, t, 0.5)
    cr = cairo.Context(cairo.ImageSurface(cairo.FORMAT_ARGB32, b.w, b.h))
    x0, y0, x1, y1 = b.draw_bubble(cr, t, *b.tip)
    assert x0 + 20 >= 0 and y0 + 12 >= 0 and x1 - 20 <= b.w and y1 - 24 <= b.h
