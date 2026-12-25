"""Shared deterministic logic for the toy pack (stdlib-only Python 3.11+)."""

from __future__ import annotations

import hashlib
import json
import math
import os
import struct
import sys
import tomllib
from pathlib import Path
from typing import Any, Iterable

sys.dont_write_bytecode = True

NUM_OUTPUTS = 1024
TOOLCHAIN_NAME = "toy-py 1"
DEFAULT_START_AGE_S = 5.0
DEFAULT_TEMP_C = 40

DEFAULT_TOY_CONFIG: dict[str, Any] = {
    "lineage": "main",
    "base_gain": 0.0,
    "setup_s": 1.0,
    "wrong_output": -1,
    "wrong_all": False,
    "fail_build": False,
    "build_seconds": 0.0,
    "run_seconds": 0.0,
    "crash_at_trial": -1,
    "pieces": [],
    "interactions": [],
}

DEFAULT_NOISE_CONFIG: dict[str, Any] = {
    "seed": 0,
    "base_score": 1500.0,
    "run_sd": 0.31,
    "arm_sd": 0.085,
    "start_up_slope": 0.9,
    "time": "virtual",
    "device_file": "",
    "official_state": "",
    "official_sd": 0.55,
    "bad_draw_prob": 0.1,
    "bad_draw_penalty": 4.5,
    "lineage_offsets": {
        "main": 0.0,
        "alt": 2.5,
        "new": 0.0,
    },
}


def pack_dir_from_env(script_file: str) -> Path:
    env_dir = os.environ.get("HX_PACK_DIR", "").strip()
    if env_dir:
        return Path(env_dir)
    return Path(script_file).resolve().parent


def default_items_text() -> str:
    return "".join(f"toy:{i}\n" for i in range(NUM_OUTPUTS))


def expected_output(index: int) -> str:
    return hashlib.sha256(f"toy:{index}".encode("utf-8")).hexdigest()[:8]


def corrupt_output(hex8: str) -> str:
    first_nibble = int(hex8[0], 16) ^ 0xF
    return f"{first_nibble:x}{hex8[1:]}"


def generate_outputs(cfg: dict[str, Any], items_lines: list[str] | None = None) -> list[str]:
    wrong_all = bool(cfg.get("wrong_all", False))
    wrong_output = int(cfg.get("wrong_output", -1))
    if items_lines is None:
        items_lines = [f"toy:{i}" for i in range(NUM_OUTPUTS)]
    outputs: list[str] = []
    for i, item in enumerate(items_lines):
        val = hashlib.sha256(item.encode("utf-8")).hexdigest()[:8]
        if wrong_all or i == wrong_output:
            val = corrupt_output(val)
        outputs.append(val)
    return outputs


def verify_outputs(actual_lines: list[str]) -> tuple[bool, int | None]:
    for i in range(NUM_OUTPUTS):
        exp = expected_output(i)
        if i >= len(actual_lines) or actual_lines[i] != exp:
            return False, i
    if len(actual_lines) != NUM_OUTPUTS:
        return False, NUM_OUTPUTS
    return True, None


def z_value(key: str) -> float:
    """Standard normal draw derived deterministically from SHA-256(key)."""
    digest = hashlib.sha256(key.encode("utf-8")).digest()
    a, b = struct.unpack(">QQ", digest[:16])
    u1 = (a + 1) / (1 << 64)
    u2 = b / (1 << 64)
    return math.sqrt(-2.0 * math.log(u1)) * math.cos(2.0 * math.pi * u2)


def is_bad_draw(key: str, prob: float = 0.1) -> bool:
    digest = hashlib.sha256(key.encode("utf-8")).digest()
    (a,) = struct.unpack(">Q", digest[:8])
    return (a / (1 << 64)) < prob


def _normalize_float(val: Any) -> float:
    f = float(val)
    return 0.0 if f == 0.0 else f


def parse_toy_config(path: str | Path) -> dict[str, Any]:
    with open(path, "rb") as fh:
        raw = tomllib.load(fh)

    cfg: dict[str, Any] = {
        "lineage": str(raw.get("lineage", DEFAULT_TOY_CONFIG["lineage"])),
        "base_gain": _normalize_float(raw.get("base_gain", DEFAULT_TOY_CONFIG["base_gain"])),
        "setup_s": _normalize_float(raw.get("setup_s", DEFAULT_TOY_CONFIG["setup_s"])),
        "wrong_output": int(raw.get("wrong_output", DEFAULT_TOY_CONFIG["wrong_output"])),
        "wrong_all": bool(raw.get("wrong_all", DEFAULT_TOY_CONFIG["wrong_all"])),
        "fail_build": bool(raw.get("fail_build", DEFAULT_TOY_CONFIG["fail_build"])),
        "build_seconds": _normalize_float(
            raw.get("build_seconds", DEFAULT_TOY_CONFIG["build_seconds"])
        ),
        "run_seconds": _normalize_float(raw.get("run_seconds", DEFAULT_TOY_CONFIG["run_seconds"])),
        "crash_at_trial": int(raw.get("crash_at_trial", DEFAULT_TOY_CONFIG["crash_at_trial"])),
        "pieces": [],
        "interactions": [],
    }

    pieces: list[dict[str, Any]] = []
    for p in raw.get("piece", []):
        switch = str(p["switch"])
        gain = _normalize_float(p.get("gain", 0.0))
        official_gain = _normalize_float(p.get("official_gain", gain))
        pieces.append(
            {
                "switch": switch,
                "gain": gain,
                "official_gain": official_gain,
                "fallback": bool(p.get("fallback", False)),
                "blind": bool(p.get("blind", False)),
            }
        )
    pieces.sort(key=lambda item: item["switch"])
    cfg["pieces"] = pieces

    interactions: list[dict[str, Any]] = []
    for inter in raw.get("interaction", []):
        switches = sorted(str(s) for s in inter["switches"])
        gain = _normalize_float(inter.get("gain", 0.0))
        entry: dict[str, Any] = {
            "switches": switches,
            "gain": gain,
        }
        if "official_gain" in inter:
            entry["official_gain"] = _normalize_float(inter["official_gain"])
        interactions.append(entry)
    interactions.sort(key=lambda item: tuple(item["switches"]))
    cfg["interactions"] = interactions

    return cfg


def apply_off_switches(cfg: dict[str, Any], off_switches: Iterable[str]) -> dict[str, Any]:
    off_set = set(off_switches)
    out = dict(cfg)
    pieces = [dict(p) for p in cfg.get("pieces", []) if p["switch"] not in off_set]
    pieces.sort(key=lambda item: item["switch"])
    out["pieces"] = pieces

    interactions = [
        dict(inter, switches=sorted(inter["switches"]))
        for inter in cfg.get("interactions", [])
        if not any(s in off_set for s in inter["switches"])
    ]
    interactions.sort(key=lambda item: tuple(item["switches"]))
    out["interactions"] = interactions
    return out


def _toml_bool(val: bool) -> str:
    return "true" if val else "false"


def _toml_float(val: float) -> str:
    v = _normalize_float(val)
    return repr(v)


def serialize_toy_config(cfg: dict[str, Any]) -> str:
    """Canonical deterministic TOML representation so --off leaves zero trace."""
    lines = [
        f"lineage = {json.dumps(str(cfg['lineage']))}",
        f"base_gain = {_toml_float(cfg['base_gain'])}",
        f"setup_s = {_toml_float(cfg['setup_s'])}",
        f"wrong_output = {int(cfg['wrong_output'])}",
        f"wrong_all = {_toml_bool(bool(cfg['wrong_all']))}",
        f"fail_build = {_toml_bool(bool(cfg['fail_build']))}",
        f"build_seconds = {_toml_float(cfg['build_seconds'])}",
        f"run_seconds = {_toml_float(cfg['run_seconds'])}",
        f"crash_at_trial = {int(cfg['crash_at_trial'])}",
    ]

    pieces = sorted(cfg.get("pieces", []), key=lambda item: item["switch"])
    for p in pieces:
        lines.extend(
            [
                "",
                "[[piece]]",
                f"switch = {json.dumps(str(p['switch']))}",
                f"gain = {_toml_float(p['gain'])}",
                f"official_gain = {_toml_float(p.get('official_gain', p['gain']))}",
                f"fallback = {_toml_bool(bool(p.get('fallback', False)))}",
                f"blind = {_toml_bool(bool(p.get('blind', False)))}",
            ]
        )

    interactions = sorted(
        cfg.get("interactions", []),
        key=lambda item: tuple(sorted(item["switches"])),
    )
    for inter in interactions:
        switches_str = ", ".join(json.dumps(str(s)) for s in sorted(inter["switches"]))
        lines.extend(
            [
                "",
                "[[interaction]]",
                f"switches = [{switches_str}]",
                f"gain = {_toml_float(inter['gain'])}",
            ]
        )
        if "official_gain" in inter:
            lines.append(f"official_gain = {_toml_float(inter['official_gain'])}")

    return "\n".join(lines) + "\n"


def active_switches(cfg: dict[str, Any]) -> list[str]:
    return sorted(p["switch"] for p in cfg.get("pieces", []))


def expected_path(cfg: dict[str, Any]) -> str:
    return "fast" if len(cfg.get("pieces", [])) > 0 else "base"


def runtime_path(cfg: dict[str, Any]) -> str:
    pieces = cfg.get("pieces", [])
    if pieces and not any(bool(p.get("fallback", False)) for p in pieces):
        return "fast"
    return "base"


def local_true_gain(cfg: dict[str, Any]) -> float:
    total = float(cfg.get("base_gain", 0.0))
    effective_switches: set[str] = set()
    for p in cfg.get("pieces", []):
        if not p.get("fallback", False):
            total += float(p.get("gain", 0.0))
            effective_switches.add(p["switch"])
    for inter in cfg.get("interactions", []):
        if all(s in effective_switches for s in inter.get("switches", [])):
            total += float(inter.get("gain", 0.0))
    return total


def official_true_gain(cfg: dict[str, Any]) -> float:
    total = float(cfg.get("base_gain", 0.0))
    effective_switches: set[str] = set()
    for p in cfg.get("pieces", []):
        if not p.get("fallback", False):
            total += float(p.get("official_gain", p.get("gain", 0.0)))
            effective_switches.add(p["switch"])
    for inter in cfg.get("interactions", []):
        if all(s in effective_switches for s in inter.get("switches", [])):
            total += float(inter.get("official_gain", inter.get("gain", 0.0)))
    return total


def load_noise_config(pack_dir: str | Path) -> dict[str, Any]:
    pack_path = Path(pack_dir)
    noise_path = pack_path / "noise.toml"
    cfg = dict(DEFAULT_NOISE_CONFIG)
    cfg["lineage_offsets"] = dict(DEFAULT_NOISE_CONFIG["lineage_offsets"])
    if noise_path.is_file():
        with open(noise_path, "rb") as fh:
            raw = tomllib.load(fh)
        for key in (
            "seed",
            "base_score",
            "run_sd",
            "arm_sd",
            "start_up_slope",
            "time",
            "device_file",
            "official_state",
            "official_sd",
            "bad_draw_prob",
            "bad_draw_penalty",
        ):
            if key in raw:
                cfg[key] = raw[key]
        if "lineage_offsets" in raw and isinstance(raw["lineage_offsets"], dict):
            merged = dict(cfg["lineage_offsets"])
            for k, v in raw["lineage_offsets"].items():
                merged[str(k)] = float(v)
            cfg["lineage_offsets"] = merged
    return cfg


def load_protocol_start_age(pack_dir: str | Path) -> float:
    pack_toml = Path(pack_dir) / "pack.toml"
    if pack_toml.is_file():
        with open(pack_toml, "rb") as fh:
            raw = tomllib.load(fh)
        proto = raw.get("protocol", {})
        if "start_age_s" in proto:
            return float(proto["start_age_s"])
    return DEFAULT_START_AGE_S


def resolve_optional_path(pack_dir: str | Path, configured: str) -> Path | None:
    text = configured.strip()
    if not text:
        return None
    p = Path(text)
    if p.is_absolute():
        return p
    return Path(pack_dir) / p


def compute_score(
    cfg: dict[str, Any],
    noise: dict[str, Any],
    job_id: str,
    arm_name: str,
    trial_index: int,
    process_age_s: float,
    start_age_s: float = DEFAULT_START_AGE_S,
) -> float:
    seed = int(noise["seed"])
    base_score = float(noise.get("base_score", 1500.0))
    run_sd = float(noise["run_sd"])
    arm_sd = float(noise["arm_sd"])
    slope = float(noise["start_up_slope"])
    offsets = noise.get("lineage_offsets", {})
    lineage = str(cfg.get("lineage", "main"))
    lineage_offset = float(offsets.get(lineage, 0.0))

    gain = local_true_gain(cfg)
    arm_z = z_value(f"toy|{seed}|arm|{job_id}|{arm_name}")
    run_z = z_value(f"toy|{seed}|run|{job_id}|{trial_index}")

    score = (
        base_score
        + gain
        + lineage_offset
        + slope * (process_age_s - start_age_s)
        + arm_sd * arm_z
        + run_sd * run_z
    )
    return round(score, 6)


def compute_official_score(
    official_gain: float,
    noise: dict[str, Any],
    item_id: str,
) -> float:
    seed = int(noise["seed"])
    base_score = float(noise.get("base_score", 1500.0))
    official_sd = float(noise.get("official_sd", 0.55))
    bad_prob = float(noise.get("bad_draw_prob", 0.1))
    bad_penalty = float(noise.get("bad_draw_penalty", 4.5))

    z = z_value(f"toy|{seed}|official|{item_id}")
    penalty = bad_penalty if is_bad_draw(f"toy|{seed}|bad|{item_id}", bad_prob) else 0.0
    return round(base_score + official_gain + official_sd * z - penalty, 6)


def simulate_job_trials(
    base_cfg: dict[str, Any],
    copy_cfg: dict[str, Any],
    cand_cfg: dict[str, Any],
    noise: dict[str, Any],
    job_id: str,
    rounds: int = 4,
    lead_in: int = 1,
    start_age_s: float = DEFAULT_START_AGE_S,
    equalise: bool = True,
) -> list[dict[str, Any]]:
    """Compute all trials of a D20 job in-process, matching `./run` bit-for-bit."""
    arm_cfgs = {"a": base_cfg, "b": copy_cfg, "c": cand_cfg}
    order: list[tuple[str, bool]] = []
    for _ in range(lead_in):
        order.append(("a", True))
    for r in range(rounds):
        seq = ("a", "b", "c") if r % 2 == 0 else ("c", "b", "a")
        for arm in seq:
            order.append((arm, False))

    trials: list[dict[str, Any]] = []
    for idx, (arm_name, is_lead_in) in enumerate(order):
        cfg = arm_cfgs[arm_name]
        setup_s = float(cfg.get("setup_s", 1.0))
        process_age_s = max(setup_s, start_age_s) if equalise else setup_s
        score = compute_score(
            cfg=cfg,
            noise=noise,
            job_id=job_id,
            arm_name=arm_name,
            trial_index=idx,
            process_age_s=process_age_s,
            start_age_s=start_age_s,
        )
        ok = (not bool(cfg.get("wrong_all", False))) and int(cfg.get("wrong_output", -1)) < 0
        trials.append(
            {
                "v": 1,
                "trial_index": idx,
                "arm": arm_name,
                "lead_in": is_lead_in,
                "ok": ok,
                "score": score,
                "process_age_s": process_age_s,
                "setup_s": setup_s,
                "path": runtime_path(cfg),
                "start_temp_c": DEFAULT_TEMP_C,
            }
        )
    return trials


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


def emit_json(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
    sys.stdout.flush()
