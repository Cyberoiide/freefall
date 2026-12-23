"""Early transcription (audio/early.py): transcribe in the pause before push
to talk is released, and use it only when nothing was said after the pause."""

import asyncio
import json
import math

import pytest

from freefall.audio.early import EarlyTranscriber, early_enabled
from freefall.audio.voice import VoicePipeline
from freefall.config import Config
from freefall.providers.fake import FakeProvider
from test_server import HEADER, ack, client, send, until

RATE = 24000


def voiced(ms, rate=RATE):
    # A square wave at about -18 dBFS: speech to any energy check.
    return b"\x00\x10\x00\xf0" * (rate * ms // 1000 // 2)


def quiet(ms, rate=RATE):
    return b"\x00\x00" * (rate * ms // 1000)


def tone(ms, dbfs, rate=RATE, hz=200):
    # A sine whose RMS is `dbfs` (200 Hz: whole periods in every 30 ms window).
    amp = 32768 * 10 ** (dbfs / 20) * math.sqrt(2)
    n = rate * ms // 1000
    return b"".join(
        int(amp * math.sin(2 * math.pi * hz * i / rate)).to_bytes(2, "little", signed=True) for i in range(n)
    )


class CountingSTT:
    name = "fake:counting"

    def __init__(self, text="search for jev", delay=0.0, fail=False):
        self.text, self.delay, self.fail = text, delay, fail
        self.calls: list[int] = []

    async def transcribe(self, pcm, rate):
        self.calls.append(len(pcm))
        await asyncio.sleep(self.delay)
        if self.fail:
            raise RuntimeError("STT HTTP 500")
        return self.text


def feed_all(early, *chunks):
    audio = bytearray()
    for c in chunks:
        # 20 ms pieces, the way a microphone delivers them.
        for i in range(0, len(c), RATE * 2 // 50):
            piece = c[i : i + RATE * 2 // 50]
            audio.extend(piece)
            early.feed(piece, audio)
    return bytes(audio)


def test_pause_then_release_uses_the_early_transcript():
    async def run():
        stt = CountingSTT()
        early = EarlyTranscriber(stt, RATE)
        speech = voiced(600)
        feed_all(early, speech, quiet(400))
        assert early.stats.started == 1
        assert await early.take() == "search for jev"
        # Transcribed once, as soon as the pause was long enough: the speech
        # and the 250 ms of quiet that showed the pause, not the rest.
        assert len(stt.calls) == 1
        assert len(speech) < stt.calls[0] < len(speech) + len(quiet(400))
        assert early.stats.used == 1

    asyncio.run(run())


def test_speaking_again_after_the_pause_discards_the_early_transcript():
    async def run():
        stt = CountingSTT()
        early = EarlyTranscriber(stt, RATE)
        feed_all(early, voiced(600), quiet(300), voiced(400))
        assert early.stats.started == 1 and early.stats.discarded == 1
        assert await early.take() is None

    asyncio.run(run())


def test_a_soft_last_word_over_a_fan_drops_the_early_transcript():
    """The reviewer's probe on #280: a fan at -48 dBFS, the request at -30, a
    pause, then its end said softly at -40. -40 is under the voice threshold
    the fan's floor sets (-36), but the full recording counts it as sound
    (above SILENCE_DBFS, -55), so the early transcript of everything before
    it must not be used."""

    async def run():
        stt = CountingSTT()
        early = EarlyTranscriber(stt, RATE)
        fan = lambda ms: tone(ms, -48, hz=120)  # noqa: E731
        audio = feed_all(early, fan(1000), tone(800, -30), fan(500), tone(600, -40), fan(400))
        assert len(audio) == 158_400
        assert early.stats.started >= 1 and early.stats.discarded >= 1
        assert await early.take() is None  # the caller transcribes all 158,400 bytes

    asyncio.run(run())


def test_the_fan_alone_after_the_pause_keeps_the_early_transcript():
    """The same room without the soft last word: the fan is quiet enough."""

    async def run():
        stt = CountingSTT()
        early = EarlyTranscriber(stt, RATE)
        fan = lambda ms: tone(ms, -48, hz=120)  # noqa: E731
        feed_all(early, fan(1000), tone(800, -30), fan(900))
        assert await early.take() == "search for jev"
        assert len(stt.calls) == 1

    asyncio.run(run())


def test_a_soft_last_word_in_a_quiet_room_drops_the_early_transcript():
    async def run():
        early = EarlyTranscriber(CountingSTT(), RATE)
        feed_all(early, quiet(300), tone(800, -30), quiet(400), tone(500, -50), quiet(300))
        assert await early.take() is None

    asyncio.run(run())


def test_a_second_pause_starts_a_new_early_run():
    async def run():
        stt = CountingSTT()
        early = EarlyTranscriber(stt, RATE)
        feed_all(early, voiced(500), quiet(300))
        await asyncio.sleep(0.01)  # the first run finishes
        feed_all(early, voiced(400), quiet(300))
        assert early.stats.started == 2
        assert await early.take() == "search for jev"

    asyncio.run(run())


def test_silence_alone_never_starts_a_transcription():
    async def run():
        stt = CountingSTT()
        early = EarlyTranscriber(stt, RATE)
        feed_all(early, quiet(2000))
        assert await early.take() is None
        assert stt.calls == []

    asyncio.run(run())


def test_a_failed_early_run_falls_back_to_the_full_transcription():
    async def run():
        early = EarlyTranscriber(CountingSTT(fail=True), RATE)
        feed_all(early, voiced(500), quiet(300))
        assert await early.take() is None

    asyncio.run(run())


def test_no_event_loop_means_no_early_run():
    early = EarlyTranscriber(CountingSTT(), RATE)
    feed_all(early, voiced(500), quiet(300))
    assert early.stats.started == 0


@pytest.mark.parametrize(
    "stt,mode,expected",
    [
        ("openai:gpt-4o-mini-transcribe", "auto", False),
        ("whisper-local", "auto", True),
        ("whisper:small", "auto", True),
        ("openai:gpt-4o-mini-transcribe", "on", True),
        ("whisper-local", "off", False),
    ],
)
def test_auto_is_on_only_when_speech_stays_on_this_computer(stt, mode, expected):
    assert early_enabled(Config(stt=stt, stt_early=mode)) is expected


def test_an_unknown_setting_is_an_error():
    with pytest.raises(ValueError):
        early_enabled(Config(stt_early="sometimes"))


def test_an_unknown_setting_is_a_config_error_naming_the_choices(monkeypatch):
    from freefall.config import ConfigError, load_config

    monkeypatch.setenv("FREEFALL_STT_EARLY", "sometimes")
    with pytest.raises(ConfigError, match="stt_early must be auto, on or off"):
        load_config(overrides={})
    monkeypatch.setenv("FREEFALL_STT_EARLY", " ON ")
    assert load_config(overrides={}).stt_early == "on"


def test_push_to_talk_is_transcribed_once_when_the_release_comes_after_a_pause(monkeypatch):
    stt = CountingSTT(delay=0.05)
    monkeypatch.setattr("freefall.server.session.make_stt", lambda *a, **kw: stt)

    async def run():
        async with client() as (ws, s):
            s.cfg.stt_early = "on"
            seq = 1
            for chunk in (voiced(600), quiet(400)):
                for i in range(0, len(chunk), 960):
                    await ws.send(HEADER.pack(2, 0, seq) + chunk[i : i + 960])
                    seq += 1
            await asyncio.sleep(0.1)  # the early run finishes before the keys are released
            await send(ws, "input.audio.end")
            await until(ws, "task.updated", title="search for jev")

    asyncio.run(run())
    assert len(stt.calls) == 1, stt.calls


def test_push_to_talk_that_continues_after_a_pause_is_transcribed_in_full(monkeypatch):
    stt = CountingSTT()
    monkeypatch.setattr("freefall.server.session.make_stt", lambda *a, **kw: stt)

    async def run():
        async with client() as (ws, s):
            s.cfg.stt_early = "on"
            seq = 1
            total = 0
            for chunk in (voiced(500), quiet(300), voiced(400)):
                total += len(chunk)
                for i in range(0, len(chunk), 960):
                    await ws.send(HEADER.pack(2, 0, seq) + chunk[i : i + 960])
                    seq += 1
            await send(ws, "input.audio.end")
            await until(ws, "task.updated", title="search for jev")
            return total

    total = asyncio.run(run())
    # The early run, then the whole recording.
    assert len(stt.calls) == 2 and stt.calls[-1] == total, stt.calls


def test_early_transcription_is_off_for_cloud_speech_by_default(monkeypatch):
    stt = CountingSTT()
    monkeypatch.setattr("freefall.server.session.make_stt", lambda *a, **kw: stt)

    async def run():
        async with client() as (ws, s):
            assert s.cfg.stt_early == "auto"  # stt is fake:search, not local
            seq = 1
            for chunk in (voiced(500), quiet(400)):
                for i in range(0, len(chunk), 960):
                    await ws.send(HEADER.pack(2, 0, seq) + chunk[i : i + 960])
                    seq += 1
            await send(ws, "input.audio.end")
            await until(ws, "task.updated", title="search for jev")

    asyncio.run(run())
    assert len(stt.calls) == 1 and stt.calls[0] == len(voiced(500)) + len(quiet(400))


def test_voice_pipeline_transcribes_the_final_during_the_hangover():
    async def run():
        stt = CountingSTT(delay=0.0)
        finals = []
        pipe = VoicePipeline(stt, None, partial_every_s=60, on_final=finals.append, early=True)

        async def chunks():
            for c in (quiet(200, 16000), voiced(700, 16000), quiet(900, 16000)):
                for i in range(0, len(c), 640):
                    yield c[i : i + 640], 16000
                    await asyncio.sleep(0)

        await pipe.run(chunks())
        return stt, finals

    stt, finals = asyncio.run(run())
    assert finals == ["search for jev"]
    # One run, started in the pause before the VAD's 500 ms hangover closed
    # the utterance; the final did not transcribe again.
    assert len(stt.calls) == 1, stt.calls


def test_nothing_is_shown_or_run_before_push_to_talk_is_released(monkeypatch):
    """The early transcript is ready while the talk keys are still held. It
    may be planned (plan_early), but no task, command, label or confirmation
    reaches the client until input.audio.end."""
    stt = CountingSTT(text="click the send button")
    monkeypatch.setattr("freefall.server.session.make_stt", lambda *a, **kw: stt)

    async def run():
        async with client() as (ws, s):
            s.cfg.stt_early, s.cfg.plan_early = "on", True
            seq = 1
            for chunk in (voiced(600), quiet(400)):
                for i in range(0, len(chunk), 960):
                    await ws.send(HEADER.pack(2, 0, seq) + chunk[i : i + 960])
                    seq += 1
            await asyncio.sleep(0.2)  # the early transcript is long done
            seen = []
            while True:
                try:
                    seen.append(json.loads(await asyncio.wait_for(ws.recv(), 0.2))["type"])
                except TimeoutError:
                    break
            acting = {"task.updated", "computer.commands", "confirm.request", "computer.label.updated"}
            assert not acting & set(seen), seen
            assert len(stt.calls) == 1 and s.early is not None and s.early._task.done()
            assert s.spec is not None and s.transcription is None
            # MCP clients do not see it either.
            assert await s.call("tasks") == []
            with pytest.raises(ValueError, match="unknown task"):
                await s.call("task_status", id=s.held_task)
            # Released: now, and only now, the request shows.
            await send(ws, "input.audio.end")
            await until(ws, "task.updated", title="click the send button")
            assert len(stt.calls) == 1

    asyncio.run(run())


def fake_planner(monkeypatch, script='click 10 10\ndone "ok"\n'):
    planner = FakeProvider(script=script)
    monkeypatch.setattr("freefall.server.session.get_provider", lambda *a, **kw: planner)
    return planner


async def talk(ws, *chunks, seq=1):
    for chunk in chunks:
        for i in range(0, len(chunk), 960):
            await ws.send(HEADER.pack(2, 0, seq) + chunk[i : i + 960])
            seq += 1
            await asyncio.sleep(0)
    return seq


def test_the_early_plan_runs_once_the_release_confirms_it(monkeypatch):
    stt = CountingSTT(text="click the send button")
    monkeypatch.setattr("freefall.server.session.make_stt", lambda *a, **kw: stt)
    planner = fake_planner(monkeypatch)

    async def run():
        async with client() as (ws, s):
            s.cfg.stt_early, s.cfg.plan_early = "on", True
            await talk(ws, voiced(600), quiet(400))
            await asyncio.sleep(0.2)
            assert len(planner.calls) == 1  # planned in the pause
            job = s.job
            await send(ws, "input.audio.end")
            await until(ws, "task.updated", title="click the send button")
            c = (await until(ws, "computer.commands"))["cmds"][0]
            assert c["line"] == "click 10 10"
            await ack(ws, c)
            await ack(ws, (await until(ws, "computer.commands"))["cmds"][0])  # done "ok"
            await until(ws, "task.updated", state="done")
            assert s.job is job and len(planner.calls) == 1 and len(stt.calls) == 1
            assert [t.title for t in s.tasks.list()] == ["click the send button"]

    asyncio.run(run())


def test_talking_again_drops_the_early_plan(monkeypatch):
    stt = CountingSTT(text="click the send button")
    monkeypatch.setattr("freefall.server.session.make_stt", lambda *a, **kw: stt)
    planner = fake_planner(monkeypatch)

    async def run():
        async with client() as (ws, s):
            s.cfg.stt_early, s.cfg.plan_early = "on", True
            seq = await talk(ws, voiced(500), quiet(400))
            await asyncio.sleep(0.2)
            first = s.spec
            assert first is not None and len(planner.calls) == 1
            await talk(ws, voiced(400), seq=seq)  # "... and then send it"
            assert s.spec is not first
            await asyncio.wait_for(asyncio.gather(first.job, return_exceptions=True), 3)
            assert not s.tasks.list() and s.current is None
            stt.text = "click the send button and close it"
            await send(ws, "input.audio.end")
            await until(ws, "task.updated", title="click the send button and close it")
            assert [t.title for t in s.tasks.list()] == ["click the send button and close it"]

    asyncio.run(run())


def test_a_stop_while_the_early_plan_waits_leaves_no_task(monkeypatch):
    stt = CountingSTT(text="delete everything")
    monkeypatch.setattr("freefall.server.session.make_stt", lambda *a, **kw: stt)
    fake_planner(monkeypatch, script="press cmd+delete\n")

    async def run():
        async with client() as (ws, s):
            s.cfg.stt_early, s.cfg.plan_early = "on", True
            await talk(ws, voiced(600), quiet(400))
            await asyncio.sleep(0.2)
            assert s.spec is not None
            await s.stop(notify=False)
            assert s.spec is None and s.current is None and not s.tasks.list()
            await send(ws, "input.audio.end")
            assert (await until(ws, "error"))["code"] == "audio_empty"

    asyncio.run(run())


def test_a_typed_request_while_the_early_plan_waits_replaces_it_quietly(monkeypatch):
    stt = CountingSTT(text="click the send button")
    monkeypatch.setattr("freefall.server.session.make_stt", lambda *a, **kw: stt)
    fake_planner(monkeypatch)

    async def run():
        async with client() as (ws, s):
            s.cfg.stt_early, s.cfg.plan_early = "on", True
            await talk(ws, voiced(600), quiet(400))
            await asyncio.sleep(0.2)
            assert s.spec is not None
            await send(ws, "input.text.append", text="click the cancel button")
            seen = []
            async with asyncio.timeout(3):
                while not seen or seen[-1][0] != "task.updated":
                    event = json.loads(await ws.recv())
                    seen.append((event["type"], event["data"]))
            assert seen[-1][1]["title"] == "click the cancel button"
            assert ("computer.label.updated", {"label": "Paused"}) not in seen, seen
            assert [t.title for t in s.tasks.list()] == ["click the cancel button"]

    asyncio.run(run())


@pytest.mark.parametrize("said", ["stop", "scroll down"])
def test_stop_words_and_instant_commands_are_not_planned_early(monkeypatch, said):
    stt = CountingSTT(text=said)
    monkeypatch.setattr("freefall.server.session.make_stt", lambda *a, **kw: stt)
    planner = fake_planner(monkeypatch)

    async def run():
        async with client() as (ws, s):
            s.cfg.stt_early, s.cfg.plan_early = "on", True
            await talk(ws, voiced(600), quiet(400))
            await asyncio.sleep(0.2)
            assert s.spec is None and s.job is None and not planner.calls

    asyncio.run(run())


def test_a_stop_right_after_the_release_also_stops_the_early_run(monkeypatch):
    stt = CountingSTT(text="click the send button")
    monkeypatch.setattr("freefall.server.session.make_stt", lambda *a, **kw: stt)
    fake_planner(monkeypatch)

    async def run():
        async with client() as (ws, s):
            s.cfg.stt_early, s.cfg.plan_early = "on", True
            await talk(ws, voiced(600), quiet(400))
            await asyncio.sleep(0.2)
            spec, showing, publish = s.spec, asyncio.Event(), s.publish_tasks

            async def slow_publish(*a, **kw):
                showing.set()
                await asyncio.sleep(0.3)
                return await publish(*a, **kw)

            s.publish_tasks = slow_publish
            spec.release.set()  # confirmed ...
            await asyncio.wait_for(showing.wait(), 2)
            spec.job.cancel()  # ... and stopped while the task is being shown
            await asyncio.gather(spec.job, return_exceptions=True)
            runs = [t for t in asyncio.all_tasks() if t.get_coro().__qualname__.endswith("Brain.run")]
            assert not runs, runs

    asyncio.run(run())


def test_lines_planned_early_are_checked_against_the_focus_at_the_release(monkeypatch):
    """The planner writes `press space` while a text field has focus; focus
    moves to a Delete button before the talk ends. The gate must judge the
    line on the Delete button (it asks), not on the old field (it allows)."""
    stt = CountingSTT(text="submit the search field")
    monkeypatch.setattr("freefall.server.session.make_stt", lambda *a, **kw: stt)
    planner = fake_planner(monkeypatch, script='press space\ndone "ok"\n')

    async def run():
        async with client() as (ws, s):
            s.cfg.stt_early, s.cfg.plan_early = "on", True
            await send(ws, "client.state", ax_focus=dict(role="AXTextField", title="Search"))
            await talk(ws, voiced(600), quiet(400))
            await asyncio.sleep(0.2)
            assert s.spec is not None and len(planner.calls) == 1  # written before the release
            await send(ws, "client.state", ax_focus=dict(role="AXButton", title="Delete"))
            await send(ws, "input.audio.end")
            finished = await until(ws, "computer.safety.finished")
            assert finished["outcome"] == "confirm" and "Delete" in finished["reason"], finished

    asyncio.run(run())


def test_an_early_plan_dropped_before_its_first_step_leaves_no_task(monkeypatch):
    """cancel_spec can cancel the job in the same loop turn start() made it:
    plan() then never runs, and its task must still vanish (it used to stay,
    active and hidden, and showed later as a stopped task with the words)."""
    fake_planner(monkeypatch)

    async def run():
        async with client() as (ws, s):
            await s.start("click the send button", user=True, release=asyncio.Event())
            s.job.cancel()
            await asyncio.gather(s.job, return_exceptions=True)
            await asyncio.sleep(0)  # the job's done callbacks
            assert s.current is None and s.held_task is None and not s.tasks.list()
            await s.stop()
            assert not s.tasks.list() and not s.stopped

    asyncio.run(run())


def test_an_early_plan_held_too_long_is_planned_again(monkeypatch):
    stt = CountingSTT(text="click the send button")
    monkeypatch.setattr("freefall.server.session.make_stt", lambda *a, **kw: stt)
    monkeypatch.setattr("freefall.server.session.SPEC_MAX_AGE_S", 0.0)
    planner = fake_planner(monkeypatch)

    async def run():
        async with client() as (ws, s):
            s.cfg.stt_early, s.cfg.plan_early = "on", True
            await talk(ws, voiced(600), quiet(400))
            await asyncio.sleep(0.2)
            assert s.spec is not None and len(planner.calls) == 1
            await send(ws, "input.audio.end")
            await until(ws, "task.updated", title="click the send button")
            assert len(planner.calls) == 2  # the screen may have changed: planned on a fresh look
            assert [t.title for t in s.tasks.list()] == ["click the send button"]

    asyncio.run(run())


def test_plan_early_is_off_by_default_and_a_cloned_repo_cannot_turn_it_on():
    from freefall.config import CWD_CONFIG_UNTRUSTED

    assert Config().plan_early is False and "plan_early" in CWD_CONFIG_UNTRUSTED


def test_plan_early_off_only_transcribes(monkeypatch):
    stt = CountingSTT(text="click the send button")
    monkeypatch.setattr("freefall.server.session.make_stt", lambda *a, **kw: stt)
    planner = fake_planner(monkeypatch)

    async def run():
        async with client() as (ws, s):
            s.cfg.stt_early, s.cfg.plan_early = "on", False
            await talk(ws, voiced(600), quiet(400))
            await asyncio.sleep(0.2)
            assert s.spec is None and not planner.calls and len(stt.calls) == 1

    asyncio.run(run())


def test_a_dropped_recording_never_uses_its_early_transcript(monkeypatch):
    stt = CountingSTT(text="delete everything")
    monkeypatch.setattr("freefall.server.session.make_stt", lambda *a, **kw: stt)

    async def run():
        async with client() as (ws, s):
            s.cfg.stt_early = "on"
            seq = 1
            for chunk in (voiced(600), quiet(400)):
                for i in range(0, len(chunk), 960):
                    await ws.send(HEADER.pack(2, 0, seq) + chunk[i : i + 960])
                    seq += 1
            await asyncio.sleep(0.1)
            await s.stop()  # Esc while the keys are held: the recording is dropped
            assert s.early is None and not s.audio
            await send(ws, "input.audio.end")
            assert (await until(ws, "error"))["code"] == "audio_empty"
            assert not s.tasks.list()

    asyncio.run(run())
