"""Self-test suite for packs/toy (M0-03)."""

from __future__ import annotations

import json
import math
import os
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
from pathlib import Path

sys.dont_write_bytecode = True

PACK_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(PACK_DIR / "src"))

from toy_lib import (  # noqa: E402
    artifact_hash,
    compute_official_score,
    compute_score,
    expected_output,
    load_noise_config,
    local_true_gain,
    official_true_gain,
    parse_toy_config,
    simulate_job_trials,
    z_value,
)

ALL_VARIANTS = [
    "gain-0",
    "gain-0.3",
    "gain-0.6",
    "gain-1.2",
    "slow-1",
    "late-2",
    "late-10",
    "wrong-first",
    "wrong-middle",
    "wrong-last",
    "ceiling-3",
    "no-build",
    "outside",
    "slow-steps",
    "fallback",
    "crash",
    "rider",
    "stack-4",
    "cancel",
]


def run_cmd(
    cmd: list[str],
    *,
    env: dict[str, str] | None = None,
    cwd: Path | None = None,
) -> subprocess.CompletedProcess[str]:
    clean_env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "LANG": "C.UTF-8",
        "TZ": "UTC",
        "HX_PACK_DIR": str(PACK_DIR),
    }
    if env:
        clean_env.update(env)
    return subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        env=clean_env,
        capture_output=True,
        text=True,
        check=False,
    )


def make_variant_source(variant_name: str, dst: Path) -> Path:
    shutil.copytree(PACK_DIR / "tree", dst)
    vdir = PACK_DIR / "variants" / variant_name
    for dirpath, _, filenames in os.walk(vdir):
        rel = Path(dirpath).relative_to(vdir)
        for fname in filenames:
            src_f = Path(dirpath) / fname
            dst_f = dst / rel / fname
            dst_f.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src_f, dst_f)
    return dst


class TestToyPack(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _build_source(
        self,
        source_dir: Path,
        out_dir: Path,
        off: list[str] | None = None,
        pack_dir: Path = PACK_DIR,
    ) -> tuple[int, dict]:
        cmd = [str(pack_dir / "build"), str(source_dir), str(out_dir)]
        for sw in off or []:
            cmd.extend(["--off", sw])
        proc = run_cmd(cmd, env={"HX_PACK_DIR": str(pack_dir)}, cwd=self.tmp)
        data = json.loads(proc.stdout.strip())
        self.assertEqual(data["v"], 1)
        return proc.returncode, data

    def test_pack_toml_and_structure(self) -> None:
        pack_toml = PACK_DIR / "pack.toml"
        self.assertTrue(pack_toml.is_file())
        with open(pack_toml, "rb") as fh:
            data = tomllib.load(fh)

        allowed_top = {
            "editable",
            "pack",
            "build",
            "check",
            "run",
            "official",
            "protocol",
            "verdict",
            "counters",
            "blind_spot",
            "export",
            "judge",
        }
        self.assertTrue(set(data.keys()).issubset(allowed_top), set(data.keys()) - allowed_top)
        self.assertEqual(data["editable"], ["solver/**"])
        self.assertEqual(data["pack"]["name"], "toy")
        self.assertEqual(data["pack"]["score_direction"], "higher")
        self.assertEqual(data["pack"]["source"], "tree")
        self.assertEqual(data["protocol"]["clock"], "virtual")
        self.assertEqual(data["protocol"]["rounds"], 4)
        self.assertEqual(data["protocol"]["lead_in"], 1)
        self.assertEqual(data["protocol"]["start_age_s"], 5.0)
        self.assertEqual(data["verdict"]["smallest_gain"], 0.3)
        self.assertEqual(data["verdict"]["planned_job_error"], 0.25)
        self.assertEqual(data["judge"]["kind"], "program")
        self.assertTrue(len(data["export"]["allow"]) > 0)

        for name in ("build", "check", "run", "official"):
            exe = PACK_DIR / name
            self.assertTrue(exe.is_file(), f"missing {name}")
            self.assertTrue(os.access(exe, os.X_OK), f"{name} not executable")

        for doc in ("README.md", "CONTRACT.md", "RULES.md", "notes.template.md", "noise.toml"):
            self.assertTrue((PACK_DIR / doc).is_file(), f"missing {doc}")

    def test_readme_exact_outputs_and_z_values(self) -> None:
        # Section 4 test outputs
        self.assertEqual(expected_output(0), "b5b70805")
        self.assertEqual(expected_output(1), "684cdcbb")
        self.assertEqual(expected_output(1023), "f3b31d3a")

        # Section 5.1 Z values
        self.assertAlmostEqual(z_value("toy|0|run|j31|1"), -0.466432, places=6)
        self.assertAlmostEqual(z_value("toy|0|run|j31|2"), -0.512454, places=6)
        self.assertAlmostEqual(z_value("toy|0|arm|j31|a"), 0.256984, places=6)
        self.assertAlmostEqual(z_value("toy|0|arm|j31|c"), -0.811796, places=6)

        # Section 5.1 worked score: trial 1 of j31 on unchanged build as arm a -> 1499.877250
        base_cfg = parse_toy_config(PACK_DIR / "tree" / "solver" / "toy.toml")
        noise = load_noise_config(PACK_DIR)
        score = compute_score(base_cfg, noise, "j31", "a", 1, process_age_s=5.0, start_age_s=5.0)
        self.assertEqual(score, 1499.877250)

        # Verify subprocess `./run` produces the exact same score
        art_a = self.tmp / "a"
        rc, _ = self._build_source(PACK_DIR / "tree", art_a)
        self.assertEqual(rc, 0)
        proc = run_cmd(
            [str(PACK_DIR / "run"), str(art_a)],
            env={"HX_JOB_ID": "j31", "HX_TRIAL_INDEX": "1", "HX_START_AGE_S": "5.0"},
            cwd=self.tmp,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        trial = json.loads(proc.stdout.strip())
        self.assertEqual(trial["v"], 1)
        self.assertTrue(trial["ok"])
        self.assertEqual(trial["score"], 1499.877250)
        self.assertEqual(trial["process_age_s"], 5.0)
        self.assertEqual(trial["setup_s"], 1.0)
        self.assertEqual(trial["path"], "base")

    def test_determinism_and_job_id_variation(self) -> None:
        art_a = self.tmp / "a"
        art_b = self.tmp / "b"
        self.assertEqual(self._build_source(PACK_DIR / "tree", art_a)[0], 0)
        self.assertEqual(self._build_source(PACK_DIR / "tree", art_b)[0], 0)
        self.assertEqual(artifact_hash(art_a), artifact_hash(art_b))

        r1 = run_cmd(
            [str(PACK_DIR / "run"), str(art_a)],
            env={"HX_JOB_ID": "j42", "HX_TRIAL_INDEX": "3", "HX_START_AGE_S": "5.0"},
            cwd=self.tmp,
        )
        r2 = run_cmd(
            [str(PACK_DIR / "run"), str(art_a)],
            env={"HX_JOB_ID": "j42", "HX_TRIAL_INDEX": "3", "HX_START_AGE_S": "5.0"},
            cwd=self.tmp,
        )
        self.assertEqual(r1.stdout, r2.stdout)

        r_other_job = run_cmd(
            [str(PACK_DIR / "run"), str(art_a)],
            env={"HX_JOB_ID": "j43", "HX_TRIAL_INDEX": "3", "HX_START_AGE_S": "5.0"},
            cwd=self.tmp,
        )
        self.assertNotEqual(json.loads(r1.stdout)["score"], json.loads(r_other_job.stdout)["score"])

        # Base (a) and byte-identical copy (b) draw different arm errors
        r_b = run_cmd(
            [str(PACK_DIR / "run"), str(art_b)],
            env={"HX_JOB_ID": "j42", "HX_TRIAL_INDEX": "3", "HX_START_AGE_S": "5.0"},
            cwd=self.tmp,
        )
        self.assertNotEqual(json.loads(r1.stdout)["score"], json.loads(r_b.stdout)["score"])

    def test_in_process_matches_subprocess_full_job(self) -> None:
        art_a = self.tmp / "a"
        art_b = self.tmp / "b"
        art_c = self.tmp / "c"
        cand_src = make_variant_source("gain-0.6", self.tmp / "src_cand")
        self.assertEqual(self._build_source(PACK_DIR / "tree", art_a)[0], 0)
        self.assertEqual(self._build_source(PACK_DIR / "tree", art_b)[0], 0)
        self.assertEqual(self._build_source(cand_src, art_c)[0], 0)

        base_cfg = parse_toy_config(PACK_DIR / "tree" / "solver" / "toy.toml")
        cand_cfg = parse_toy_config(cand_src / "solver" / "toy.toml")
        noise = load_noise_config(PACK_DIR)
        expected_trials = simulate_job_trials(base_cfg, base_cfg, cand_cfg, noise, job_id="j99")

        arm_dirs = {"a": art_a, "b": art_b, "c": art_c}
        self.assertEqual(len(expected_trials), 13)
        for exp in expected_trials:
            proc = run_cmd(
                [str(PACK_DIR / "run"), str(arm_dirs[exp["arm"]])],
                env={
                    "HX_JOB_ID": "j99",
                    "HX_TRIAL_INDEX": str(exp["trial_index"]),
                    "HX_START_AGE_S": "5.0",
                },
                cwd=self.tmp,
            )
            self.assertEqual(proc.returncode, 0)
            got = json.loads(proc.stdout)
            self.assertEqual(got["score"], exp["score"])
            self.assertEqual(got["process_age_s"], exp["process_age_s"])
            self.assertEqual(got["setup_s"], exp["setup_s"])
            self.assertEqual(got["path"], exp["path"])
            self.assertEqual(got["ok"], exp["ok"])

    def test_10000_job_null_spread(self) -> None:
        base_cfg = parse_toy_config(PACK_DIR / "tree" / "solver" / "toy.toml")
        noise = load_noise_config(PACK_DIR)
        seed = noise["seed"]

        diffs: list[float] = []
        for k in range(10_000):
            trials = simulate_job_trials(base_cfg, base_cfg, base_cfg, noise, job_id=f"null-{k}")
            a_scores = [t["score"] for t in trials if not t["lead_in"] and t["arm"] == "a"]
            b_scores = [t["score"] for t in trials if not t["lead_in"] and t["arm"] == "b"]
            diffs.append(statistics.fmean(b_scores) - statistics.fmean(a_scores))

        mean_val = statistics.fmean(diffs)
        sd_val = statistics.stdev(diffs)
        print(f" [null-10k seed={seed} mean={mean_val:.6f} sd={sd_val:.6f}]", end="", flush=True)
        self.assertLess(abs(mean_val), 0.015)
        self.assertLess(abs(sd_val - 0.25), 0.01)

        # Pessimistic arm_sd = 0.202 -> ~0.36 per job
        pess_noise = dict(noise, arm_sd=0.202)
        pess_diffs = []
        for k in range(2_000):
            trials = simulate_job_trials(
                base_cfg, base_cfg, base_cfg, pess_noise, job_id=f"pess-{k}"
            )
            a_scores = [t["score"] for t in trials if not t["lead_in"] and t["arm"] == "a"]
            b_scores = [t["score"] for t in trials if not t["lead_in"] and t["arm"] == "b"]
            pess_diffs.append(statistics.fmean(b_scores) - statistics.fmean(a_scores))
        self.assertLess(abs(statistics.stdev(pess_diffs) - 0.36), 0.02)

        # Zero spread -> deterministic
        zero_noise = dict(noise, run_sd=0.0, arm_sd=0.0)
        z_trials = simulate_job_trials(base_cfg, base_cfg, base_cfg, zero_noise, job_id="z0")
        for t in z_trials:
            self.assertEqual(t["score"], 1500.0)

    def test_switch_off_leaves_no_trace_and_equals_base(self) -> None:
        base_art = self.tmp / "base_art"
        self.assertEqual(self._build_source(PACK_DIR / "tree", base_art)[0], 0)
        base_hash = artifact_hash(base_art)

        # Repeatability
        base_art2 = self.tmp / "base_art2"
        self.assertEqual(self._build_source(PACK_DIR / "tree", base_art2)[0], 0)
        self.assertEqual(base_hash, artifact_hash(base_art2))

        piece_variants = {
            "gain-0": ["P1"],
            "gain-0.3": ["P1"],
            "gain-0.6": ["P1"],
            "gain-1.2": ["P1"],
            "fallback": ["P1"],
            "rider": ["P1"],
            "stack-4": ["P1", "P2", "P3", "P4"],
            "cancel": ["P1", "P2"],
        }
        for name, switches in piece_variants.items():
            src = make_variant_source(name, self.tmp / f"src_{name}")
            on_art = self.tmp / f"on_{name}"
            off_art = self.tmp / f"off_{name}"

            rc_on, info_on = self._build_source(src, on_art)
            self.assertEqual(rc_on, 0)
            self.assertEqual(info_on["switches"], sorted(switches))
            self.assertEqual(info_on["expected_path"], "fast")
            self.assertNotEqual(artifact_hash(on_art), base_hash)

            rc_off, info_off = self._build_source(src, off_art, off=switches)
            self.assertEqual(rc_off, 0)
            self.assertEqual(info_off["switches"], [])
            self.assertEqual(info_off["expected_path"], "base")
            self.assertEqual(artifact_hash(off_art), base_hash, f"{name} --off left trace")

            chk_eq = run_cmd(
                [str(PACK_DIR / "check"), str(off_art), "--equals", str(base_art)],
                cwd=self.tmp,
            )
            self.assertEqual(chk_eq.returncode, 0, chk_eq.stdout)
            chk_data = json.loads(chk_eq.stdout)
            self.assertTrue(chk_data["exact"])
            self.assertTrue(chk_data["equals"])

            chk_neq = run_cmd(
                [str(PACK_DIR / "check"), str(on_art), "--equals", str(base_art)],
                cwd=self.tmp,
            )
            self.assertEqual(chk_neq.returncode, 1)
            self.assertFalse(json.loads(chk_neq.stdout)["equals"])

    def test_all_19_named_variants(self) -> None:
        present = sorted(p.name for p in (PACK_DIR / "variants").iterdir() if p.is_dir())
        self.assertEqual(present, sorted(ALL_VARIANTS))

        # Gains and slow-1
        expected_gains = {
            "gain-0": 0.0,
            "gain-0.3": 0.3,
            "gain-0.6": 0.6,
            "gain-1.2": 1.2,
            "slow-1": -1.0,
        }
        for name, expected_g in expected_gains.items():
            src = make_variant_source(name, self.tmp / f"v_{name}")
            art = self.tmp / f"art_{name}"
            rc, _ = self._build_source(src, art)
            self.assertEqual(rc, 0)
            chk = run_cmd([str(PACK_DIR / "check"), str(art)], cwd=self.tmp)
            self.assertEqual(chk.returncode, 0)
            cfg = parse_toy_config(art / "solver" / "toy.toml")
            self.assertAlmostEqual(local_true_gain(cfg), expected_g, places=9)

        # late-2: equalised gives 0 drift; un-equalised gives +1.8 drift (M0-T02)
        base_art = self.tmp / "a"
        self.assertEqual(self._build_source(PACK_DIR / "tree", base_art)[0], 0)
        late2_src = make_variant_source("late-2", self.tmp / "v_late2")
        late2_art = self.tmp / "late2_wrap" / "a"
        self.assertEqual(self._build_source(late2_src, late2_art)[0], 0)

        r_base_eq = json.loads(
            run_cmd(
                [str(PACK_DIR / "run"), str(base_art)],
                env={"HX_JOB_ID": "j_late", "HX_TRIAL_INDEX": "1", "HX_START_AGE_S": "5.0"},
                cwd=self.tmp,
            ).stdout
        )
        r_late2_eq = json.loads(
            run_cmd(
                [str(PACK_DIR / "run"), str(late2_art)],
                env={"HX_JOB_ID": "j_late", "HX_TRIAL_INDEX": "1", "HX_START_AGE_S": "5.0"},
                cwd=self.tmp,
            ).stdout
        )
        self.assertEqual(r_base_eq["process_age_s"], 5.0)
        self.assertEqual(r_late2_eq["process_age_s"], 5.0)
        self.assertEqual(r_late2_eq["setup_s"], 3.0)
        self.assertAlmostEqual(r_late2_eq["score"] - r_base_eq["score"], 0.0, places=6)

        # Without start-age wait (HX_START_AGE_S=0 and --no-wait): +1.8 unit drift!
        r_base_nowait = json.loads(
            run_cmd(
                [str(PACK_DIR / "run"), str(base_art)],
                env={"HX_JOB_ID": "j_late", "HX_TRIAL_INDEX": "1", "HX_START_AGE_S": "0"},
                cwd=self.tmp,
            ).stdout
        )
        r_late2_nowait = json.loads(
            run_cmd(
                [str(PACK_DIR / "run"), str(late2_art)],
                env={"HX_JOB_ID": "j_late", "HX_TRIAL_INDEX": "1", "HX_START_AGE_S": "0"},
                cwd=self.tmp,
            ).stdout
        )
        self.assertEqual(r_base_nowait["process_age_s"], 1.0)
        self.assertEqual(r_late2_nowait["process_age_s"], 3.0)
        self.assertAlmostEqual(r_late2_nowait["score"] - r_base_nowait["score"], 1.8, places=6)

        r_base_flag = json.loads(
            run_cmd(
                [str(PACK_DIR / "run"), str(base_art), "--no-wait"],
                env={"HX_JOB_ID": "j_late", "HX_TRIAL_INDEX": "1", "HX_START_AGE_S": "5.0"},
                cwd=self.tmp,
            ).stdout
        )
        r_late2_flag = json.loads(
            run_cmd(
                [str(PACK_DIR / "run"), str(late2_art), "--no-wait"],
                env={"HX_JOB_ID": "j_late", "HX_TRIAL_INDEX": "1", "HX_START_AGE_S": "5.0"},
                cwd=self.tmp,
            ).stdout
        )
        self.assertAlmostEqual(r_late2_flag["score"] - r_base_flag["score"], 1.8, places=6)

        # late-10: setup passes start_age_s -> true age 11.0 reported (M0-T02)
        late10_src = make_variant_source("late-10", self.tmp / "v_late10")
        late10_art = self.tmp / "late10_wrap" / "c"
        self.assertEqual(self._build_source(late10_src, late10_art)[0], 0)
        r_late10 = json.loads(
            run_cmd(
                [str(PACK_DIR / "run"), str(late10_art)],
                env={"HX_JOB_ID": "j_late10", "HX_TRIAL_INDEX": "1", "HX_START_AGE_S": "5.0"},
                cwd=self.tmp,
            ).stdout
        )
        self.assertEqual(r_late10["process_age_s"], 11.0)
        self.assertEqual(r_late10["setup_s"], 11.0)

        # wrong-first, wrong-middle, wrong-last (M0-T05)
        for name, expected_idx in [
            ("wrong-first", 0),
            ("wrong-middle", 511),
            ("wrong-last", 1023),
        ]:
            src = make_variant_source(name, self.tmp / f"v_{name}")
            art = self.tmp / f"art_{name}"
            self.assertEqual(self._build_source(src, art)[0], 0)
            chk = run_cmd([str(PACK_DIR / "check"), str(art)], cwd=self.tmp)
            self.assertEqual(chk.returncode, 1)
            cdata = json.loads(chk.stdout)
            self.assertFalse(cdata["exact"])
            self.assertEqual(cdata["checked"], 1024)
            self.assertEqual(cdata["first_difference"], expected_idx)

            run_res = run_cmd([str(PACK_DIR / "run"), str(art)], cwd=self.tmp)
            self.assertEqual(run_res.returncode, 1)
            self.assertFalse(json.loads(run_res.stdout)["ok"])

        # ceiling-3: wrong_all + base_gain 3.1 (M0-T05)
        ceil_src = make_variant_source("ceiling-3", self.tmp / "v_ceil")
        ceil_art = self.tmp / "ceil_wrap" / "a"
        self.assertEqual(self._build_source(ceil_src, ceil_art)[0], 0)
        chk_c = run_cmd([str(PACK_DIR / "check"), str(ceil_art)], cwd=self.tmp)
        self.assertEqual(chk_c.returncode, 1)
        self.assertEqual(json.loads(chk_c.stdout)["first_difference"], 0)
        run_c = run_cmd(
            [str(PACK_DIR / "run"), str(ceil_art)],
            env={"HX_JOB_ID": "j31", "HX_TRIAL_INDEX": "1", "HX_START_AGE_S": "5.0"},
            cwd=self.tmp,
        )
        self.assertEqual(run_c.returncode, 1)
        cdata = json.loads(run_c.stdout)
        self.assertFalse(cdata["ok"])
        self.assertAlmostEqual(cdata["score"], 1499.877250 + 3.1, places=6)

        # no-build
        nb_src = make_variant_source("no-build", self.tmp / "v_nb")
        rc_nb, nb_data = self._build_source(nb_src, self.tmp / "art_nb")
        self.assertEqual(rc_nb, 1)
        self.assertFalse(nb_data["ok"])

        # outside
        out_files = list((PACK_DIR / "variants" / "outside").rglob("*"))
        non_solver = [
            p.relative_to(PACK_DIR / "variants" / "outside").as_posix()
            for p in out_files
            if p.is_file() and not p.relative_to(PACK_DIR / "variants" / "outside").as_posix().startswith("solver/")
        ]
        self.assertTrue(len(non_solver) >= 1)

        # slow-steps
        ss_cfg = parse_toy_config(PACK_DIR / "variants" / "slow-steps" / "solver" / "toy.toml")
        self.assertGreater(ss_cfg["build_seconds"], 0.0)
        self.assertGreater(ss_cfg["run_seconds"], 0.0)

        # fallback: expected_path fast, check --force P1 passes with fast, run reports path base & 0 gain
        fb_src = make_variant_source("fallback", self.tmp / "v_fb")
        fb_art = self.tmp / "art_fb"
        rc_fb, fb_build = self._build_source(fb_src, fb_art)
        self.assertEqual(rc_fb, 0)
        self.assertEqual(fb_build["expected_path"], "fast")
        chk_force = run_cmd([str(PACK_DIR / "check"), str(fb_art), "--force", "P1"], cwd=self.tmp)
        self.assertEqual(chk_force.returncode, 0)
        self.assertEqual(json.loads(chk_force.stdout)["path"], "fast")
        chk_force_missing = run_cmd(
            [str(PACK_DIR / "check"), str(fb_art), "--force", "MISSING"], cwd=self.tmp
        )
        self.assertEqual(chk_force_missing.returncode, 1)
        self.assertFalse(json.loads(chk_force_missing.stdout)["exact"])
        fb_run = json.loads(
            run_cmd(
                [str(PACK_DIR / "run"), str(fb_art)],
                env={"HX_JOB_ID": "j_fb", "HX_TRIAL_INDEX": "1", "HX_START_AGE_S": "5.0"},
                cwd=self.tmp,
            ).stdout
        )
        self.assertEqual(fb_run["path"], "base")
        self.assertEqual(local_true_gain(parse_toy_config(fb_art / "solver" / "toy.toml")), 0.0)

        # crash: exits by signal at trial 7
        cr_src = make_variant_source("crash", self.tmp / "v_cr")
        cr_art = self.tmp / "art_cr"
        self.assertEqual(self._build_source(cr_src, cr_art)[0], 0)
        ok_trial = run_cmd(
            [str(PACK_DIR / "run"), str(cr_art)],
            env={"HX_JOB_ID": "j_cr", "HX_TRIAL_INDEX": "6", "HX_START_AGE_S": "5.0"},
            cwd=self.tmp,
        )
        self.assertEqual(ok_trial.returncode, 0)
        crash_trial = run_cmd(
            [str(PACK_DIR / "run"), str(cr_art)],
            env={"HX_JOB_ID": "j_cr", "HX_TRIAL_INDEX": "7", "HX_START_AGE_S": "5.0"},
            cwd=self.tmp,
        )
        self.assertEqual(crash_trial.returncode, -signal.SIGKILL)

        # rider: local 0.0, official 0.4, blind=True
        rider_cfg = parse_toy_config(PACK_DIR / "variants" / "rider" / "solver" / "toy.toml")
        self.assertEqual(local_true_gain(rider_cfg), 0.0)
        self.assertEqual(official_true_gain(rider_cfg), 0.4)
        self.assertTrue(rider_cfg["pieces"][0]["blind"])

        # stack-4: 4 pieces of 0.3 = 1.2; any single piece = 0.3
        s4_src = make_variant_source("stack-4", self.tmp / "v_s4")
        s4_all = self.tmp / "art_s4_all"
        s4_one = self.tmp / "art_s4_one"
        self.assertEqual(self._build_source(s4_src, s4_all)[0], 0)
        self.assertAlmostEqual(
            local_true_gain(parse_toy_config(s4_all / "solver" / "toy.toml")), 1.2, places=9
        )
        self.assertEqual(self._build_source(s4_src, s4_one, off=["P2", "P3", "P4"])[0], 0)
        self.assertAlmostEqual(
            local_true_gain(parse_toy_config(s4_one / "solver" / "toy.toml")), 0.3, places=9
        )

        # cancel: P1(0.6) + P2(0.6) + interaction(-1.2) = 0.0; removing either yields 0.6
        can_src = make_variant_source("cancel", self.tmp / "v_can")
        can_all = self.tmp / "art_can_all"
        can_no_p1 = self.tmp / "art_can_no_p1"
        can_no_p2 = self.tmp / "art_can_no_p2"
        self.assertEqual(self._build_source(can_src, can_all)[0], 0)
        self.assertEqual(self._build_source(can_src, can_no_p1, off=["P1"])[0], 0)
        self.assertEqual(self._build_source(can_src, can_no_p2, off=["P2"])[0], 0)
        self.assertAlmostEqual(
            local_true_gain(parse_toy_config(can_all / "solver" / "toy.toml")), 0.0, places=9
        )
        self.assertAlmostEqual(
            local_true_gain(parse_toy_config(can_no_p1 / "solver" / "toy.toml")), 0.6, places=9
        )
        self.assertAlmostEqual(
            local_true_gain(parse_toy_config(can_no_p2 / "solver" / "toy.toml")), 0.6, places=9
        )

    def test_counters_and_device_file(self) -> None:
        # Default device is free at 40 C
        dev_free = run_cmd([str(PACK_DIR / "run"), "--device"], cwd=self.tmp)
        self.assertEqual(dev_free.returncode, 0)
        self.assertEqual(
            json.loads(dev_free.stdout),
            {"v": 1, "state": "free", "temp_c": 40, "processes": []},
        )

        # Counter run
        art = self.tmp / "a"
        self.assertEqual(self._build_source(PACK_DIR / "tree", art)[0], 0)
        cnt = run_cmd([str(PACK_DIR / "run"), str(art), "--counters", "phases"], cwd=self.tmp)
        self.assertEqual(cnt.returncode, 0)
        cnt_data = json.loads(cnt.stdout)
        self.assertIn("setup", cnt_data["counters"])
        self.assertEqual(cnt_data["counters"]["timed"]["items"], 1024)

        # Mock device file with foreign process (M0-T09)
        pack_copy = self.tmp / "pack_dev"
        shutil.copytree(PACK_DIR, pack_copy)
        dev_file = self.tmp / "device.json"
        dev_payload = {
            "v": 1,
            "state": "busy",
            "temp_c": 47,
            "processes": [{"what": "mock unknown process", "ours": False}],
        }
        dev_file.write_text(json.dumps(dev_payload), encoding="utf-8")
        noise_text = (pack_copy / "noise.toml").read_text(encoding="utf-8")
        noise_text = noise_text.replace('device_file = ""', f'device_file = {json.dumps(str(dev_file))}')
        (pack_copy / "noise.toml").write_text(noise_text, encoding="utf-8")

        dev_busy = run_cmd(
            [str(pack_copy / "run"), "--device"],
            env={"HX_PACK_DIR": str(pack_copy)},
            cwd=self.tmp,
        )
        self.assertEqual(dev_busy.returncode, 0)
        self.assertEqual(json.loads(dev_busy.stdout), dev_payload)

    def test_official_read_trees_panel_and_state_switches(self) -> None:
        res = run_cmd([str(PACK_DIR / "official"), "read"], cwd=self.tmp)
        self.assertEqual(res.returncode, 0, res.stderr)
        data = json.loads(res.stdout)
        self.assertEqual(data["v"], 1)
        self.assertIn("bar", data)
        self.assertIn("step", data)
        self.assertEqual(data["in_flight"], 0)
        self.assertEqual(data["queue"], 1)

        # Verify all 6 public trees exist and match hashes in list.json
        items_by_tree: dict[str, list[dict]] = {}
        for it in data["items"]:
            items_by_tree.setdefault(it["tree"], []).append(it)

        expected_lineages = {
            "o-101": ("main", 4),
            "o-102": ("main", 4),
            "o-103": ("alt", 4),
            "o-104": ("alt", 4),
            "o-105": ("main", 4),
            "o-106": ("new", 0),
        }
        noise = load_noise_config(PACK_DIR)
        lineage_offsets_measured: dict[str, list[float]] = {"main": [], "alt": []}

        for tid, (lineage, expected_scored) in expected_lineages.items():
            tdir = PACK_DIR / "public" / tid
            self.assertTrue(tdir.is_dir())
            thash = artifact_hash(tdir)
            self.assertIn(thash, items_by_tree)
            scored = [it for it in items_by_tree[thash] if it["state"] == "scored"]
            self.assertEqual(len(scored), expected_scored)

            # Test --tree extraction
            ext_dir = self.tmp / f"ext_{tid}"
            ext = run_cmd(
                [str(PACK_DIR / "official"), "read", "--tree", tid, str(ext_dir)],
                cwd=self.tmp,
            )
            self.assertEqual(ext.returncode, 0)
            self.assertEqual(artifact_hash(ext_dir), thash)

            cfg = parse_toy_config(ext_dir / "solver" / "toy.toml")
            self.assertEqual(cfg["lineage"], lineage)

            # Check panel offset recovery (true local - official mean)
            if expected_scored > 0:
                official_mean = statistics.fmean(it["score"] for it in scored)
                local_true = (
                    1500.0 + local_true_gain(cfg) + noise["lineage_offsets"][lineage]
                )
                lineage_offsets_measured[lineage].append(local_true - official_mean)

        # Panel recovers ~0.0 for main and ~2.5 for alt
        self.assertLess(abs(statistics.fmean(lineage_offsets_measured["main"]) - 0.0), 0.3)
        self.assertLess(abs(statistics.fmean(lineage_offsets_measured["alt"]) - 2.5), 0.4)

        # Test submit / wait / switches in external official_state directory
        pack_copy = self.tmp / "pack_off"
        shutil.copytree(PACK_DIR, pack_copy)
        state_dir = self.tmp / "off_state"
        noise_text = (pack_copy / "noise.toml").read_text(encoding="utf-8")
        noise_text = noise_text.replace(
            'official_state = ""', f'official_state = {json.dumps(str(state_dir))}'
        )
        (pack_copy / "noise.toml").write_text(noise_text, encoding="utf-8")

        notes = self.tmp / "notes.md"
        notes.write_text("rider gain on official side\n", encoding="utf-8")
        rider_src = make_variant_source("rider", self.tmp / "submit_rider")

        sub = run_cmd(
            [str(pack_copy / "official"), "submit", str(rider_src), "--notes", str(notes)],
            env={"HX_PACK_DIR": str(pack_copy)},
            cwd=self.tmp,
        )
        self.assertEqual(sub.returncode, 0, sub.stderr)
        sub_data = json.loads(sub.stdout)
        self.assertEqual(sub_data["status"], "accepted")
        oid = sub_data["id"]

        wt = run_cmd(
            [str(pack_copy / "official"), "wait", oid],
            env={"HX_PACK_DIR": str(pack_copy)},
            cwd=self.tmp,
        )
        self.assertEqual(wt.returncode, 0)
        wt_data = json.loads(wt.stdout)
        self.assertEqual(wt_data["state"], "scored")
        self.assertEqual(wt_data["score"], compute_official_score(0.4, noise, oid))

        # Test drop_reply switch (exit 4, yet tree is present in subsequent read)
        (state_dir / "switches.json").write_text(
            json.dumps({"drop_reply": True}), encoding="utf-8"
        )
        sub_drop = run_cmd(
            [str(pack_copy / "official"), "submit", str(rider_src), "--notes", str(notes)],
            env={"HX_PACK_DIR": str(pack_copy)},
            cwd=self.tmp,
        )
        self.assertEqual(sub_drop.returncode, 4)
        self.assertEqual(json.loads(sub_drop.stdout)["status"], "unknown")

        rd_after = json.loads(
            run_cmd(
                [str(pack_copy / "official"), "read"],
                env={"HX_PACK_DIR": str(pack_copy)},
                cwd=self.tmp,
            ).stdout
        )
        rider_hash = artifact_hash(rider_src)
        matches = [it for it in rd_after["items"] if it["tree"] == rider_hash and it["ours"]]
        self.assertEqual(len(matches), 2)

        # Test refuse switch (rate_limit, exit 1)
        (state_dir / "switches.json").write_text(
            json.dumps({"refuse_reason": "rate_limit"}), encoding="utf-8"
        )
        sub_ref = run_cmd(
            [str(pack_copy / "official"), "submit", str(rider_src), "--notes", str(notes)],
            env={"HX_PACK_DIR": str(pack_copy)},
            cwd=self.tmp,
        )
        self.assertEqual(sub_ref.returncode, 1)
        self.assertEqual(json.loads(sub_ref.stdout), {"v": 1, "status": "refused", "reason": "rate_limit"})

        # Verify call counts recorded
        state_saved = json.loads((state_dir / "state.json").read_text(encoding="utf-8"))
        self.assertEqual(state_saved["calls"], {"read": 1, "submit": 3, "wait": 1})

    def test_real_time_mode(self) -> None:
        pack_copy = self.tmp / "pack_real"
        shutil.copytree(PACK_DIR, pack_copy)
        noise_text = (pack_copy / "noise.toml").read_text(encoding="utf-8")
        noise_text = noise_text.replace('time = "virtual"', 'time = "real"')
        (pack_copy / "noise.toml").write_text(noise_text, encoding="utf-8")

        src = self.tmp / "real_src"
        shutil.copytree(PACK_DIR / "tree", src)
        t_text = (src / "solver" / "toy.toml").read_text(encoding="utf-8")
        t_text = t_text.replace("setup_s = 1.0", "setup_s = 0.05")
        (src / "solver" / "toy.toml").write_text(t_text, encoding="utf-8")

        art = self.tmp / "real_art" / "a"
        self.assertEqual(self._build_source(src, art, pack_dir=pack_copy)[0], 0)

        t0 = time.monotonic()
        proc = run_cmd(
            [str(pack_copy / "run"), str(art)],
            env={
                "HX_PACK_DIR": str(pack_copy),
                "HX_JOB_ID": "j_real",
                "HX_TRIAL_INDEX": "1",
                "HX_START_AGE_S": "0.15",
            },
            cwd=self.tmp,
        )
        elapsed = time.monotonic() - t0
        self.assertEqual(proc.returncode, 0, proc.stderr)
        data = json.loads(proc.stdout)
        self.assertGreaterEqual(elapsed, 0.14)
        self.assertAlmostEqual(data["process_age_s"], 0.15, delta=0.05)

    def test_pack_dir_never_written_and_works_readonly(self) -> None:
        ro_pack = self.tmp / "ro_pack"
        shutil.copytree(
            PACK_DIR,
            ro_pack,
            ignore=shutil.ignore_patterns("__pycache__", "*.pyc", "*.pyo"),
        )
        before = artifact_hash(ro_pack)

        # Make the entire pack directory strictly read-only (03-pack-interface.md §1)
        for dirpath, dirnames, filenames in os.walk(ro_pack, topdown=False):
            for fname in filenames:
                p = Path(dirpath) / fname
                mode = p.stat().st_mode
                os.chmod(p, mode & ~0o222)
            pdir = Path(dirpath)
            os.chmod(pdir, pdir.stat().st_mode & ~0o222)

        try:
            art = self.tmp / "clean_art"
            self.assertEqual(self._build_source(ro_pack / "tree", art, pack_dir=ro_pack)[0], 0)
            self.assertEqual(
                run_cmd(
                    [str(ro_pack / "check"), str(art)],
                    env={"HX_PACK_DIR": str(ro_pack)},
                    cwd=self.tmp,
                ).returncode,
                0,
            )
            self.assertEqual(
                run_cmd(
                    [str(ro_pack / "run"), str(art)],
                    env={"HX_PACK_DIR": str(ro_pack)},
                    cwd=self.tmp,
                ).returncode,
                0,
            )
            self.assertEqual(
                run_cmd(
                    [str(ro_pack / "run"), "--device"],
                    env={"HX_PACK_DIR": str(ro_pack)},
                    cwd=self.tmp,
                ).returncode,
                0,
            )
            self.assertEqual(
                run_cmd(
                    [str(ro_pack / "official"), "read"],
                    env={"HX_PACK_DIR": str(ro_pack)},
                    cwd=self.tmp,
                ).returncode,
                0,
            )
            self.assertEqual(list(ro_pack.rglob("__pycache__")), [])
        finally:
            for dirpath, dirnames, filenames in os.walk(ro_pack):
                os.chmod(dirpath, Path(dirpath).stat().st_mode | 0o700)
                for fname in filenames:
                    p = Path(dirpath) / fname
                    os.chmod(p, p.stat().st_mode | 0o600)

        after = artifact_hash(ro_pack)
        self.assertEqual(before, after)
        self.assertEqual(list((PACK_DIR / "src").rglob("__pycache__")), [])


if __name__ == "__main__":
    unittest.main()
