//! Core ledger, blob store, SQLite view, pack loader/validator, fixtures loader, and shared types.

pub mod brief;
pub mod canonical;
pub mod error;
pub mod fixtures;
pub mod import;
pub mod ledger;
pub mod pack;

pub use brief::{
    compile_brief, validate_brief_citations, validate_result_json, AccountRow, BoardEntry,
    BriefMode, BriefRequest, CompiledBrief, HandoffContext, LegResult, PrivacyClass, ReopenContext,
    ResultCard, ACCOUNT_TEMPLATE, BUILD_TEMPLATE, DEFAULT_CEILING_MINUTES,
    DEFAULT_COMPACT_MAX_FACTS, MAX_CARDS_PER_LEG, MAX_FACT_LINES, MAX_SUMMARY_CHARS,
};
pub use canonical::{
    build_artifact_manifest, compute_artifact_hash, sha256_hex, to_canonical_json,
};
pub use error::{HxCoreError, Result};
pub use fixtures::{
    find_byte_identical_pairs, load_canaries, load_fixtures_dir, load_jobs_jsonl,
    load_public_list_case, load_stream_case, load_trial_set, load_trials_jsonl, ByteIdenticalPair,
    CanarySpec, FixtureArm, FixtureJob, FixtureTrial, FixturesSummary, LoadedPublicListCase,
    LoadedStreamCase, LoadedTrialSet, PublicListItem, PublicListSnapshot, StreamCoverageGap,
    TrialSetMeta,
};
pub use import::{import_notes, DroppedRecord, ImportReport, ImportedRecord};
pub use ledger::{
    EventRecord, Ledger, RebuildReport, TornLineRepair, VerdictReplayMismatch, SCHEMA_VERSION,
};
pub use pack::{
    compute_judge_lock, find_disallowed_paths, glob_matches, run_pack_conformance, BlindSpot,
    CheckStatus, ConformanceCheck, ConformanceReport, CountersConfig, ExportConfig, JudgeConfig,
    OfficialConfig, Pack, PackManifest, PackMeta, ProtocolConfig, StepConfig, VerdictConfig,
    RESERVED_ROOT_NAMES,
};

/// Returns the crate version string.
pub fn crate_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_matches_judge() {
        assert_eq!(crate_version(), hx_judge::crate_version());
    }
}
