"""Fork (sway): a yes waits for a frame without the confirm pill, so the target
check does not refuse the click the user just approved (grim's frames show
the overlay)."""

import asyncio
from types import SimpleNamespace

import pytest

from freefall.commands import parse_line
from freefall.safety.gate import Verdict
from freefall.server.dispatch import PILL_GONE_S, WireGate


class Ring:
    def __init__(self):
        self.asked = []

    async def wait_for(self, predicate, timeout):
        self.asked.append((predicate, timeout))
        return None


def gate(platform, answer):
    async def label(_):
        pass

    async def request(*_a, **_k):
        return answer

    s = SimpleNamespace(platform=platform, label=label, request=request, cmd_id="c_1",
                        clock=SimpleNamespace(now=lambda: 10.0), ring=Ring())
    return SimpleNamespace(s=s, held=set()), s


@pytest.mark.parametrize("platform, answer, waits", [("linux", True, True), ("linux", False, False), ("macos", True, False)])
def test_a_yes_on_sway_waits_for_a_frame_without_the_pill(platform, answer, waits):
    g, s = gate(platform, answer)
    approved = asyncio.run(WireGate.ask(g, parse_line("click 100 200"), Verdict("confirm", "risk 1.00 >= 0.6")))
    assert approved is answer
    assert bool(s.ring.asked) is waits
    if waits:
        wants, timeout = s.ring.asked[0]
        assert timeout == 1.0
        assert not wants(SimpleNamespace(t=10.0)), "a frame from while it asked still shows the pill"
        assert wants(SimpleNamespace(t=10.0 + PILL_GONE_S + 0.01))
