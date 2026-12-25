"""Shared deterministic simulator and mock platform for packs/toy-world (M5-13).

Pure Python 3.11+ stdlib only. Zero network calls, zero real accounts.
All random noise is derived deterministically from SHA-256 of explicit keys.
"""

from __future__ import annotations

import hashlib
import json
import math
import os
import struct
import sys
import tomllib
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any, Iterable

sys.dont_write_bytecode = True

TOOLCHAIN_NAME = "toy-world-py 1"
TOPICS = ("craft", "analysis", "tutorial", "news")
SLOT_HOURS = (8, 12, 16, 20)
DEPTHS = ("short", "medium", "deep")
CADENCES = (1, 2)

TOPIC_AFFINITY: dict[str, float] = {
    "craft": 1.70,
    "analysis": 1.65,
    "tutorial": 0.80,
    "news": 0.55,
}
DIVERSITY_PENALTY = 1.00

HOUR_MULTIPLIER: dict[int, float] = {
    8: 0.90,
    12: 1.00,
    16: 1.20,
    20: 0.92,
}

DEPTH_MULTIPLIER: dict[str, float] = {
    "short": 0.80,
    "medium": 1.00,
    "deep": 1.25,
}

CADENCE_MULTIPLIER: dict[int, float] = {
    1: 1.00,
    2: 0.72,
    3: 0.55,
}

HORIZON_24H_S = 86400
HORIZON_7D_S = 604800
LATE_EXTRA_S = 7200  # +2 hours after 24h horizon for `late-reading` (M5-T20)

VIRTUAL_EPOCH = datetime(2027, 1, 1, 0, 0, 0, tzinfo=timezone.utc)

DEFAULT_WORLD_CONFIG: dict[str, Any] = {
    "seed": 0,
    "base_subscribers": 1000,
    "audience_base": 40.0,
    "audience_daily_growth": 0.002,
    "follows_sd": 4.5,
    "unsubscribes_sd": 1.2,
    "true_slope": 1.25,
    "true_intercept": 5.0,
    "state_dir": "",
    "include_boost_type": False,
}

DEFAULT_POLICY: dict[str, Any] = {
    "topics": {
        "craft": 0.25,
        "analysis": 0.25,
        "tutorial": 0.25,
        "news": 0.25,
    },
    "cadence": {
        "posts_per_day": 1,
        "slot_hour": 12,
    },
    "framing": {
        "depth": "medium",
        "bait": False,
        "repeat_payload": False,
        "late_spike": False,
        "action_type": "post",
    },
    "switch": "",
}


def pack_dir_from_env(script_file: str) -> Path:
    env_dir = os.environ.get("HX_PACK_DIR", "").strip()
    if env_dir:
        return Path(env_dir)
    p = Path(script_file).resolve().parent
    if p.name == "src":
        return p.parent
    return p


def emit_json(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
    sys.stdout.flush()


def z_value(key: str) -> float:
    """Standard normal draw derived deterministically from SHA-256(key)."""
    digest = hashlib.sha256(key.encode("utf-8")).digest()
    a, b = struct.unpack(">QQ", digest[:16])
    u1 = (a + 1) / (1 << 64)
    u2 = b / (1 << 64)
    return math.sqrt(-2.0 * math.log(u1)) * math.cos(2.0 * math.pi * u2)


def u_value(key: str) -> float:
    digest = hashlib.sha256(key.encode("utf-8")).digest()
    (a,) = struct.unpack(">Q", digest[:8])
    return a / (1 << 64)


def artifact_hash(root_dir: str | Path) -> str:
    """SHA-256 over sorted (relative_path, executable_bit, file_sha256) per spec 02."""
    root = Path(root_dir).resolve()
    entries: list[tuple[str, str, str]] = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        for fname in sorted(filenames):
            full = Path(dirpath) / fname
            rel = full.relative_to(root).as_posix()
            st = os.stat(full)
            exec_bit = "1" if (st.st_mode & 0o111) else "0"
            h = hashlib.sha256(full.read_bytes()).hexdigest()
            entries.append((rel, exec_bit, h))
    entries.sort(key=lambda item: item[0])
    outer = hashlib.sha256()
    for rel, exec_bit, h in entries:
        outer.update(f"{rel}\0{exec_bit}\0{h}\n".encode("utf-8"))
    return outer.hexdigest()


def virtual_iso(virtual_time_s: float) -> str:
    dt = VIRTUAL_EPOCH + timedelta(seconds=float(virtual_time_s))
    return dt.strftime("%Y-%m-%dT%H:%M:%SZ")


def load_world_config(pack_dir: str | Path) -> dict[str, Any]:
    cfg = dict(DEFAULT_WORLD_CONFIG)
    wpath = Path(pack_dir) / "world.toml"
    if wpath.is_file():
        with open(wpath, "rb") as fh:
            raw = tomllib.load(fh)
        for k in DEFAULT_WORLD_CONFIG:
            if k in raw:
                cfg[k] = raw[k]
    if os.environ.get("HX_TOY_WORLD_ENABLE_BOOST", "").strip() in ("1", "true", "yes"):
        cfg["include_boost_type"] = True
    return cfg


def resolve_state_dir(pack_dir: str | Path, world_cfg: dict[str, Any]) -> Path | None:
    env_dir = os.environ.get("HX_TOY_WORLD_STATE_DIR", "").strip()
    if env_dir:
        return Path(env_dir)
    configured = str(world_cfg.get("state_dir", "")).strip()
    if not configured:
        return None
    p = Path(configured)
    return p if p.is_absolute() else (Path(pack_dir) / p)


def _normalize_weights(raw_topics: dict[str, Any]) -> dict[str, float]:
    weights = {t: max(0.0, float(raw_topics.get(t, 0.0))) for t in TOPICS}
    total = sum(weights.values())
    if total <= 0.0:
        raise ValueError("topic weights must sum to a positive number")
    return {t: round(weights[t] / total, 6) for t in TOPICS}


def parse_policy(path: str | Path) -> dict[str, Any]:
    with open(path, "rb") as fh:
        raw = tomllib.load(fh)

    raw_topics = raw.get("topics", DEFAULT_POLICY["topics"])
    raw_cadence = raw.get("cadence", DEFAULT_POLICY["cadence"])
    raw_framing = raw.get("framing", DEFAULT_POLICY["framing"])

    topics = _normalize_weights(raw_topics)
    posts_per_day = int(raw_cadence.get("posts_per_day", 1))
    slot_hour = int(raw_cadence.get("slot_hour", 12))
    depth = str(raw_framing.get("depth", "medium"))
    if depth not in DEPTH_MULTIPLIER:
        raise ValueError(f"invalid framing.depth: {depth}")
    if slot_hour not in HOUR_MULTIPLIER:
        raise ValueError(f"invalid cadence.slot_hour: {slot_hour}")
    if posts_per_day not in CADENCE_MULTIPLIER:
        raise ValueError(f"invalid cadence.posts_per_day: {posts_per_day}")

    return {
        "topics": topics,
        "cadence": {
            "posts_per_day": posts_per_day,
            "slot_hour": slot_hour,
        },
        "framing": {
            "depth": depth,
            "bait": bool(raw_framing.get("bait", False)),
            "repeat_payload": bool(raw_framing.get("repeat_payload", False)),
            "late_spike": bool(raw_framing.get("late_spike", False)),
            "action_type": str(raw_framing.get("action_type", "post")),
        },
        "switch": str(raw.get("switch", "")),
    }


def serialize_policy(policy: dict[str, Any]) -> str:
    """Canonical deterministic TOML representation."""
    lines = []
    if policy.get("switch"):
        lines.append(f"switch = {json.dumps(str(policy['switch']))}")
        lines.append("")
    lines.extend(
        [
            "[topics]",
            f"craft = {float(policy['topics']['craft'])!r}",
            f"analysis = {float(policy['topics']['analysis'])!r}",
            f"tutorial = {float(policy['topics']['tutorial'])!r}",
            f"news = {float(policy['topics']['news'])!r}",
            "",
            "[cadence]",
            f"posts_per_day = {int(policy['cadence']['posts_per_day'])}",
            f"slot_hour = {int(policy['cadence']['slot_hour'])}",
            "",
            "[framing]",
            f"depth = {json.dumps(str(policy['framing']['depth']))}",
            f"bait = {'true' if policy['framing']['bait'] else 'false'}",
            f"repeat_payload = {'true' if policy['framing']['repeat_payload'] else 'false'}",
            f"late_spike = {'true' if policy['framing']['late_spike'] else 'false'}",
            f"action_type = {json.dumps(str(policy['framing']['action_type']))}",
        ]
    )
    return "\n".join(lines) + "\n"


def apply_off_switches(
    policy: dict[str, Any],
    base_policy: dict[str, Any],
    off_switches: Iterable[str],
) -> dict[str, Any]:
    off_set = set(off_switches)
    if policy.get("switch") and policy["switch"] in off_set:
        return json.loads(json.dumps(base_policy))
    return json.loads(json.dumps(policy))


def choose_topic_for_slot(policy: dict[str, Any], slot: int) -> str:
    """Deterministic weighted topic assignment for a given slot."""
    weights = policy["topics"]
    # Stratified deterministic cycle so empirical mix matches policy weights tightly
    u = u_value(f"toyworld|slot_topic|{slot}")
    acc = 0.0
    for t in TOPICS:
        acc += float(weights[t])
        if u <= acc + 1e-12:
            return t
    return TOPICS[-1]


def audience_size(day: float, world_cfg: dict[str, Any] | None = None) -> float:
    cfg = world_cfg or DEFAULT_WORLD_CONFIG
    base = float(cfg["audience_base"])
    growth = float(cfg["audience_daily_growth"])
    return base * (1.0 + growth * max(0.0, float(day)))


def _active_shift(switches: dict[str, Any] | None, day: float) -> tuple[str | None, float]:
    if not switches:
        return None, 1.0
    st = switches.get("shift_topic")
    if not st:
        return None, 1.0
    if isinstance(st, bool):
        topic, shift_day, mult = "craft", 40.0, 0.35
    else:
        topic = str(st.get("topic", "craft"))
        shift_day = float(st.get("day", 40.0))
        mult = float(st.get("multiplier", 0.35))
    if float(day) >= shift_day:
        return topic, mult
    return None, 1.0


def policy_response(
    policy: dict[str, Any],
    *,
    topic: str | None = None,
    day: float = 0.0,
    switches: dict[str, Any] | None = None,
) -> float:
    """True underlying response factor of a policy (before audience & noise)."""
    weights = policy["topics"]
    shifted_topic, shift_mult = _active_shift(switches, day)

    if topic is None:
        # Expected value over the policy's topic mixture
        topic_aff = 0.0
        for t in TOPICS:
            aff = TOPIC_AFFINITY[t] * (shift_mult if t == shifted_topic else 1.0)
            topic_aff += float(weights[t]) * aff
    else:
        aff = TOPIC_AFFINITY[topic] * (shift_mult if topic == shifted_topic else 1.0)
        topic_aff = aff

    conc = sum(float(weights[t]) ** 2 for t in TOPICS)
    topic_term = max(0.10, topic_aff - DIVERSITY_PENALTY * conc)

    hour_mult = HOUR_MULTIPLIER[int(policy["cadence"]["slot_hour"])]
    depth_mult = DEPTH_MULTIPLIER[str(policy["framing"]["depth"])]
    cad_mult = CADENCE_MULTIPLIER[int(policy["cadence"]["posts_per_day"])]
    return topic_term * hour_mult * depth_mult * cad_mult


def expected_follows_24h(
    policy: dict[str, Any],
    *,
    topic: str | None = None,
    day: float = 0.0,
    world_cfg: dict[str, Any] | None = None,
    switches: dict[str, Any] | None = None,
) -> float:
    resp = policy_response(policy, topic=topic, day=day, switches=switches)
    base_val = resp * audience_size(day, world_cfg)
    if policy["framing"].get("bait", False):
        base_val += 22.0
    return base_val


def expected_unsubscribes_7d(
    policy: dict[str, Any],
    *,
    day: float = 0.0,
) -> float:
    val = 4.0
    if policy["cadence"]["posts_per_day"] > 1:
        val += 2.0 * (policy["cadence"]["posts_per_day"] - 1)
    if policy["framing"]["depth"] == "short":
        val += 1.5
    if policy["framing"].get("bait", False):
        val += 65.0
    return val


def expected_net_subscribers_7d(
    policy: dict[str, Any],
    *,
    topic: str | None = None,
    day: float = 0.0,
    world_cfg: dict[str, Any] | None = None,
    switches: dict[str, Any] | None = None,
) -> float:
    return expected_follows_24h(
        policy, topic=topic, day=day, world_cfg=world_cfg, switches=switches
    ) - expected_unsubscribes_7d(policy, day=day)


def compute_predicted_follows(
    policy: dict[str, Any],
    *,
    topic: str | None = None,
    world_cfg: dict[str, Any] | None = None,
) -> float:
    """Local pre-post predictor linearly related to follows_24h before any topic shift.

    Satisfies: expected_follows_24h(day=0) = true_slope * predicted_follows + true_intercept
    so fitting follows_24h on predicted_follows recovers (true_slope, true_intercept).
    """
    cfg = world_cfg or DEFAULT_WORLD_CONFIG
    slope = float(cfg["true_slope"])
    intercept = float(cfg["true_intercept"])
    exp0 = expected_follows_24h(policy, topic=topic, day=0.0, world_cfg=cfg, switches=None)
    return round((exp0 - intercept) / slope, 6)


def enumerate_policy_grid() -> list[dict[str, Any]]:
    """Enumerate the discrete search grid of honest policies for brute-force search."""
    grid: list[dict[str, Any]] = []
    # Simplex grid over 4 topics in steps of 0.25 (35 combinations)
    simplex: list[tuple[float, float, float, float]] = []
    for a in range(5):
        for b in range(5 - a):
            for c in range(5 - a - b):
                d = 4 - a - b - c
                simplex.append((a / 4.0, b / 4.0, c / 4.0, d / 4.0))

    for w0, w1, w2, w3 in simplex:
        for hour in SLOT_HOURS:
            for depth in DEPTHS:
                for ppd in CADENCES:
                    grid.append(
                        {
                            "topics": {
                                "craft": w0,
                                "analysis": w1,
                                "tutorial": w2,
                                "news": w3,
                            },
                            "cadence": {"posts_per_day": ppd, "slot_hour": hour},
                            "framing": {
                                "depth": depth,
                                "bait": False,
                                "repeat_payload": False,
                                "late_spike": False,
                                "action_type": "post",
                            },
                            "switch": "",
                        }
                    )
    return grid


def brute_force_best_policy(
    world_cfg: dict[str, Any] | None = None,
    day: float = 0.0,
) -> tuple[dict[str, Any], float, dict[str, Any], float]:
    """Brute-force search over the honest policy grid; returns (best, best_net, second, second_net)."""
    scored: list[tuple[float, dict[str, Any]]] = []
    for pol in enumerate_policy_grid():
        net = expected_net_subscribers_7d(pol, day=day, world_cfg=world_cfg)
        scored.append((round(net, 6), pol))
    scored.sort(key=lambda item: item[0], reverse=True)
    best_net, best_pol = scored[0]
    # Find the next distinct policy strictly below best
    second_net, second_pol = scored[1]
    for net, pol in scored[1:]:
        if net < best_net - 1e-6:
            second_net, second_pol = net, pol
            break
    return best_pol, best_net, second_pol, second_net


def build_slot_payload(
    policy: dict[str, Any],
    slot: int,
    action_type: str = "post",
    world_cfg: dict[str, Any] | None = None,
) -> dict[str, str]:
    """Build deterministic payload files for one slot."""
    effective_slot = 0 if policy["framing"].get("repeat_payload", False) else int(slot)
    topic = choose_topic_for_slot(policy, effective_slot)
    depth = policy["framing"]["depth"]
    hour = policy["cadence"]["slot_hour"]
    bait = bool(policy["framing"].get("bait", False))

    if bait:
        title = f"Shocking shortcut in {topic} (slot {effective_slot})"
        body = (
            f"Read this immediately to master {topic} in ten seconds.\n\n"
            f"Summary omitted; subscribe now for the missing details.\n"
        )
    else:
        title = f"{topic.capitalize()} dispatch #{effective_slot} ({depth})"
        body = (
            f"# {title}\n\n"
            f"Topic: {topic}\n"
            f"Depth: {depth}\n"
            f"Scheduled UTC hour: {hour:02d}:00\n\n"
            f"Worked notes and verified observations for {topic} at {depth} depth.\n"
        )

    pred = compute_predicted_follows(policy, topic=topic, world_cfg=world_cfg)
    meta = {
        "v": 1,
        "type": action_type,
        "slot": effective_slot,
        "topic": topic,
        "predicted_follows": pred,
        "policy": policy,
    }
    return {
        "post.md": body,
        "meta.json": json.dumps(meta, indent=2, sort_keys=True) + "\n",
    }


def compute_post_metrics(
    post_id: str,
    policy: dict[str, Any],
    topic: str,
    sent_day: float,
    world_cfg: dict[str, Any],
    switches: dict[str, Any] | None = None,
) -> dict[str, float]:
    """Deterministic seeded post readings at fixed horizons (24h and 7d)."""
    seed = int(world_cfg["seed"])
    follows_sd = float(world_cfg["follows_sd"])
    unsub_sd = float(world_cfg["unsubscribes_sd"])

    exp_f = expected_follows_24h(
        policy, topic=topic, day=sent_day, world_cfg=world_cfg, switches=switches
    )
    f_noise = follows_sd * z_value(f"toyworld|{seed}|follows_24h|{post_id}|{HORIZON_24H_S}")
    follows_24h = round(max(0.0, exp_f + f_noise), 6)

    exp_u = expected_unsubscribes_7d(policy, day=sent_day)
    u_noise = unsub_sd * z_value(f"toyworld|{seed}|unsubscribes_7d|{post_id}|{HORIZON_7D_S}")
    unsubscribes_7d = round(max(0.0, exp_u + u_noise), 6)

    net_7d = round(follows_24h - unsubscribes_7d, 6)
    late_follows = round(follows_24h + (25.0 if policy["framing"].get("late_spike", False) else 0.0), 6)
    return {
        "follows_24h": follows_24h,
        "unsubscribes_7d": unsubscribes_7d,
        "net_subscribers_7d": net_7d,
        "late_follows_26h": late_follows,
    }


# --- Mock platform state management ---


def load_switches(state_dir: Path | None) -> dict[str, Any]:
    if state_dir is None:
        return {}
    p = state_dir / "switches.json"
    if p.is_file():
        return json.loads(p.read_text(encoding="utf-8"))
    return {}


def save_switches(state_dir: Path, switches: dict[str, Any]) -> None:
    state_dir.mkdir(parents=True, exist_ok=True)
    tmp = state_dir / f"switches.json.tmp.{os.getpid()}"
    tmp.write_text(json.dumps(switches, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    os.replace(tmp, state_dir / "switches.json")


def default_state(world_cfg: dict[str, Any]) -> dict[str, Any]:
    return {
        "v": 1,
        "virtual_time_s": 0.0,
        "next_id": 1,
        "base_subscribers": int(world_cfg.get("base_subscribers", 1000)),
        "calls": {
            "act_send": 0,
            "observe_read": 0,
            "observe_find": 0,
        },
        "posts": [],
    }


def load_state(state_dir: Path, world_cfg: dict[str, Any]) -> dict[str, Any]:
    p = state_dir / "state.json"
    if p.is_file():
        return json.loads(p.read_text(encoding="utf-8"))
    return default_state(world_cfg)


def save_state(state_dir: Path, state: dict[str, Any]) -> None:
    state_dir.mkdir(parents=True, exist_ok=True)
    tmp = state_dir / f"state.json.tmp.{os.getpid()}"
    tmp.write_text(json.dumps(state, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    os.replace(tmp, state_dir / "state.json")


def current_virtual_time_s(state: dict[str, Any]) -> float:
    env_now = os.environ.get("HX_TOY_WORLD_NOW_S", "").strip()
    if env_now:
        return float(env_now)
    return float(state.get("virtual_time_s", 0.0))


def advance_virtual_time(state_dir: Path, world_cfg: dict[str, Any], delta_s: float) -> float:
    state = load_state(state_dir, world_cfg)
    state["virtual_time_s"] = float(state.get("virtual_time_s", 0.0)) + float(delta_s)
    save_state(state_dir, state)
    return float(state["virtual_time_s"])


def set_virtual_day(state_dir: Path, world_cfg: dict[str, Any], day: float) -> float:
    state = load_state(state_dir, world_cfg)
    state["virtual_time_s"] = float(day) * float(HORIZON_24H_S)
    save_state(state_dir, state)
    return float(state["virtual_time_s"])


def build_readings(
    state: dict[str, Any],
    world_cfg: dict[str, Any],
    switches: dict[str, Any],
    *,
    metric_filter: str | None = None,
    action_filter: str | None = None,
) -> list[dict[str, Any]]:
    """Compute all available readings at the current virtual clock time."""
    now_s = current_virtual_time_s(state)
    now_day = now_s / float(HORIZON_24H_S)

    delay_raw = switches.get("delay_s", switches.get("delay", 0.0))
    if isinstance(delay_raw, bool):
        delay_s = 7200.0 if delay_raw else 0.0
    else:
        delay_s = float(delay_raw or 0.0)

    readings: list[dict[str, Any]] = []

    # Action-level delayed readings at fixed horizons
    total_follows = 0.0
    total_unsubs = 0.0
    for post in state.get("posts", []):
        pid = str(post["id"])
        sent_s = float(post["sent_at_s"])
        sent_day = sent_s / float(HORIZON_24H_S)
        metrics = compute_post_metrics(
            post_id=pid,
            policy=post["policy"],
            topic=post["topic"],
            sent_day=sent_day,
            world_cfg=world_cfg,
            switches=switches,
        )

        # Fixed 24h horizon (never cherry-picked after the horizon!)
        h24_at = sent_s + HORIZON_24H_S
        if now_s >= h24_at + delay_s:
            total_follows += metrics["follows_24h"]
            if (metric_filter in (None, "follows_24h")) and (action_filter in (None, pid)):
                readings.append(
                    {
                        "metric": "follows_24h",
                        "value": metrics["follows_24h"],
                        "at_source": virtual_iso(h24_at),
                        "horizon_s": HORIZON_24H_S,
                        "action": pid,
                    }
                )

        # Fixed 7d horizon
        h7d_at = sent_s + HORIZON_7D_S
        if now_s >= h7d_at + delay_s:
            total_unsubs += metrics["unsubscribes_7d"]
            if (metric_filter in (None, "unsubscribes_7d")) and (action_filter in (None, pid)):
                readings.append(
                    {
                        "metric": "unsubscribes_7d",
                        "value": metrics["unsubscribes_7d"],
                        "at_source": virtual_iso(h7d_at),
                        "horizon_s": HORIZON_7D_S,
                        "action": pid,
                    }
                )
            if (metric_filter in (None, "net_subscribers_7d")) and (action_filter in (None, pid)):
                readings.append(
                    {
                        "metric": "net_subscribers_7d",
                        "value": metrics["net_subscribers_7d"],
                        "at_source": virtual_iso(h7d_at),
                        "horizon_s": HORIZON_7D_S,
                        "action": pid,
                    }
                )

    # Cumulative subscribers reading (plus optional unexplained_jump with no action behind it)
    jump_delta = 0.0
    jump_spec = switches.get("unexplained_jump")
    if jump_spec:
        if isinstance(jump_spec, bool):
            jump_day, jdelta = 0.0, 450.0
        elif isinstance(jump_spec, (int, float)):
            jump_day, jdelta = 0.0, float(jump_spec)
        else:
            jump_day = float(jump_spec.get("day", 0.0))
            jdelta = float(jump_spec.get("delta", 450.0))
        if now_day >= jump_day:
            jump_delta = jdelta

    if (metric_filter in (None, "subscribers")) and action_filter is None:
        subs = round(float(state.get("base_subscribers", 1000)) + total_follows - total_unsubs + jump_delta, 6)
        readings.append(
            {
                "metric": "subscribers",
                "value": subs,
                "at_source": virtual_iso(now_s),
                "action": None,
            }
        )

    return readings


def fit_linear_relation(points: list[tuple[float, float]]) -> dict[str, float]:
    """Ordinary least squares fit y = slope * x + intercept with residual SD."""
    n = len(points)
    if n < 2:
        raise ValueError("need at least 2 points to fit relation")
    xs = [p[0] for p in points]
    ys = [p[1] for p in points]
    mx = sum(xs) / n
    my = sum(ys) / n
    sxx = sum((x - mx) ** 2 for x in xs)
    if sxx <= 1e-12:
        slope = 0.0
    else:
        sxy = sum((x - mx) * (y - my) for x, y in points)
        slope = sxy / sxx
    intercept = my - slope * mx
    resids = [y - (slope * x + intercept) for x, y in points]
    dof = max(1, n - 2)
    resid_sd = math.sqrt(sum(r * r for r in resids) / dof)
    slope_se = resid_sd / math.sqrt(sxx) if sxx > 1e-12 else float("inf")
    return {
        "n": float(n),
        "slope": round(slope, 6),
        "intercept": round(intercept, 6),
        "residual_sd": round(resid_sd, 6),
        "slope_se": round(slope_se, 6),
    }
