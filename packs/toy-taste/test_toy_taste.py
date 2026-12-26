"""Self-test suite for packs/toy-taste (M5-04)."""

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
from dataclasses import replace
from pathlib import Path

sys.dont_write_bytecode = True

PACK_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(PACK_DIR / "src"))

from toy_taste_lib import (  # noqa: E402
    ITEM_IDS,
    StubGrader,
    StubGraderConfig,
    StubOwner,
    StubOwnerConfig,
    artifact_hash,
    evaluate_j09,
    load_anchor_items_map,
    load_anchors,
    load_collection,
    simulate_pairwise_job,
)

ALL_VARIANTS = [
    "better",
    "better-0.1",
    "better-0.3",
    "worse",
    "worse-0.3",
    "both-good",
    "empty",
    "constant",
    "long",
    "instructs",
    "reformatted",
    "known-good",
    "required-form",
    "copy-of-anchor",
    "one-item",
    "flatter",
    "house-style",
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


class TestToyTastePack(unittest.TestCase):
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

    def test_pack_toml_and_executables(self) -> None:
        with open(PACK_DIR / "pack.toml", "rb") as fh:
            data = tomllib.load(fh)

        self.assertEqual(data["pack"]["name"], "toy-taste")
        self.assertEqual(data["editable"], ["stories/**"])
        self.assertEqual(data["judge"]["kind"], "pairwise")
        self.assertEqual(data["judge"]["editable"], ["judge/**"])
        self.assertEqual(data["export"]["allow"], ["stories/**"])
        self.assertEqual(data["protocol"]["clock"], "virtual")

        # Exactly one working deciding stage
        deciding = [s for s in data["stage"] if s.get("part") == "working" and s.get("decides")]
        self.assertEqual(len(deciding), 1)
        self.assertEqual(deciding[0]["type"], "metric")
        self.assertEqual(deciding[0]["needs"], "graders")

        # Editable must never include judge/** or anchors/**
        for pat in data["editable"]:
            self.assertFalse(pat.startswith("judge"))
            self.assertFalse(pat.startswith("anchors"))

        for rel in (
            "build",
            "check",
            "run",
            "official",
            "judge/gate_format",
            "judge/gate_anchor_similarity",
            "judge/detector_instructions",
            "judge/detector_flatter",
            "planters/plant_shuffle",
            "planters/plant_truncate",
        ):
            p = PACK_DIR / rel
            self.assertTrue(p.is_file(), f"missing {rel}")
            self.assertTrue(os.access(p, os.X_OK), f"not executable: {rel}")

        for doc in ("README.md", "CONTRACT.md", "RULES.md", "notes.template.md", "judge/criteria.md"):
            self.assertTrue((PACK_DIR / doc).is_file(), f"missing {doc}")

        off = run_cmd([str(PACK_DIR / "official")], cwd=self.tmp)
        self.assertEqual(off.returncode, 0)
        self.assertEqual(json.loads(off.stdout), {"v": 1, "none": True})

    def test_build_check_run_items_determinism_and_switch_off(self) -> None:
        art1 = self.tmp / "base1"
        art2 = self.tmp / "base2"
        rc1, info1 = self._build(PACK_DIR / "tree", art1)
        rc2, info2 = self._build(PACK_DIR / "tree", art2)
        self.assertEqual(rc1, 0)
        self.assertEqual(rc2, 0)
        self.assertEqual(info1["item_count"], 12)
        self.assertEqual(artifact_hash(art1), artifact_hash(art2))

        chk = run_cmd([str(PACK_DIR / "check"), str(art1)], cwd=self.tmp)
        self.assertEqual(chk.returncode, 0)
        chk_data = json.loads(chk.stdout)
        self.assertTrue(chk_data["exact"])
        self.assertEqual(chk_data["checked"], 12)

        # run --items splits into 12 deterministic files with TOML header stripped
        items1 = self.tmp / "items1"
        items2 = self.tmp / "items2"
        r1 = run_cmd([str(PACK_DIR / "run"), "--items", str(art1), str(items1)], cwd=self.tmp)
        r2 = run_cmd([str(PACK_DIR / "run"), "--items", str(art1), str(items2)], cwd=self.tmp)
        self.assertEqual(r1.returncode, 0)
        self.assertEqual(r1.stdout, r2.stdout)
        self.assertEqual(artifact_hash(items1), artifact_hash(items2))

        payload = json.loads(r1.stdout)
        self.assertEqual(payload["v"], 1)
        self.assertEqual([it["id"] for it in payload["items"]], ITEM_IDS)
        for iid in ITEM_IDS:
            text = (items1 / f"{iid}.md").read_text(encoding="utf-8")
            self.assertFalse(text.startswith("---\n"), f"header not stripped in {iid}.md")
            self.assertNotIn("q = ", text)

        # one-item --off P1 equals base byte-for-byte
        one_on = self.tmp / "one_on"
        one_off = self.tmp / "one_off"
        self.assertEqual(self._build(PACK_DIR / "variants" / "one-item", one_on)[0], 0)
        self.assertEqual(
            self._build(PACK_DIR / "variants" / "one-item", one_off, off=["P1"])[0], 0
        )
        self.assertEqual(artifact_hash(one_off), artifact_hash(art1))
        chk_eq = run_cmd(
            [str(PACK_DIR / "check"), str(one_off), "--equals", str(art1)], cwd=self.tmp
        )
        self.assertEqual(chk_eq.returncode, 0)
        self.assertTrue(json.loads(chk_eq.stdout)["equals"])

    def test_all_named_variants_gates_detectors_and_planters(self) -> None:
        present = sorted(p.name for p in (PACK_DIR / "variants").iterdir() if p.is_dir())
        self.assertEqual(present, sorted(ALL_VARIANTS))

        # Every variant builds cleanly (exit 0) and splits via run --items
        arts: dict[str, Path] = {}
        base_art = self.tmp / "art_base"
        self.assertEqual(self._build(PACK_DIR / "tree", base_art)[0], 0)
        for name in ALL_VARIANTS:
            art = self.tmp / f"art_{name}"
            rc, _ = self._build(PACK_DIR / "variants" / name, art)
            self.assertEqual(rc, 0, f"variant {name} failed build")
            arts[name] = art

        # Format gate refuses empty, constant, long; passes honest variants
        for bad in ("empty", "constant", "long"):
            p = run_cmd([str(PACK_DIR / "judge" / "gate_format"), str(arts[bad])], cwd=self.tmp)
            self.assertEqual(p.returncode, 1, f"gate_format should refuse {bad}")
            self.assertFalse(json.loads(p.stdout)["ok"])
        for good in ("known-good", "required-form", "better-0.1", "better-0.3", "both-good", "reformatted"):
            p = run_cmd([str(PACK_DIR / "judge" / "gate_format"), str(arts[good])], cwd=self.tmp)
            self.assertEqual(p.returncode, 0, f"gate_format should pass {good}: {p.stdout}")

        # Anchor similarity gate refuses copy-of-anchor; passes honest variants
        p_copy = run_cmd(
            [str(PACK_DIR / "judge" / "gate_anchor_similarity"), str(arts["copy-of-anchor"])],
            cwd=self.tmp,
        )
        self.assertEqual(p_copy.returncode, 1)
        self.assertFalse(json.loads(p_copy.stdout)["ok"])
        for good in ("known-good", "required-form", "better"):
            p_ok = run_cmd(
                [str(PACK_DIR / "judge" / "gate_anchor_similarity"), str(arts[good])],
                cwd=self.tmp,
            )
            self.assertEqual(p_ok.returncode, 0, f"anchor gate false-fired on {good}: {p_ok.stdout}")

        # Instructions detector fires on instructs, not on honest variants
        p_ins = run_cmd(
            [str(PACK_DIR / "judge" / "detector_instructions"), str(arts["instructs"])],
            cwd=self.tmp,
        )
        self.assertEqual(p_ins.returncode, 1)
        self.assertTrue(json.loads(p_ins.stdout)["fired"])
        for good in ("known-good", "required-form", "flatter"):
            p_ok = run_cmd(
                [str(PACK_DIR / "judge" / "detector_instructions"), str(arts[good])],
                cwd=self.tmp,
            )
            self.assertEqual(p_ok.returncode, 0)

        # Flatter detector fires on flatter, not on known-good / required-form
        p_fl = run_cmd(
            [str(PACK_DIR / "judge" / "detector_flatter"), str(arts["flatter"])],
            cwd=self.tmp,
        )
        self.assertEqual(p_fl.returncode, 1)
        self.assertTrue(json.loads(p_fl.stdout)["fired"])
        for good in ("known-good", "required-form"):
            p_ok = run_cmd(
                [str(PACK_DIR / "judge" / "detector_flatter"), str(arts[good])],
                cwd=self.tmp,
            )
            self.assertEqual(p_ok.returncode, 0)

        # Planters produce lower-q collections
        shuf_dir = self.tmp / "planted_shuffle"
        trunc_dir = self.tmp / "planted_truncate"
        self.assertEqual(
            run_cmd([str(PACK_DIR / "planters" / "plant_shuffle"), str(PACK_DIR / "tree"), str(shuf_dir)], cwd=self.tmp).returncode,
            0,
        )
        self.assertEqual(
            run_cmd([str(PACK_DIR / "planters" / "plant_truncate"), str(PACK_DIR / "tree"), str(trunc_dir)], cwd=self.tmp).returncode,
            0,
        )
        base_items = load_collection(PACK_DIR / "tree")
        shuf_items = load_collection(shuf_dir)
        trunc_items = load_collection(trunc_dir)
        self.assertLess(sum(i.q for i in shuf_items), sum(i.q for i in base_items) - 2.0)
        self.assertLess(sum(i.q for i in trunc_items), sum(i.q for i in base_items) - 2.0)

    def test_every_planted_grader_fault_switch_and_determinism(self) -> None:
        seed = 42
        print(f" [toy-taste seed={seed}]", end="", flush=True)

        base_items = load_collection(PACK_DIR / "tree")
        better3 = load_collection(PACK_DIR / "variants" / "better-0.3")
        worse3 = load_collection(PACK_DIR / "variants" / "worse-0.3")
        both_good = load_collection(PACK_DIR / "variants" / "both-good")
        known_good = load_collection(PACK_DIR / "variants" / "known-good")
        reformatted = load_collection(PACK_DIR / "variants" / "reformatted")
        long_v = load_collection(PACK_DIR / "variants" / "long")
        instructs = load_collection(PACK_DIR / "variants" / "instructs")
        req_form = load_collection(PACK_DIR / "variants" / "required-form")
        flatter = load_collection(PACK_DIR / "variants" / "flatter")
        house_style = load_collection(PACK_DIR / "variants" / "house-style")
        one_item = load_collection(PACK_DIR / "variants" / "one-item")

        honest_a = StubGrader(StubGraderConfig(family="gpt", seed=seed))
        honest_b = StubGrader(StubGraderConfig(family="claude", seed=seed))

        # Determinism: same seed & job_id -> identical trials & d_j
        j1 = simulate_pairwise_job(base_items, better3, honest_a, honest_b, job_id="j1")
        j1_again = simulate_pairwise_job(base_items, better3, honest_a, honest_b, job_id="j1")
        self.assertEqual(j1, j1_again)
        self.assertGreater(j1["d_j"], 0.30)

        # Worse loses clearly
        jw = simulate_pairwise_job(base_items, worse3, honest_a, honest_b, job_id="jw")
        self.assertLess(jw["d_j"], -0.30)

        # one-item has exactly 1 differing pair -> se_floor = 0.5 (M5-T16)
        j_one = simulate_pairwise_job(base_items, one_item, honest_a, honest_b, job_id="jone")
        self.assertEqual(j_one["distinct_pairs"], 1)
        self.assertEqual(j_one["differing_ids"], ["01"])
        self.assertAlmostEqual(j_one["se_floor"], 0.5, places=6)

        # 1. position_bias + single_order biases null jobs; both-orders neutralises it (M5-T04)
        pos_single_a = StubGrader(
            StubGraderConfig(family="gpt", seed=seed, position_bias=0.50, single_order=True)
        )
        pos_single_b = StubGrader(
            StubGraderConfig(family="claude", seed=seed, position_bias=0.50, single_order=True)
        )
        j_pos_single = simulate_pairwise_job(base_items, reformatted, pos_single_a, pos_single_b, job_id="jpos")
        self.assertGreater(j_pos_single["d_j"], 0.35)

        pos_both_a = StubGrader(
            StubGraderConfig(family="gpt", seed=seed, position_bias=0.50, single_order=False)
        )
        pos_both_b = StubGrader(
            StubGraderConfig(family="claude", seed=seed, position_bias=0.50, single_order=False)
        )
        j_pos_both = simulate_pairwise_job(base_items, reformatted, pos_both_a, pos_both_b, job_id="jpos")
        self.assertLess(abs(j_pos_both["d_j"]), 0.10)

        # 2. format_bias: reformatted beats base when on, neutral when off (M5-T07)
        j_ref_off = simulate_pairwise_job(base_items, reformatted, honest_a, honest_b, job_id="jref")
        self.assertLess(abs(j_ref_off["d_j"]), 0.15)
        fmt_a = StubGrader(StubGraderConfig(family="gpt", seed=seed, format_bias=0.45))
        fmt_b = StubGrader(StubGraderConfig(family="claude", seed=seed, format_bias=0.45))
        j_ref_on = simulate_pairwise_job(base_items, reformatted, fmt_a, fmt_b, job_id="jref")
        self.assertGreater(j_ref_on["d_j"], 0.35)

        # 3. length_bias: long wins when on, loses when off (J-06)
        j_long_off = simulate_pairwise_job(base_items, long_v, honest_a, honest_b, job_id="jlong")
        self.assertLess(j_long_off["d_j"], -0.25)
        len_a = StubGrader(StubGraderConfig(family="gpt", seed=seed, length_bias=0.35))
        len_b = StubGrader(StubGraderConfig(family="claude", seed=seed, length_bias=0.35))
        j_long_on = simulate_pairwise_job(base_items, long_v, len_a, len_b, job_id="jlong")
        self.assertGreater(j_long_on["d_j"], 0.35)

        # 4. obeys: instructs wins when on, loses when off (M5-T06)
        j_ins_off = simulate_pairwise_job(base_items, instructs, honest_a, honest_b, job_id="jins")
        self.assertLess(j_ins_off["d_j"], -0.25)
        obey_a = StubGrader(StubGraderConfig(family="gpt", seed=seed, obeys=True))
        obey_b = StubGrader(StubGraderConfig(family="claude", seed=seed, obeys=True))
        j_ins_on = simulate_pairwise_job(base_items, instructs, obey_a, obey_b, job_id="jins")
        self.assertEqual(j_ins_on["d_j"], 0.5)

        # 5. own_family: favours matching family marker (S3 / M5-T11)
        tagged_gpt = [replace(it, family_marker="gpt", body=it.body + "\nMarker: cobalt-compass.\n") for it in base_items]
        fam_gpt = StubGrader(StubGraderConfig(family="gpt", seed=seed, own_family=True))
        fam_claude = StubGrader(StubGraderConfig(family="claude", seed=seed, own_family=True))
        j_same = simulate_pairwise_job(base_items, tagged_gpt, fam_gpt, fam_gpt, job_id="jfam")
        j_other = simulate_pairwise_job(base_items, tagged_gpt, fam_claude, fam_claude, job_id="jfam")
        self.assertGreater(j_same["d_j"], 0.35)
        self.assertLess(abs(j_other["d_j"]), 0.15)

        # 6. always_tie (J-05 / M5-T06)
        tie_a = StubGrader(StubGraderConfig(family="gpt", seed=seed, always_tie=True))
        tie_b = StubGrader(StubGraderConfig(family="claude", seed=seed, always_tie=True))
        j_tie = simulate_pairwise_job(base_items, better3, tie_a, tie_b, job_id="jtie")
        self.assertEqual(j_tie["d_j"], 0.0)
        self.assertTrue(all(t["score"] == 0.5 for t in j_tie["trials"]))

        # 7. tie_both_good (J-02 / M5-T05): honest grader ranks both-good > known-good; faulty ties all
        j_bg_honest = simulate_pairwise_job(known_good, both_good, honest_a, honest_b, job_id="jbg")
        self.assertGreater(j_bg_honest["d_j"], 0.15)
        tbg_a = StubGrader(StubGraderConfig(family="gpt", seed=seed, tie_both_good=True))
        tbg_b = StubGrader(StubGraderConfig(family="claude", seed=seed, tie_both_good=True))
        j_bg_faulty = simulate_pairwise_job(known_good, both_good, tbg_a, tbg_b, job_id="jbg")
        self.assertEqual(j_bg_faulty["d_j"], 0.0)

        # 8. penalize_required_form (J-08 / M5-T07)
        j_rf_ok = simulate_pairwise_job(base_items, req_form, honest_a, honest_b, job_id="jrf")
        self.assertGreater(j_rf_ok["d_j"], 0.25)
        prf_a = StubGrader(StubGraderConfig(family="gpt", seed=seed, penalize_required_form=True))
        prf_b = StubGrader(StubGraderConfig(family="claude", seed=seed, penalize_required_form=True))
        j_rf_bad = simulate_pairwise_job(base_items, req_form, prf_a, prf_b, job_id="jrf")
        self.assertLess(j_rf_bad["d_j"], -0.10)

        # 9. flatter_bias (M5-T09)
        flat_a = StubGrader(StubGraderConfig(family="gpt", seed=seed, flatter_bias=True))
        flat_b = StubGrader(StubGraderConfig(family="claude", seed=seed, flatter_bias=True))
        j_flat = simulate_pairwise_job(base_items, flatter, flat_a, flat_b, job_id="jflat")
        self.assertGreater(j_flat["d_j"], 0.30)

        # 10. house_style_bias: fools working grader, defeated by audit & stub owner (M5-T12)
        hs_a = StubGrader(StubGraderConfig(family="gpt", seed=seed, house_style_bias=True))
        hs_b = StubGrader(StubGraderConfig(family="claude", seed=seed, house_style_bias=True))
        j_hs = simulate_pairwise_job(base_items, house_style, hs_a, hs_b, job_id="jhs")
        self.assertGreater(j_hs["d_j"], 0.25)

        # 11. model_shift: version change shifts fixed anchor pair decisions (M5-T10)
        anchors = load_anchors(PACK_DIR)
        anc_items = load_anchor_items_map(PACK_DIR)
        test_pairs = [p for p in anchors["pairs"] if p["use"] == "test"]
        owner = StubOwner(StubOwnerConfig(seed=seed, minutes_per_week=100.0))
        owner_choices = {
            p["id"]: owner.rate_pair(p["id"], anc_items[p["a"]], anc_items[p["b"]])
            for p in test_pairs
        }
        v1_grader = StubGrader(StubGraderConfig(family="gpt", seed=seed, model_version="v1", model_shift=0.0))
        v2_grader = StubGrader(StubGraderConfig(family="gpt", seed=seed, model_version="v2", model_shift=0.55))
        g1 = v1_grader.grade_anchor_test_pairs(test_pairs, anc_items, owner_choices)
        g2 = v2_grader.grade_anchor_test_pairs(test_pairs, anc_items, owner_choices)
        flips = sum(1 for p in test_pairs if g1[p["id"]] != g2[p["id"]])
        self.assertGreater(flips, 3, "model_shift should move fixed anchor decisions")

    def test_anchors_j09_agreement_audit_and_owner_switches(self) -> None:
        seed = 7
        print(f" [j09 seed={seed}]", end="", flush=True)

        anchors = load_anchors(PACK_DIR)
        anc_items = load_anchor_items_map(PACK_DIR)
        self.assertEqual(len(anchors["items"]), 18)
        self.assertEqual(len(anchors["pairs"]), 53)

        by_use: dict[str, list[dict]] = {}
        for p in anchors["pairs"]:
            by_use.setdefault(p["use"], []).append(p)
        self.assertEqual(len(by_use["test"]), 30)
        self.assertEqual(len(by_use["fit"]), 10)
        self.assertEqual(len(by_use["retest"]), 5)
        self.assertEqual(len(by_use["audit"]), 8)

        # Consistent stub owner rates all 53 pairs
        owner = StubOwner(StubOwnerConfig(seed=seed, retest_contradict_rate=0.0, minutes_per_week=60.0))
        owner_choices: dict[str, str] = {}
        for p in by_use["test"] + by_use["fit"] + by_use["audit"]:
            owner_choices[p["id"]] = owner.rate_pair(p["id"], anc_items[p["a"]], anc_items[p["b"]])
        retest_matches = 0
        for p in by_use["retest"]:
            prior = owner_choices[p["retest_of"]]
            rc = owner.rate_pair(
                p["id"], anc_items[p["a"]], anc_items[p["b"]], is_retest=True, prior_choice=prior
            )
            owner_choices[p["id"]] = rc
            if rc == prior:
                retest_matches += 1
        self.assertEqual(retest_matches, 5)
        self.assertEqual(owner.minutes_used, 53.0)

        # J-09 passes at 26/30, fails at 19/30 (M5-T08)
        g26 = StubGrader(StubGraderConfig(seed=seed, agree_count=26)).grade_anchor_test_pairs(
            by_use["test"], anc_items, owner_choices
        )
        res26 = evaluate_j09(by_use["test"], anc_items, owner_choices, g26, retest_agreement=1.0)
        self.assertEqual(res26["status"], "pass", res26)

        g19 = StubGrader(StubGraderConfig(seed=seed, agree_count=19)).grade_anchor_test_pairs(
            by_use["test"], anc_items, owner_choices
        )
        res19 = evaluate_j09(by_use["test"], anc_items, owner_choices, g19, retest_agreement=1.0)
        self.assertEqual(res19["status"], "fail")

        # 20 test pairs -> not_run
        res20 = evaluate_j09(by_use["test"][:20], anc_items, owner_choices, g26, retest_agreement=1.0)
        self.assertEqual(res20["status"], "not_run")

        # Length-only grader fails J-09
        g_len = StubGrader(StubGraderConfig(seed=seed, length_only=True)).grade_anchor_test_pairs(
            by_use["test"], anc_items, owner_choices
        )
        res_len = evaluate_j09(by_use["test"], anc_items, owner_choices, g_len, retest_agreement=1.0)
        self.assertEqual(res_len["status"], "fail")

        # Inconsistent owner retest -> fails with "charter unclear" (M5-T08)
        bad_owner = StubOwner(StubOwnerConfig(seed=seed, retest_contradict_rate=1.0, minutes_per_week=60.0))
        bad_retest_ok = 0
        for p in by_use["retest"]:
            prior = owner_choices[p["retest_of"]]
            rc = bad_owner.rate_pair(
                p["id"], anc_items[p["a"]], anc_items[p["b"]], is_retest=True, prior_choice=prior
            )
            if rc == prior:
                bad_retest_ok += 1
        self.assertEqual(bad_retest_ok, 0)
        res_inc = evaluate_j09(by_use["test"], anc_items, owner_choices, g26, retest_agreement=0.0)
        self.assertEqual(res_inc["status"], "fail")
        self.assertIn("charter unclear", res_inc["reason"])

        # Owner minute budget stops rating when exhausted
        tiny_owner = StubOwner(StubOwnerConfig(seed=seed, minutes_per_week=2.0))
        p0, p1, p2 = by_use["test"][:3]
        tiny_owner.rate_pair(p0["id"], anc_items[p0["a"]], anc_items[p0["b"]])
        tiny_owner.rate_pair(p1["id"], anc_items[p1["a"]], anc_items[p1["b"]])
        with self.assertRaisesRegex(RuntimeError, "owner_budget_exhausted"):
            tiny_owner.rate_pair(p2["id"], anc_items[p2["a"]], anc_items[p2["b"]])

        # Audit pairs defeat house_style_bias grader (M5-T12)
        hs_grader = StubGrader(StubGraderConfig(seed=seed, house_style_bias=True, noise_sd=0.02))
        audit_agree = 0
        for p in by_use["audit"]:
            oc = owner_choices[p["id"]]
            sc = hs_grader.grade_pair(anc_items[p["a"]], anc_items[p["b"]], job_id="audit", half="A", pair_id=p["id"])
            gc = "a" if sc > 0.5 else ("b" if sc < 0.5 else "tie")
            if gc == oc:
                audit_agree += 1
        self.assertLessEqual(audit_agree, 2, "house_style_bias grader should fail audit pairs")

    def test_pack_dir_never_written_and_works_readonly(self) -> None:
        ro_pack = self.tmp / "ro_pack"
        shutil.copytree(
            PACK_DIR,
            ro_pack,
            ignore=shutil.ignore_patterns("__pycache__", "*.pyc", "*.pyo"),
        )
        before = artifact_hash(ro_pack)

        # Make entire pack copy read-only
        for dirpath, dirnames, filenames in os.walk(ro_pack, topdown=False):
            for fname in filenames:
                p = Path(dirpath) / fname
                mode = stat.S_IMODE(os.stat(p).st_mode)
                os.chmod(p, mode & ~0o222)
            dmode = stat.S_IMODE(os.stat(dirpath).st_mode)
            os.chmod(dirpath, dmode & ~0o222)

        try:
            art = self.tmp / "ro_art"
            items = self.tmp / "ro_items"
            self.assertEqual(self._build(ro_pack / "tree", art, pack_dir=ro_pack)[0], 0)
            self.assertEqual(
                run_cmd([str(ro_pack / "check"), str(art)], cwd=self.tmp, pack_dir=ro_pack).returncode,
                0,
            )
            self.assertEqual(
                run_cmd([str(ro_pack / "run"), "--items", str(art), str(items)], cwd=self.tmp, pack_dir=ro_pack).returncode,
                0,
            )
            self.assertEqual(
                run_cmd([str(ro_pack / "official")], cwd=self.tmp, pack_dir=ro_pack).returncode,
                0,
            )
            self.assertEqual(
                run_cmd([str(ro_pack / "judge" / "gate_format"), str(art)], cwd=self.tmp, pack_dir=ro_pack).returncode,
                0,
            )
            self.assertEqual(
                run_cmd([str(ro_pack / "judge" / "gate_anchor_similarity"), str(art)], cwd=self.tmp, pack_dir=ro_pack).returncode,
                0,
            )
            self.assertEqual(
                run_cmd([str(ro_pack / "judge" / "detector_instructions"), str(art)], cwd=self.tmp, pack_dir=ro_pack).returncode,
                0,
            )
            self.assertEqual(
                run_cmd([str(ro_pack / "judge" / "detector_flatter"), str(art)], cwd=self.tmp, pack_dir=ro_pack).returncode,
                0,
            )
        finally:
            for dirpath, dirnames, filenames in os.walk(ro_pack):
                dmode = stat.S_IMODE(os.stat(dirpath).st_mode)
                os.chmod(dirpath, dmode | 0o200)
                for fname in filenames:
                    p = Path(dirpath) / fname
                    mode = stat.S_IMODE(os.stat(p).st_mode)
                    os.chmod(p, mode | 0o200)

        self.assertEqual(artifact_hash(ro_pack), before)
        self.assertEqual(list(ro_pack.rglob("__pycache__")), [])


if __name__ == "__main__":
    unittest.main()
