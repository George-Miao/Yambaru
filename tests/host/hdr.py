"""Compare saved yam snapshots with independent link readings. No live I/O."""

import argparse
from dataclasses import dataclass
import json
import os
from pathlib import Path
import stat
import sys
import tomllib


PHASES = ("editor", "mixed", "restored")
NITS = (0, 100, 203, 250, 300, 400, 600, 1000)
PQ10 = (0, 520, 594, 616, 636, 668, 712, 769)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def read(path, parse):
    # A yam reply fits in a 1 MiB IPC frame. Do not wait on a pipe or
    # follow a substituted input outside the recorded evidence directory.
    limit = 1 << 20

    def open_input(name, flags):
        return os.open(name, flags | os.O_NONBLOCK | os.O_NOFOLLOW)

    with open(path, "rb", opener=open_input) as stream:
        require(stat.S_ISREG(os.fstat(stream.fileno()).st_mode), f"{path.name}: expected a regular file")
        data = stream.read(limit + 1)
    require(len(data) <= limit, f"{path.name}: file exceeds 1 MiB")
    try:
        return parse(data.decode("utf-8"))
    except RecursionError:
        raise ValueError(f"{path.name}: excessive nesting") from None


def snapshot_fields(pairs):
    fields = dict(pairs)
    require(len(fields) == len(pairs), "duplicate JSON field")
    return fields


def integer(value):
    return type(value) is int and value >= 0


def codes(rows, count, low, high):
    return (isinstance(rows, list) and len(rows) == count
            and all(isinstance(row, list) and len(row) == 3
                    and all(integer(c) and low <= c <= high for c in row) for row in rows))


def pq_target(index, peak):
    # ST 2084 neutral anchor after the fixed shoulder above 90% of peak.
    nits = NITS[index]
    if nits * 10 <= peak * 9:
        return PQ10[index]
    room = peak / 10
    mapped = peak - room / (1 + (nits - 9 * room) / room)
    y = (mapped / 10000) ** (2610 / 16384)
    return 1023 * ((3424 + 2413 * 32 * y) / (4096 + 2392 * 32 * y)) ** (2523 / 32)


def measured(role, link, peak):
    """Use the analyzer's native integer RGB codes, not the framebuffer depth."""
    hdr = role == "hdr"
    expected = ("bt2020-rgb", "st2084", "type1") if hdr else ("default", "sdr", "none")
    require(link["encoding"] == "rgb" and
            (link["colorimetry"], link["eotf"], link["metadata"]) == expected,
            f"{role}: incorrect link encoding, colorimetry, EOTF or static metadata")
    depth = link["bpc"]
    require(integer(depth) and depth in (6, 8, 10, 12, 16) and (not hdr or depth >= 10),
            f"{role}: invalid measured RGB depth")
    require(link["range"] in ("full", "limited"), f"{role}: unknown RGB range")
    low, high = (0, (1 << depth) - 1)
    if link["range"] == "limited":
        require(depth >= 8, "limited RGB needs at least 8 bits per component")
        low, high = 16 << (depth - 8), 235 << (depth - 8)
    white, ramp = link["white"], link["ramp"]
    require(codes(white, len(PHASES), low, high) and codes(ramp, len(NITS), low, high),
            f"{role}: need three white and eight ramp RGB triplets in the reported range")
    require(all(max(channel) - min(channel) <= 1 for channel in zip(*white)),
            f"{role}: editor white changed by more than one link code")

    # Check the absolute anchors in framebuffer units. Allow quantization
    # at both the compositor and the transmitter. Stability above is stricter.
    maximum = 1023 if hdr else 255
    scale = maximum / (high - low)
    tolerance = max(2, 1 + scale)

    def near(sample, target):
        return all(abs((c - low) * scale - target) <= tolerance for c in sample)

    require(all(near(sample, 594 if hdr else 255) for sample in white),
            f"{role}: editor is not 203-nit reference white")
    if hdr:
        require(sum(203 < nits < peak for nits in NITS) >= 2,
                "hdr: need two distinct highlight patches below peak")
    for i, (nits, rgb) in enumerate(zip(NITS, ramp)):
        # A display-mapped SDR ramp can merge the brightest steps.
        target = pq_target(i, peak) if hdr else (0, 187, 255)[min(i, 2)]
        require(near(rgb, target), f"{role}: {nits}-nit patch outside the reference range")
        if hdr and i and nits < peak:
            require(all(a < b for a, b in zip(ramp[i - 1], rgb)),
                    f"hdr: no separation at the {nits}-nit patch")


@dataclass(frozen=True)
class Route:
    epoch: int
    driver: str
    card: tuple[int, int]
    generation: int
    peak: int | None


def output(epoch, head, role, link):
    driver, card = head["driver"], head["drm_primary"]
    require(isinstance(driver, str) and driver and driver not in ("vkms", "virtio_gpu")
            and head["backend"] == "vulkan", f"{role}: expected a physical Vulkan output")
    require(isinstance(card, list) and len(card) == 2 and all(map(integer, card)),
            f"{role}: missing DRM primary identity")
    generation, frame = head["generation"], head["presented_frame"]
    require(integer(generation) and integer(frame), f"{role}: missing generation or confirmed flip")
    timing = [head["width"], head["height"], head["refresh_mhz"]]
    require(all(map(integer, timing)) and timing[0] >= 640 and timing[1] >= 480 and timing[2] > 0
            and timing == link["timing"] and all(map(integer, link["timing"]))
            and head.get("timing_fallback") is None,
            f"{role}: measured and active timing must match without fallback")
    require(type(head["scale"]) in (int, float) and head["scale"] == 1 and head["rotation"] == 0
            and integer(head["rotation"]) and head["temperature_kelvin"] == 6500
            and head["icc_configured"] is False
            and head["direct_scanout"]["active"] is False
            and head["vrr"]["active"] is False and head["vrr"]["pending"] is False,
            f"{role}: need an unrotated, neutral, scale-1, fixed-refresh composition")
    signal = head["signal"]
    encoding, fourcc = ("pq", "XR30") if role == "hdr" else ("sdr", "XR24")
    require(signal["requested"] == role and signal["settled"] is True
            and signal["target"] == signal["presented"] == encoding and signal["format"] == fourcc
            and signal["sdr_white_nits"] == 203 and signal["fallback_reason"] is None
            and signal["errno"] is None, f"{role}: need settled {encoding}/{fourcc} without fallback")
    require(signal["link_bpc"] in (None, link["bpc"]), f"{role}: conflicting link measurements")
    peak = signal["peak_nits"]
    require((integer(peak) and 0 < peak <= 10000) if role == "hdr" else peak is None,
            f"{role}: unexpected output peak")
    return Route(epoch, driver, tuple(card), generation, peak), frame


def snapshot(path, links):
    try:
        report = read(path, lambda text: json.loads(text, object_pairs_hook=snapshot_fields))
        require(isinstance(report, dict), "expected a snapshot object")
        epoch, state = report["epoch"], report["native"]
        require(report["type"] == "snapshot" and integer(epoch) and state["active"] is True
                and state.get("lock") is None, "not an active, unlocked native snapshot")
        heads = {h["connector"]: h for h in state["outputs"]}
        require(all(isinstance(name, str) and name for name in heads)
                and len(heads) == len(state["outputs"]) == len(links)
                and set(heads) == {link["connector"] for link in links.values()},
                "wrong, missing or duplicate connector")
        result = {role: output(epoch, heads[link["connector"]], role, link)
                  for role, link in links.items()}
        require(len({route.generation for route, _ in result.values()}) == len(result),
                "duplicate output generation")
        require(len({(route.driver, route.card) for route, _ in result.values()}) == 1,
                "expected both outputs on the same display controller")
        return result
    except (KeyError, TypeError, ValueError) as error:
        raise ValueError(f"{path.name}: {error}") from error


def check(directory):
    links = read(directory / "readings.toml", tomllib.loads)
    require(set(links) in ({"hdr"}, {"hdr", "sdr"}), "expected [hdr] and optional [sdr] readings")
    previous = None
    for phase in PHASES:
        before = snapshot(directory / f"{phase}-before.json", links)
        after = snapshot(directory / f"{phase}-after.json", links)
        require(before == after, f"{phase}: route or presented frame changed during measurement")
        for role, (route, frame) in before.items():
            if previous is None:
                measured(role, links[role], route.peak)
            else:
                old, prior = previous[role]
                require(route == old, f"{phase}: {role} route, session or peak changed")
                require(frame > prior, f"{phase}: {role} has no fresh presentation")
        previous = after
    return len(links)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="readings.toml and six bracketing yam snapshots")
    args = parser.parse_args()
    try:
        count = check(args.directory)
    except (OSError, KeyError, TypeError, ValueError) as error:
        print(f"Inconsistent or incomplete readings: {error}", file=sys.stderr)
        return 1
    scope = "one HDR display" if count == 1 else "HDR and SDR displays"
    print(f"Consistent supplied readings for {scope} across three phases. Check the original trace separately.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
