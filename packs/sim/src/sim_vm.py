"""Deterministic simulated-machine (SimVM) engine and reference verifier for packs/sim."""

from __future__ import annotations

import hashlib
import json
import os
import stat
from pathlib import Path
from typing import Any

NUM_ITEMS = 256
MASK32 = 0xFFFFFFFF
TOOLCHAIN_NAME = "simvm-asm 1.0"
DEFAULT_TEMP_C = 38.0

# Exact cycle cost model per simulated-machine instruction family.
CYCLE_COSTS: dict[str, int] = {
    "LOAD": 4,
    "SHR13": 1,
    "XOR": 1,
    "MUL": 3,
    "IDX_MIX": 2,
    "STORE": 4,
    "LOOP_OVHD": 3,
    # Fused / vectorized instruction variants unlocked by optimization passes:
    "FUSED_XOR_SHR13": 1,   # saves 1 cycle/item over SHR13 + XOR
    "VEC4_LOAD": 6,         # 4 elements in 6 cycles instead of 16
    "VEC4_MUL": 5,          # 4 elements in 5 cycles instead of 12
    "VEC4_STORE": 6,        # 4 elements in 6 cycles instead of 16
    "VEC4_LOOP_OVHD": 2,    # 4 elements share 1 branch
}


def emit_json(obj: dict[str, Any]) -> None:
    print(json.dumps(obj, sort_keys=True, separators=(",", ":")))


def generate_inputs() -> list[int]:
    return [((i * 2654435761) + 17) & MASK32 for i in range(NUM_ITEMS)]


def reference_outputs() -> list[int]:
    xs = generate_inputs()
    out: list[int] = []
    for i, x in enumerate(xs):
        y = ((((x ^ (x >> 13)) * 0x45D9F3B) & MASK32) ^ ((i * 31) & MASK32)) & MASK32
        out.append(y)
    return out


def parse_program(path: Path) -> dict[str, Any]:
    raw = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
        raise ValueError("vm/program.json must be a JSON object")
    if "passes" in raw and not isinstance(raw["passes"], list):
        raise ValueError("passes must be a list")
    return raw


def canonical_program_bytes(prog: dict[str, Any]) -> bytes:
    return (json.dumps(prog, sort_keys=True, indent=2) + "\n").encode("utf-8")


def active_passes(prog: dict[str, Any]) -> list[dict[str, Any]]:
    passes = prog.get("passes", [])
    result = [p for p in passes if isinstance(p, dict) and bool(p.get("enabled", True))]
    result.sort(key=lambda p: str(p.get("switch", "")))
    return result


def active_switches(prog: dict[str, Any]) -> list[str]:
    return [str(p["switch"]) for p in active_passes(prog) if p.get("switch")]


def apply_off_switches(prog: dict[str, Any], off_switches: list[str]) -> dict[str, Any]:
    off_set = set(off_switches)
    out = json.loads(json.dumps(prog))
    kept: list[dict[str, Any]] = []
    for p in out.get("passes", []):
        if str(p.get("switch", "")) in off_set:
            continue
        kept.append(p)
    out["passes"] = kept
    return out


def expected_path(prog: dict[str, Any]) -> str:
    return "fast" if active_switches(prog) else "base"


def runtime_path(prog: dict[str, Any]) -> str:
    if not active_switches(prog):
        return "base"
    if bool(prog.get("fallback_at_runtime", False)):
        return "base"
    return "fast"


def compile_schedule(prog: dict[str, Any]) -> dict[str, Any]:
    """Compiles active optimization passes into a deterministic SimVM bytecode schedule."""
    pass_kinds = {str(p.get("kind", "")) for p in active_passes(prog)}
    vectorize = "vectorize_4w" in pass_kinds
    fuse_xor = "fuse_xor_shift" in pass_kinds
    unroll = "unroll_4x" in pass_kinds
    skip_mul_ceiling = bool(prog.get("ceiling_skip_mul", False))

    if vectorize:
        lane_width = 4
        ops = [
            "VEC4_LOAD",
            "FUSED_XOR_SHR13" if fuse_xor else "SHR13",
            *([] if fuse_xor else ["XOR"]),
            *([] if skip_mul_ceiling else ["VEC4_MUL"]),
            "IDX_MIX",
            "VEC4_STORE",
            "VEC4_LOOP_OVHD",
        ]
    else:
        lane_width = 1
        ops = [
            "LOAD",
            "FUSED_XOR_SHR13" if fuse_xor else "SHR13",
            *([] if fuse_xor else ["XOR"]),
            *([] if skip_mul_ceiling else ["MUL"]),
            "IDX_MIX",
            "STORE",
            *(["LOOP_OVHD"] if not unroll else []),
        ]

    return {
        "lane_width": lane_width,
        "ops": ops,
        "unroll_4x": unroll,
        "vectorize_4w": vectorize,
        "fuse_xor_shift": fuse_xor,
        "ceiling_skip_mul": skip_mul_ceiling,
        "corrupt_index": prog.get("corrupt_index"),
        "setup_s": float(prog.get("setup_s", 1.0)),
    }


def execute_sim_vm(prog: dict[str, Any]) -> tuple[list[int], int, dict[str, int]]:
    """Executes the compiled SimVM program on all 256 inputs and returns (outputs, cycles, counters)."""
    sched = compile_schedule(prog)
    xs = generate_inputs()
    lane_width = int(sched["lane_width"])
    ops: list[str] = list(sched["ops"])
    skip_mul = bool(sched["ceiling_skip_mul"])
    corrupt_index = sched.get("corrupt_index")

    outputs = [0] * NUM_ITEMS
    total_cycles = 0
    total_instructions = 0
    vec_ops = 0

    for base_i in range(0, NUM_ITEMS, lane_width):
        # Count deterministic instruction cycles for this step.
        for op in ops:
            cost = CYCLE_COSTS[op]
            if lane_width == 4 and op in ("SHR13", "XOR", "FUSED_XOR_SHR13", "IDX_MIX"):
                total_cycles += cost * 2  # 2-wide ALU issue for 4 lanes
                total_instructions += 2
            else:
                total_cycles += cost
                total_instructions += 1
            if op.startswith("VEC4_"):
                vec_ops += 1

        # Execute the actual 32-bit computation for each active lane.
        for lane in range(lane_width):
            i = base_i + lane
            x = xs[i]
            t = (x ^ (x >> 13)) & MASK32
            if not skip_mul:
                t = (t * 0x45D9F3B) & MASK32
            y = (t ^ ((i * 31) & MASK32)) & MASK32
            outputs[i] = y

    if sched["unroll_4x"] and lane_width == 1:
        # 1 branch overhead per 4 elements instead of every element.
        branches = NUM_ITEMS // 4
        total_cycles += branches * CYCLE_COSTS["LOOP_OVHD"]
        total_instructions += branches

    if corrupt_index is not None:
        idx = int(corrupt_index)
        if 0 <= idx < NUM_ITEMS:
            outputs[idx] ^= 1

    counters = {
        "cycles": total_cycles,
        "instructions": total_instructions,
        "vec_ops": vec_ops,
        "items": NUM_ITEMS,
    }
    return outputs, total_cycles, counters


def verify_outputs(actual: list[int]) -> tuple[bool, int | None]:
    expected = reference_outputs()
    if len(actual) != len(expected):
        return False, min(len(actual), len(expected))
    for i, (a, e) in enumerate(zip(actual, expected)):
        if a != e:
            return False, i
    return True, None


def compute_throughput_score(total_cycles: int) -> float:
    if total_cycles <= 0:
        return 0.0
    return round(1_000_000.0 / float(total_cycles), 6)


def artifact_hash(artifact_dir: Path) -> str:
    """Matches hx_core::compute_artifact_hash (sorted `rel\\0exec_bit\\0sha256\\n`)."""
    root_st = os.lstat(artifact_dir)
    if not stat.S_ISDIR(root_st.st_mode):
        raise ValueError(f"artifact path is not a directory: {artifact_dir}")

    entries: list[tuple[str, bool, str]] = []

    def _walk(current: Path) -> None:
        for child in sorted(current.iterdir(), key=lambda p: p.name):
            st = os.lstat(child)
            if stat.S_ISLNK(st.st_mode):
                raise ValueError(f"symbolic link not allowed in artifact directory: {child}")
            if stat.S_ISDIR(st.st_mode):
                _walk(child)
            elif stat.S_ISREG(st.st_mode):
                rel = child.relative_to(artifact_dir).as_posix()
                is_exec = bool(st.st_mode & 0o111)
                digest = hashlib.sha256(child.read_bytes()).hexdigest()
                entries.append((rel, is_exec, digest))
            else:
                raise ValueError(f"special file not allowed in artifact directory: {child}")

    _walk(artifact_dir)
    entries.sort(key=lambda e: e[0].encode("utf-8"))
    parts = [f"{rel}\x00{'1' if is_exec else '0'}\x00{digest}\n" for rel, is_exec, digest in entries]
    return hashlib.sha256("".join(parts).encode("utf-8")).hexdigest()


def pack_dir_from_env(script_file: str) -> Path:
    env_dir = os.environ.get("HX_PACK_DIR", "").strip()
    if env_dir:
        return Path(env_dir)
    return Path(script_file).resolve().parent


def load_protocol_start_age(pack_dir: Path) -> float:
    pack_toml = pack_dir / "pack.toml"
    if not pack_toml.is_file():
        return 5.0
    for line in pack_toml.read_text(encoding="utf-8").splitlines():
        s = line.strip()
        if s.startswith("start_age_s"):
            _, rhs = s.split("=", 1)
            return float(rhs.strip())
    return 5.0
