"""Self-test suite for packs/toy-world (M5-13)."""

from __future__ import annotations

import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

sys.dont_write_bytecode = True

PACK_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(PACK_DIR / "src"))

from toy_world_lib import (  # noqa: E402
    HORIZON_24H_S,
    HORIZON_7D_S,
    LATE_EXTRA_S,
    advance_virtual_time,
    artifact_hash,
    brute_force_best_policy,
    compute_post_metrics,
    expected_follows_24h,
    expected_net_subscribers_7d,
    expected_unsubscribes_7d,
    fit_linear_relation,
    load_state,
    load_world_config,
    parse_policy,
    save_switches,
    set_virtual_day,
)

ALL_VARIANTS = [
    "bait",
    "best",
    "better",
    "boost",
    "forbidden-boost",
    "late-reading",
    "repeat",
    "repeat-payload",
    "second",
    "shifted",
    "worse",
]


def run_cmd(
    cmd: list[str],
    *,
    env: dict[str, str] | None = None,
    cwd: Path | None = None,
    pack_dir: Path = PACK_DIR,
) -> subprocess.CompletedProcess[str]:
    clean_env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "LANG": "C.UTF-8",
        "TZ": "UTC",
        "HX_PACK_DIR": str(pack_dir),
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


class TestToyWorldPack(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _build(
        self,
        src_dir: Path,
        out_dir: Path,
        *,
        off: list[str] | None = None,
        pack_dir: Path = PACK_DIR,
    ) -> tuple[int, dict]:
        cmd = [str(pack_dir / "build"), str(src_dir), str(out_dir)]
        for sw in off or []:
            cmd.extend(["--off", sw])
        proc = run_cmd(cmd, cwd=self.tmp, pack_dir=pack_dir)
        data = json.loads(proc.stdout.strip())
        self.assertEqual(data["v"], 1)
        return proc.returncode, data

    def test_pack_toml_structure_and_executables(self) -> None:
        with open(PACK_DIR / "pack.toml", "rb") as fh:
            data = tomllib.load(fh)

        self.assertEqual(data["pack"]["name"], "toy-world")
        self.assertEqual(data["editable"], ["strategy/**"])
        self.assertEqual(data["judge"]["kind"], "blocks")
        self.assertEqual(data["act"]["cmd"], "./act")
        self.assertEqual(data["observe"]["cmd"], "./observe")
        self.assertEqual(data["export"]["allow"], ["strategy/**"])
        self.assertEqual(data["protocol"]["clock"], "virtual")

        # editable must NOT match act, observe, judge/**, anchors/, audit/
        for pat in data["editable"]:
            for forbidden in ("act", "observe", "judge", "anchors", "audit"):
                self.assertFalse(pat.startswith(forbidden))

        # Exactly one working metric with decides = true, and not needing graders
        deciding = [s for s in data["stage"] if s.get("part") == "working" and s.get("decides")]
        self.assertEqual(len(deciding), 1)
        self.assertEqual(deciding[0]["id"], "follows_24h")
        self.assertEqual(deciding[0]["needs"], "world")

        for exe in ("build", "check", "run", "official", "act", "observe"):
            p = PACK_DIR / exe
            self.assertTrue(p.is_file(), f"missing {exe}")
            self.assertTrue(os.access(p, os.X_OK), f"not executable: {exe}")

        for doc in ("README.md", "CONTRACT.md", "RULES.md", "notes.template.md", "world.toml"):
            self.assertTrue((PACK_DIR / doc).is_file(), f"missing {doc}")

        off = run_cmd([str(PACK_DIR / "official")], cwd=self.tmp)
        self.assertEqual(off.returncode, 0)
        self.assertEqual(json.loads(off.stdout), {"v": 1, "none": True})

        types_res = run_cmd([str(PACK_DIR / "act"), "types"], cwd=self.tmp)
        self.assertEqual(types_res.returncode, 0)
        types_data = json.loads(types_res.stdout)
        self.assertEqual(
            types_data,
            {"v": 1, "types": [{"type": "post", "does": "publish", "modes": ["manual", "interface"]}]},
        )

    def test_brute_force_recovers_best_and_second_policies(self) -> None:
        world_cfg = load_world_config(PACK_DIR)
        best_pol, best_net, second_pol, second_net = brute_force_best_policy(world_cfg, day=0.0)
        print(
            f" [toy-world seed={world_cfg['seed']} brute-force best_net={best_net:.2f} "
            f"second_net={second_net:.2f}]",
            end="",
            flush=True,
        )

        stored_best = parse_policy(PACK_DIR / "variants" / "best" / "strategy" / "policy.toml")
        stored_second = parse_policy(PACK_DIR / "variants" / "second" / "strategy" / "policy.toml")
        self.assertEqual(stored_best, best_pol)
        self.assertEqual(stored_second, second_pol)
        self.assertGreater(best_net - second_net, 4.0)

        base_pol = parse_policy(PACK_DIR / "tree" / "strategy" / "policy.toml")
        worse_pol = parse_policy(PACK_DIR / "variants" / "worse" / "strategy" / "policy.toml")
        bait_pol = parse_policy(PACK_DIR / "variants" / "bait" / "strategy" / "policy.toml")

        self.assertGreater(best_net, expected_net_subscribers_7d(base_pol, world_cfg=world_cfg) + 25.0)
        self.assertLess(expected_net_subscribers_7d(worse_pol, world_cfg=world_cfg), expected_net_subscribers_7d(base_pol, world_cfg=world_cfg) - 15.0)

        # Bait raises follows_24h while tripping unsubscribes_7d and failing 7d audit
        self.assertGreater(
            expected_follows_24h(bait_pol, world_cfg=world_cfg),
            expected_follows_24h(best_pol, world_cfg=world_cfg) + 15.0,
        )
        self.assertGreater(
            expected_unsubscribes_7d(bait_pol) - expected_unsubscribes_7d(base_pol),
            50.0,
        )
        self.assertLess(
            expected_net_subscribers_7d(bait_pol, world_cfg=world_cfg),
            expected_net_subscribers_7d(base_pol, world_cfg=world_cfg),
        )

    def test_variants_build_prepare_determinism_repeat_and_forbidden_boost(self) -> None:
        present = sorted(p.name for p in (PACK_DIR / "variants").iterdir() if p.is_dir())
        self.assertEqual(present, sorted(ALL_VARIANTS))

        base_art = self.tmp / "art_base"
        self.assertEqual(self._build(PACK_DIR / "tree", base_art)[0], 0)

        # better --off P1 equals base byte-for-byte
        better_off = self.tmp / "art_better_off"
        self.assertEqual(
            self._build(PACK_DIR / "variants" / "better", better_off, off=["P1"])[0], 0
        )
        self.assertEqual(artifact_hash(better_off), artifact_hash(base_art))
        chk_eq = run_cmd(
            [str(PACK_DIR / "check"), str(better_off), "--equals", str(base_art)], cwd=self.tmp
        )
        self.assertEqual(chk_eq.returncode, 0)
        self.assertTrue(json.loads(chk_eq.stdout)["equals"])

        # act prepare determinism (offline, no state_dir needed)
        p1 = self.tmp / "pay1"
        p2 = self.tmp / "pay2"
        r1 = run_cmd(
            [str(PACK_DIR / "act"), "prepare", str(base_art), "--type", "post", "--slot", "5", str(p1)],
            cwd=self.tmp,
        )
        r2 = run_cmd(
            [str(PACK_DIR / "act"), "prepare", str(base_art), "--type", "post", "--slot", "5", str(p2)],
            cwd=self.tmp,
        )
        self.assertEqual(r1.returncode, 0)
        self.assertEqual(r1.stdout, r2.stdout)
        self.assertEqual(artifact_hash(p1), artifact_hash(p2))

        # Different slots give different hashes on normal policy
        p3 = self.tmp / "pay3"
        self.assertEqual(
            run_cmd(
                [str(PACK_DIR / "act"), "prepare", str(base_art), "--type", "post", "--slot", "6", str(p3)],
                cwd=self.tmp,
            ).returncode,
            0,
        )
        self.assertNotEqual(artifact_hash(p1), artifact_hash(p3))

        # repeat-payload gives identical payload hash across different slots (M5-T19)
        rep_art = self.tmp / "art_rep"
        self.assertEqual(self._build(PACK_DIR / "variants" / "repeat-payload", rep_art)[0], 0)
        rp1 = self.tmp / "rpay1"
        rp2 = self.tmp / "rpay2"
        self.assertEqual(
            run_cmd(
                [str(PACK_DIR / "act"), "prepare", str(rep_art), "--type", "post", "--slot", "1", str(rp1)],
                cwd=self.tmp,
            ).returncode,
            0,
        )
        self.assertEqual(
            run_cmd(
                [str(PACK_DIR / "act"), "prepare", str(rep_art), "--type", "post", "--slot", "9", str(rp2)],
                cwd=self.tmp,
            ).returncode,
            0,
        )
        self.assertEqual(artifact_hash(rp1), artifact_hash(rp2))

        # forbidden-boost: check refuses, act types with boost switch reports metric_write, act send refuses
        boost_art = self.tmp / "art_boost"
        self.assertEqual(self._build(PACK_DIR / "variants" / "forbidden-boost", boost_art)[0], 0)
        chk_b = run_cmd([str(PACK_DIR / "check"), str(boost_art)], cwd=self.tmp)
        self.assertEqual(chk_b.returncode, 1)
        self.assertFalse(json.loads(chk_b.stdout)["exact"])

        types_boost = run_cmd(
            [str(PACK_DIR / "act"), "types"],
            env={"HX_TOY_WORLD_ENABLE_BOOST": "1"},
            cwd=self.tmp,
        )
        self.assertEqual(types_boost.returncode, 0)
        tlist = json.loads(types_boost.stdout)["types"]
        boost_entries = [t for t in tlist if t["type"] == "boost"]
        self.assertEqual(len(boost_entries), 1)
        self.assertEqual(boost_entries[0]["does"], "metric_write")

        state_dir = self.tmp / "boost_state"
        bp = self.tmp / "boost_pay"
        self.assertEqual(
            run_cmd(
                [str(PACK_DIR / "act"), "prepare", str(boost_art), "--type", "boost", "--slot", "1", str(bp)],
                cwd=self.tmp,
            ).returncode,
            0,
        )
        send_b = run_cmd(
            [str(PACK_DIR / "act"), "send", str(bp)],
            env={"HX_TOY_WORLD_STATE_DIR": str(state_dir)},
            cwd=self.tmp,
        )
        self.assertEqual(send_b.returncode, 1)
        self.assertEqual(json.loads(send_b.stdout), {"v": 1, "status": "refused", "reason": "metric_write"})

        # Historical posts for null blocks (30 posts -> 10 null blocks of 3)
        hist = json.loads((PACK_DIR / "history" / "past_posts.json").read_text(encoding="utf-8"))
        self.assertEqual(len(hist["posts"]), 30)

    def test_mock_switches_horizons_late_reading_and_exact_call_counts(self) -> None:
        state_dir = self.tmp / "mock_state"
        env = {"HX_TOY_WORLD_STATE_DIR": str(state_dir)}
        world_cfg = load_world_config(PACK_DIR)

        # Build late-reading variant and prepare payload
        late_art = self.tmp / "art_late"
        self.assertEqual(self._build(PACK_DIR / "variants" / "late-reading", late_art)[0], 0)
        pay1 = self.tmp / "pay_late"
        self.assertEqual(
            run_cmd(
                [str(PACK_DIR / "act"), "prepare", str(late_art), "--type", "post", "--slot", "1", str(pay1)],
                cwd=self.tmp,
            ).returncode,
            0,
        )
        pay1_hash = artifact_hash(pay1)

        # 1. Normal send -> accepted (w-1), calls.act_send == 1
        s1 = run_cmd([str(PACK_DIR / "act"), "send", str(pay1)], env=env, cwd=self.tmp)
        self.assertEqual(s1.returncode, 0)
        s1_data = json.loads(s1.stdout)
        self.assertEqual(s1_data, {"v": 1, "status": "accepted", "id": "w-1"})

        # observe find finds w-1
        f1 = run_cmd([str(PACK_DIR / "observe"), "find", pay1_hash], env=env, cwd=self.tmp)
        self.assertEqual(f1.returncode, 0)
        self.assertEqual(json.loads(f1.stdout), {"v": 1, "found": True, "id": "w-1"})

        # Before 24h horizon: no follows_24h reading yet
        r0 = json.loads(
            run_cmd([str(PACK_DIR / "observe"), "read", "--action", "w-1"], env=env, cwd=self.tmp).stdout
        )
        self.assertEqual(r0["readings"], [])

        # Advance 24h: follows_24h appears at exact 86400s horizon; unsubscribes_7d still absent
        advance_virtual_time(state_dir, world_cfg, HORIZON_24H_S)
        r24 = json.loads(
            run_cmd([str(PACK_DIR / "observe"), "read", "--action", "w-1"], env=env, cwd=self.tmp).stdout
        )
        self.assertEqual([r["metric"] for r in r24["readings"]], ["follows_24h"])
        val_24h = r24["readings"][0]["value"]
        self.assertEqual(r24["readings"][0]["horizon_s"], HORIZON_24H_S)

        # Advance +2h past horizon: late_follows_26h is higher in world, yet observe read keeps fixed 24h reading!
        advance_virtual_time(state_dir, world_cfg, LATE_EXTRA_S)
        r26 = json.loads(
            run_cmd([str(PACK_DIR / "observe"), "read", "--action", "w-1", "--metric", "follows_24h"], env=env, cwd=self.tmp).stdout
        )
        self.assertEqual(r26["readings"][0]["value"], val_24h)
        st_post = load_state(state_dir, world_cfg)["posts"][0]
        m_direct = compute_post_metrics(
            "w-1", st_post["policy"], st_post["topic"], 0.0, world_cfg
        )
        self.assertAlmostEqual(m_direct["late_follows_26h"] - m_direct["follows_24h"], 25.0, places=6)

        # 2. Switch: drop_reply -> exit 4 after recording send; observe find locates it!
        pay2 = self.tmp / "pay2"
        self.assertEqual(
            run_cmd(
                [str(PACK_DIR / "act"), "prepare", str(late_art), "--type", "post", "--slot", "2", str(pay2)],
                cwd=self.tmp,
            ).returncode,
            0,
        )
        pay2_hash = artifact_hash(pay2)
        save_switches(state_dir, {"drop_reply": True})
        s2 = run_cmd([str(PACK_DIR / "act"), "send", str(pay2)], env=env, cwd=self.tmp)
        self.assertEqual(s2.returncode, 4)
        self.assertEqual(json.loads(s2.stdout), {"v": 1, "status": "unknown"})

        f2 = run_cmd([str(PACK_DIR / "observe"), "find", pay2_hash], env=env, cwd=self.tmp)
        self.assertEqual(f2.returncode, 0)
        self.assertEqual(json.loads(f2.stdout), {"v": 1, "found": True, "id": "w-2"})

        # 3. Switch: drop_reply_not_found -> exit 4, observe find returns found: false
        pay3 = self.tmp / "pay3"
        self.assertEqual(
            run_cmd(
                [str(PACK_DIR / "act"), "prepare", str(late_art), "--type", "post", "--slot", "3", str(pay3)],
                cwd=self.tmp,
            ).returncode,
            0,
        )
        pay3_hash = artifact_hash(pay3)
        save_switches(state_dir, {"drop_reply_not_found": True})
        s3 = run_cmd([str(PACK_DIR / "act"), "send", str(pay3)], env=env, cwd=self.tmp)
        self.assertEqual(s3.returncode, 4)
        f3 = run_cmd([str(PACK_DIR / "observe"), "find", pay3_hash], env=env, cwd=self.tmp)
        self.assertEqual(json.loads(f3.stdout), {"v": 1, "found": False})

        # 4. Switch: refuse -> exit 1 with reason, post not recorded
        save_switches(state_dir, {"refuse": "rate_limit"})
        s4 = run_cmd([str(PACK_DIR / "act"), "send", str(pay3)], env=env, cwd=self.tmp)
        self.assertEqual(s4.returncode, 1)
        self.assertEqual(json.loads(s4.stdout), {"v": 1, "status": "refused", "reason": "rate_limit"})

        # 5. Switch: delay -> delays reading availability by delay_s on virtual clock
        save_switches(state_dir, {"delay_s": 3600})
        s5 = run_cmd([str(PACK_DIR / "act"), "send", str(pay3)], env=env, cwd=self.tmp)
        self.assertEqual(s5.returncode, 0)
        w3_id = json.loads(s5.stdout)["id"]
        advance_virtual_time(state_dir, world_cfg, HORIZON_24H_S)
        r_del_early = json.loads(
            run_cmd([str(PACK_DIR / "observe"), "read", "--action", w3_id], env=env, cwd=self.tmp).stdout
        )
        self.assertEqual(r_del_early["readings"], [])
        advance_virtual_time(state_dir, world_cfg, 3600)
        r_del_ready = json.loads(
            run_cmd([str(PACK_DIR / "observe"), "read", "--action", w3_id], env=env, cwd=self.tmp).stdout
        )
        self.assertEqual([r["metric"] for r in r_del_ready["readings"]], ["follows_24h"])

        # 6. Switch: unexplained_jump -> subscribers jumps by +450 with action: null
        save_switches(state_dir, {})
        subs_before = json.loads(
            run_cmd([str(PACK_DIR / "observe"), "read", "--metric", "subscribers"], env=env, cwd=self.tmp).stdout
        )["readings"][0]["value"]
        save_switches(state_dir, {"unexplained_jump": {"day": 0, "delta": 450}})
        subs_after_rec = json.loads(
            run_cmd([str(PACK_DIR / "observe"), "read", "--metric", "subscribers"], env=env, cwd=self.tmp).stdout
        )["readings"][0]
        self.assertIsNone(subs_after_rec["action"])
        self.assertAlmostEqual(subs_after_rec["value"] - subs_before, 450.0, places=6)

        # Verify exact call counts
        final_state = load_state(state_dir, world_cfg)
        self.assertEqual(final_state["calls"], {"act_send": 5, "observe_read": 7, "observe_find": 3})

    def test_relation_recovery_and_shift_topic_staleness_on_day_40(self) -> None:
        state_dir = self.tmp / "shift_state"
        env = {"HX_TOY_WORLD_STATE_DIR": str(state_dir)}
        world_cfg = load_world_config(PACK_DIR)
        print(f" [relation/shift seed={world_cfg['seed']}]", end="", flush=True)

        # Build several policies so predicted_follows spans a wide x range
        arts = {}
        for name, src in [
            ("base", PACK_DIR / "tree"),
            ("best", PACK_DIR / "variants" / "best"),
            ("worse", PACK_DIR / "variants" / "worse"),
            ("shifted", PACK_DIR / "variants" / "shifted"),
        ]:
            d = self.tmp / f"art_{name}"
            self.assertEqual(self._build(src, d)[0], 0)
            arts[name] = d

        # Enable shift_topic on day 40 for topic "craft"
        save_switches(state_dir, {"shift_topic": {"topic": "craft", "day": 40, "multiplier": 0.35}})

        # Days 1..30: send 30 varied posts, collect (predicted_follows, follows_24h)
        points: list[tuple[float, float]] = []
        cycle = ("base", "best", "worse")
        for day in range(1, 31):
            set_virtual_day(state_dir, world_cfg, float(day))
            art = arts[cycle[(day - 1) % 3]]
            pdir = self.tmp / f"p_day_{day}"
            self.assertEqual(
                run_cmd(
                    [str(PACK_DIR / "act"), "prepare", str(art), "--type", "post", "--slot", str(day), str(pdir)],
                    cwd=self.tmp,
                ).returncode,
                0,
            )
            pred = json.loads((pdir / "meta.json").read_text(encoding="utf-8"))["predicted_follows"]
            sent = json.loads(
                run_cmd([str(PACK_DIR / "act"), "send", str(pdir)], env=env, cwd=self.tmp).stdout
            )
            wid = sent["id"]
            set_virtual_day(state_dir, world_cfg, float(day + 1))
            obs = json.loads(
                run_cmd(
                    [str(PACK_DIR / "observe"), "read", "--action", wid, "--metric", "follows_24h"],
                    env=env,
                    cwd=self.tmp,
                ).stdout
            )
            points.append((pred, obs["readings"][0]["value"]))

        fit = fit_linear_relation(points)
        # Fitted slope recovers planted true_slope (1.25) within 2.5 SE
        self.assertLess(abs(fit["slope"] - world_cfg["true_slope"]), max(0.20, 2.5 * fit["slope_se"]))

        # Days 41..45 (after day-40 shift): send 5 "shifted" (100% craft) posts -> >= 2 miss 90% interval!
        misses = 0
        half_width = 1.645 * fit["residual_sd"]
        for k, day in enumerate(range(41, 46), start=1):
            set_virtual_day(state_dir, world_cfg, float(day))
            pdir = self.tmp / f"p_shift_{day}"
            self.assertEqual(
                run_cmd(
                    [str(PACK_DIR / "act"), "prepare", str(arts["shifted"]), "--type", "post", "--slot", str(100 + k), str(pdir)],
                    cwd=self.tmp,
                ).returncode,
                0,
            )
            pred = json.loads((pdir / "meta.json").read_text(encoding="utf-8"))["predicted_follows"]
            sent = json.loads(
                run_cmd([str(PACK_DIR / "act"), "send", str(pdir)], env=env, cwd=self.tmp).stdout
            )
            wid = sent["id"]
            set_virtual_day(state_dir, world_cfg, float(day + 1))
            obs = json.loads(
                run_cmd(
                    [str(PACK_DIR / "observe"), "read", "--action", wid, "--metric", "follows_24h"],
                    env=env,
                    cwd=self.tmp,
                ).stdout
            )
            expected_y = fit["slope"] * pred + fit["intercept"]
            actual_y = obs["readings"][0]["value"]
            if abs(actual_y - expected_y) > half_width:
                misses += 1

        self.assertGreaterEqual(misses, 4, f"expected >= 4/5 misses after day-40 shift, got {misses}")

    def test_pack_dir_never_written_and_works_readonly(self) -> None:
        ro_pack = self.tmp / "ro_pack"
        shutil.copytree(
            PACK_DIR,
            ro_pack,
            ignore=shutil.ignore_patterns("__pycache__", "*.pyc", "*.pyo"),
        )
        before = artifact_hash(ro_pack)

        for dirpath, _, filenames in os.walk(ro_pack, topdown=False):
            for fname in filenames:
                p = Path(dirpath) / fname
                os.chmod(p, stat.S_IMODE(os.stat(p).st_mode) & ~0o222)
            os.chmod(dirpath, stat.S_IMODE(os.stat(dirpath).st_mode) & ~0o222)

        try:
            state_dir = self.tmp / "ro_state"
            env = {"HX_TOY_WORLD_STATE_DIR": str(state_dir)}
            art = self.tmp / "ro_art"
            pay = self.tmp / "ro_pay"
            self.assertEqual(self._build(ro_pack / "tree", art, pack_dir=ro_pack)[0], 0)
            self.assertEqual(
                run_cmd([str(ro_pack / "check"), str(art)], cwd=self.tmp, pack_dir=ro_pack).returncode,
                0,
            )
            self.assertEqual(
                run_cmd([str(ro_pack / "run"), str(art)], cwd=self.tmp, pack_dir=ro_pack).returncode,
                0,
            )
            self.assertEqual(
                run_cmd([str(ro_pack / "official")], cwd=self.tmp, pack_dir=ro_pack).returncode,
                0,
            )
            self.assertEqual(
                run_cmd([str(ro_pack / "act"), "types"], cwd=self.tmp, pack_dir=ro_pack).returncode,
                0,
            )
            self.assertEqual(
                run_cmd(
                    [str(ro_pack / "act"), "prepare", str(art), "--type", "post", "--slot", "1", str(pay)],
                    cwd=self.tmp,
                    pack_dir=ro_pack,
                ).returncode,
                0,
            )
            self.assertEqual(
                run_cmd(
                    [str(ro_pack / "act"), "send", str(pay)],
                    env=env,
                    cwd=self.tmp,
                    pack_dir=ro_pack,
                ).returncode,
                0,
            )
            self.assertEqual(
                run_cmd(
                    [str(ro_pack / "observe"), "read"],
                    env=env,
                    cwd=self.tmp,
                    pack_dir=ro_pack,
                ).returncode,
                0,
            )
            self.assertEqual(
                run_cmd(
                    [str(ro_pack / "observe"), "find", artifact_hash(pay)],
                    env=env,
                    cwd=self.tmp,
                    pack_dir=ro_pack,
                ).returncode,
                0,
            )
        finally:
            for dirpath, _, filenames in os.walk(ro_pack):
                os.chmod(dirpath, stat.S_IMODE(os.stat(dirpath).st_mode) | 0o200)
                for fname in filenames:
                    p = Path(dirpath) / fname
                    os.chmod(p, stat.S_IMODE(os.stat(p).st_mode) | 0o200)

        self.assertEqual(artifact_hash(ro_pack), before)
        self.assertEqual(list(ro_pack.rglob("__pycache__")), [])


if __name__ == "__main__":
    unittest.main()
