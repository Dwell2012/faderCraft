"""Generate the OPUS-QUAD starter map from AlphaTheta's MIDI Message List E1."""

import json
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
PORT = "OPUS-QUAD"
rows = []


def add(name, source, binding):
    rows.append(dict(id=name, port=PORT, source=source, modifiers=[], binding=binding))


def note(name, channel, number, target, action, release=None):
    binding = {"type": "script", "program": f'do_action("{target}", "{action}")'}
    if release:
        binding["release"] = f'do_action("{target}", "{release}")'
    add(name, dict(kind="note", channel=channel, number=number), binding)


def param(name, channel, number, target, parameter):
    add(name, dict(kind="cc", channel=channel, number=number),
        dict(type="script", program=f'set_param("{target}", "{parameter}", $value)'))


def led(name, channel, number, state, deck):
    add(name, dict(kind="note", channel=channel, number=number),
        dict(type="led", feedback=dict(state=state, deck=deck)))


for index, letter in enumerate("abcd"):
    deck = f"deck_{letter}"
    prefix = f"{deck}-"
    for suffix, number, action, release in [
        ("play", 0, "toggle_play", None),
        ("cue", 1, "cue_press", "cue_release"),
        ("key-sync", 2, "key_sync", None),
        ("quantize", 9, "toggle_quantize", None),
        ("tempo-range", 16, "cycle_tempo_range", None),
        ("key-lock", 17, "toggle_key_lock", None),
        ("vinyl", 18, "toggle_vinyl", None),
        ("sync-master", 30, "set_sync_master", None),
        ("sync", 31, "sync", None),
        ("loop-in", 6, "loop_in", None),
        ("loop-out", 7, "loop_out", None),
        ("loop-four-beat", 67, "loop_four_beat", None),
        ("loop-reloop", 68, "loop_reloop", None),
        ("load", 81, "load_selected", None),
    ]:
        note(prefix + suffix, index, number, deck, action, release)
    add(prefix + "tempo", dict(kind="cc14", channel=index, msb=0, lsb=32),
        dict(type="script", program=f'set_param("{deck}", "tempo", $value)'))
    for cue_index, (number, shifted) in enumerate(zip(
        (8, 11, 13, 15, 21, 23, 25, 27),
        (10, 12, 14, 20, 22, 24, 26, 28),
    ), 1):
        note(prefix + f"hot-cue-{cue_index}", index, number, deck,
             f"hot_cue_{cue_index}", "release_hot_cue")
        note(prefix + f"hot-cue-{cue_index}-delete", index, shifted, deck,
             f"delete_hot_cue_{cue_index}")
    for suffix, number, state in [
        ("play", 0, "playing"), ("key-lock", 17, "key_lock"),
        ("quantize", 9, "quantize"),
    ]:
        led(prefix + suffix + "-led", index, number, state, index)
    add(prefix + "jog", dict(kind="cc", channel=index, number=34),
        dict(type="jog", config=dict(
            deck=index,
            touch=dict(kind="note", channel=index, number=32),
            alternate_motion=[dict(kind="cc", channel=index, number=33)],
            scratch_toggle=None,
            scratch_led=None,
            encoding="offset64",
            seconds_per_tick=0.0002903225806451613,
            bend_seconds_per_tick=0.00025,
            scratch_enabled=True,
            mode_controlled=True,
        )))


for index, letter in enumerate("abcd"):
    deck = f"deck_{letter}"
    for suffix, numbers, parameter in [
        ("volume", (17, 18, 19, 20), "volume"),
        ("trim", (1, 6, 12, 80), "trim"),
        ("eq-high", (2, 7, 14, 81), "eq_high"),
        ("eq-mid", (3, 8, 15, 92), "eq_mid"),
        ("eq-low", (4, 9, 21, 82), "eq_low"),
        ("colour-fx", (5, 10, 22, 83), "cfx"),
    ]:
        param(f"{deck}-{suffix}", 4, numbers[index], deck, parameter)
    note(f"{deck}-headphone-cue", 4, 70 + index, deck, "toggle_headphone_cue")

for suffix, number, parameter in [
    ("crossfader", 11, "crossfader"),
    ("master", 24, "master_gain"),
    ("booth", 25, "booth_gain"),
    ("headphone-gain", 26, "headphone_gain"),
    ("headphone-mix", 27, "headphone_mix"),
    ("beat-fx-depth", 91, "beat_fx_depth"),
]:
    param("mixer-" + suffix, 4, number, "mixer", parameter)

for suffix, number, action in [
    ("delay", 42, "beat_fx_select_delay"),
    ("echo", 55, "beat_fx_select_echo"),
    ("spiral", 43, "beat_fx_select_spiral"),
    ("reverb", 54, "beat_fx_select_reverb"),
    ("trans", 53, "beat_fx_select_cut"),
    ("filter", 59, "beat_fx_select_filter"),
    ("flanger", 50, "beat_fx_select_flanger"),
    ("phaser", 57, "beat_fx_select_phaser"),
    ("pitch", 63, "beat_fx_select_pitch_shift"),
    ("roll", 46, "beat_fx_select_beat_repeat"),
    ("helix", 62, "beat_fx_select_beat_repeat"),
    ("beat-down", 76, "beat_fx_step_down"),
    ("beat-up", 77, "beat_fx_step_up"),
    ("on-off", 114, "beat_fx_toggle"),
]:
    add("beat-fx-" + suffix, dict(kind="cc", channel=4, number=number),
        dict(type="script", program=f'do_action("mixer", "{action}")'))

add("browser-scroll", dict(kind="cc", channel=0, number=79),
    dict(type="browse", encoding="twos_complement"))
for suffix, number, action in [
    ("press", 51, "browse_open"),
    ("up", 49, "browse_previous"),
    ("down", 52, "browse_next"),
    ("left", 55, "browse_folders"),
    ("right", 57, "browse_tracks"),
    ("back", 50, "browse_close"),
    ("tag-track", 48, "browse_tag_track"),
]:
    note("browser-" + suffix, 0, number, "browser", action)

profile = dict(version=1, name="AlphaTheta OPUS-QUAD (starter)", mappings=rows)
path = ROOT / "profiles" / "alphatheta-opus-quad.json"
path.write_text(json.dumps(profile, indent=2) + "\n", encoding="utf-8")
print(f"{path}: {len(rows)} mappings")
