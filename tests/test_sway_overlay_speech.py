"""Fork (MYS-409): the sway overlay's say bubble keeps step with the voice."""

import pytest
from test_sway_overlay_pointer import load


def test_the_bubble_types_with_the_voice_and_finishes_when_it_ends():
    o = load()
    b = o.Buddy(None)
    b.event({"ev": "say-end"})  # no bubble: nothing to finish
    b.event({"ev": "say", "text": "x" * 300, "ms": 21000})
    assert o.typing(b.bubble) == 21
    b.bubble["start"] -= 2  # the voice was cut after 2 s
    b.event({"ev": "say-end"})
    assert o.typing(b.bubble) == pytest.approx(2, abs=0.5)

    # Without --speak (no ms) it types as before.
    b.event({"ev": "say", "text": "hi"})
    assert o.typing(b.bubble) == pytest.approx(0.044)
