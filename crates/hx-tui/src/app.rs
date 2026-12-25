//! Mission Control interactive application state machine (`App`), keyboard & mouse
//! event handling, fuzzy command palette, overlays, and deterministic animation ticks.

use std::path::PathBuf;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use hx_core::FeedItem;
use ratatui::layout::Rect;

use crate::actions::{
    action_accept_proposal, action_approve_pending, action_decline_pending,
    action_extend_lease_12h, action_record_blind_rating, action_reject_proposal,
    action_reset_strategist_notebook, action_run_leg_debrief, action_set_fleet_max_legs,
    action_set_slot_share_pct, action_strategist_talk, action_toggle_pause,
    action_toggle_slot_enabled, action_toggle_stop, action_toggle_strategist_enabled,
    action_toggle_strategist_mode,
};
use crate::anim::{AnimState, ToastKind};
use crate::data::{
    extract_cited_ids, is_home_initialized, load_snapshot, load_snapshot_result, MissionSnapshot,
    StrategistBubble,
};
use crate::demo::simulate_demo_tick;
use crate::theme::take_chars;

/// The 6 primary Mission Control views (`1`–`6`, `Tab`/`Shift+Tab`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewId {
    Cockpit = 0,
    Feed = 1,
    Decisions = 2,
    Strategist = 3,
    Legs = 4,
    System = 5,
}

impl ViewId {
    pub const ALL: [ViewId; 6] = [
        ViewId::Cockpit,
        ViewId::Feed,
        ViewId::Decisions,
        ViewId::Strategist,
        ViewId::Legs,
        ViewId::System,
    ];

    pub fn number(self) -> u8 {
        (self as u8) + 1
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cockpit => "Cockpit",
            Self::Feed => "Feed",
            Self::Decisions => "Decisions",
            Self::Strategist => "Strategist",
            Self::Legs => "Legs & Debrief",
            Self::System => "System",
        }
    }

    pub fn next(self) -> Self {
        Self::ALL[((self as usize) + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        Self::ALL[((self as usize) + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// Interactive filter chips in `[2] Feed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedFilter {
    All,
    Outcomes,
    Verdicts,
    Surprises,
    Proposals,
    Promotions,
}

impl FeedFilter {
    pub const ALL: [FeedFilter; 6] = [
        FeedFilter::All,
        FeedFilter::Outcomes,
        FeedFilter::Verdicts,
        FeedFilter::Surprises,
        FeedFilter::Proposals,
        FeedFilter::Promotions,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Outcomes => "Outcomes",
            Self::Verdicts => "Verdicts",
            Self::Surprises => "Surprises",
            Self::Proposals => "Proposals",
            Self::Promotions => "Promotions",
        }
    }

    pub fn matches(self, item: &FeedItem) -> bool {
        match self {
            Self::All => true,
            Self::Outcomes => item.kind == "leg_outcome",
            Self::Verdicts => item.kind == "verdict",
            Self::Surprises => item_has_surprise(item),
            Self::Proposals => item.kind == "proposal_waiting",
            Self::Promotions => item.kind == "base_promoted",
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// Returns true if a `FeedItem` represents an unsteered discovery or reported surprise.
pub fn item_has_surprise(item: &FeedItem) -> bool {
    let unsteered = item
        .details
        .get("unsteered")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let has_surprises = item
        .details
        .get("surprises")
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty());
    unsteered || has_surprises
}

/// Sub-tabs inside `[3] Decisions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionTab {
    Proposals,
    Approvals,
    BlindRate,
}

impl DecisionTab {
    pub const ALL: [DecisionTab; 3] = [
        DecisionTab::Proposals,
        DecisionTab::Approvals,
        DecisionTab::BlindRate,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Proposals => "Proposals",
            Self::Approvals => "Approvals",
            Self::BlindRate => "Blind A/B Rate",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Proposals => Self::Approvals,
            Self::Approvals => Self::BlindRate,
            Self::BlindRate => Self::Proposals,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Proposals => Self::BlindRate,
            Self::Approvals => Self::Proposals,
            Self::BlindRate => Self::Approvals,
        }
    }
}

/// Sub-tabs inside `[5] Legs & Debrief` studio pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebriefTab {
    Chat,
    Brief,
    Diff,
    Verdicts,
}

impl DebriefTab {
    pub const ALL: [DebriefTab; 4] = [
        DebriefTab::Chat,
        DebriefTab::Brief,
        DebriefTab::Diff,
        DebriefTab::Verdicts,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Chat => "1-on-1 Chat",
            Self::Brief => "brief.md",
            Self::Diff => "Diff",
            Self::Verdicts => "Verdicts",
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&t| t == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|&t| t == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// Active modal or text-input mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    /// Inline reason composer when rejecting a strategist proposal (`x` in Decisions -> Proposals).
    ProposalRejectReason {
        proposal_id: String,
        input: String,
    },
    /// Interactive message composer in `[4] Strategist` (`i`).
    StrategistCompose {
        input: String,
    },
    /// Interactive message composer in `[5] Legs & Debrief` (`i`).
    DebriefCompose {
        input: String,
    },
    /// Fuzzy command palette (`Ctrl+P` or `:`).
    CommandPalette {
        query: String,
        selected: usize,
    },
    /// Keybind & architecture help overlay (`?`).
    HelpOverlay,
    /// Safety confirmation modal for toggling `$HX_HOME/STOP` (`S` in System or palette).
    StopConfirmModal,
}

/// Clickable UI hit-target registered during layout/render for mouse support.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickTarget {
    NavTab(ViewId),
    FeedChip(FeedFilter),
    FeedRow(usize),
    DecisionSubTab(DecisionTab),
    ProposalRow(usize),
    ApprovalRow(usize),
    LegRow(usize),
    DebriefSubTab(DebriefTab),
    CockpitDecisionCard,
    CockpitFeedRow(usize),
    SlotRow(usize),
}

/// One entry in the fuzzy Command Palette (`Ctrl+P` or `:`).
#[derive(Debug, Clone, Copy)]
pub struct PaletteCommand {
    pub id: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
}

pub const PALETTE_COMMANDS: &[PaletteCommand] = &[
    PaletteCommand {
        id: "view_cockpit",
        label: "Go to [1] Cockpit Overview",
        hint: "1",
    },
    PaletteCommand {
        id: "view_feed",
        label: "Go to [2] Curated Team Feed",
        hint: "2",
    },
    PaletteCommand {
        id: "view_decisions",
        label: "Go to [3] Decisions (Proposals / Approvals / Blind A/B)",
        hint: "3",
    },
    PaletteCommand {
        id: "view_rate",
        label: "Open Blind A/B Rating Studio (hx rate)",
        hint: "3 -> Blind A/B",
    },
    PaletteCommand {
        id: "view_strategist",
        label: "Go to [4] Strategist Partner (hx talk)",
        hint: "4",
    },
    PaletteCommand {
        id: "view_legs",
        label: "Go to [5] Legs & 1-on-1 Debrief Studio",
        hint: "5",
    },
    PaletteCommand {
        id: "view_system",
        label: "Go to [6] System, Doctor D-01..D-25 & Controls",
        hint: "6",
    },
    PaletteCommand {
        id: "refresh",
        label: "Refresh telemetry from ledger now",
        hint: "r",
    },
    PaletteCommand {
        id: "lease_12h",
        label: "Extend owner lease +12h",
        hint: "L",
    },
    PaletteCommand {
        id: "toggle_pause",
        label: "Toggle Pause / Resume leg dispatch",
        hint: "P",
    },
    PaletteCommand {
        id: "toggle_stop",
        label: "Toggle STOP safety file (with confirmation)",
        hint: "S",
    },
    PaletteCommand {
        id: "strat_mode",
        label: "Toggle Strategist mode (propose / file)",
        hint: "m",
    },
    PaletteCommand {
        id: "strat_enable",
        label: "Toggle Strategist enabled / disabled",
        hint: "e",
    },
    PaletteCommand {
        id: "strat_reset",
        label: "Compact & reset Strategist notebook session",
        hint: "R",
    },
    PaletteCommand {
        id: "fleet_up",
        label: "Increase fleet max legs (+1)",
        hint: "+",
    },
    PaletteCommand {
        id: "fleet_down",
        label: "Decrease fleet max legs (-1)",
        hint: "-",
    },
    PaletteCommand {
        id: "demo_tick",
        label: "Simulate live telemetry tick (demo mode)",
        hint: "Space",
    },
    PaletteCommand {
        id: "help",
        label: "Show Mission Control Help & Keybinds",
        hint: "?",
    },
    PaletteCommand {
        id: "quit",
        label: "Quit Mission Control",
        hint: "q",
    },
];

/// Full Mission Control TUI application state.
pub struct App {
    pub home: PathBuf,
    pub demo_mode: bool,
    pub should_quit: bool,
    pub view: ViewId,
    pub input_mode: InputMode,
    pub snapshot: MissionSnapshot,
    pub anim: AnimState,

    // View-specific selections & scroll states
    pub cockpit_feed_idx: usize,
    pub feed_filter: FeedFilter,
    pub feed_idx: usize,
    pub decision_tab: DecisionTab,
    pub proposal_idx: usize,
    pub approval_idx: usize,
    pub blind_pair_skip_offset: usize,
    pub blind_card_scroll: u16,
    pub blind_card_max_scroll: u16,
    pub strategist_scroll: u16,
    pub strategist_max_scroll: u16,
    pub strategist_follow_bottom: bool,
    pub local_owner_bubbles: Vec<StrategistBubble>,
    pub leg_idx: usize,
    pub debrief_tab: DebriefTab,
    pub debrief_scroll: u16,
    pub debrief_max_scroll: u16,
    pub legs_roster_rect: Option<Rect>,
    pub slot_idx: usize,
    pub doctor_scroll: usize,
    pub system_doctor_rect: Option<Rect>,

    // Demo simulation counter & mouse hitboxes (populated during render)
    pub demo_tick_count: u64,
    pub hitboxes: Vec<(Rect, ClickTarget)>,
}

impl App {
    pub fn new(home: PathBuf, demo_mode: bool) -> Self {
        let snapshot = load_snapshot(&home);
        let mut app = Self {
            home,
            demo_mode,
            should_quit: false,
            view: ViewId::Cockpit,
            input_mode: InputMode::Normal,
            snapshot,
            anim: AnimState::new(),
            cockpit_feed_idx: 0,
            feed_filter: FeedFilter::All,
            feed_idx: 0,
            decision_tab: DecisionTab::Proposals,
            proposal_idx: 0,
            approval_idx: 0,
            blind_pair_skip_offset: 0,
            blind_card_scroll: 0,
            blind_card_max_scroll: 0,
            strategist_scroll: 0,
            strategist_max_scroll: 0,
            strategist_follow_bottom: false,
            local_owner_bubbles: Vec::new(),
            leg_idx: 0,
            debrief_tab: DebriefTab::Chat,
            debrief_scroll: 0,
            debrief_max_scroll: 0,
            legs_roster_rect: None,
            slot_idx: 0,
            doctor_scroll: 0,
            system_doctor_rect: None,
            demo_tick_count: 0,
            hitboxes: Vec::new(),
        };
        app.sync_springs();
        if demo_mode {
            app.anim.push_toast(
                ToastKind::Info,
                "DEMO MISSION ACTIVE",
                "Press [Space] for live tick • [Ctrl+P] commands • [?] help",
            );
        }
        app
    }

    /// Reloads the real ledger snapshot strictly read-only and updates spring targets smoothly.
    /// On transient read errors when already initialized, preserves the last good snapshot and
    /// surfaces a warning toast instead of flipping back to Onboarding.
    pub fn refresh(&mut self) {
        match load_snapshot_result(&self.home) {
            Ok(snap) => {
                self.snapshot = snap;
                self.clamp_selections();
                self.sync_springs();
            }
            Err(err) => {
                if self.snapshot.initialized || is_home_initialized(&self.home) {
                    self.snapshot.initialized = true;
                    self.snapshot.last_error = Some(err.clone());
                    self.anim.push_toast(
                        ToastKind::Warning,
                        "Refresh Warning",
                        format!("Kept last snapshot ({err})"),
                    );
                } else {
                    let mut empty = MissionSnapshot::empty();
                    empty.last_error = Some(err);
                    self.snapshot = empty;
                    self.clamp_selections();
                }
            }
        }
    }

    /// Advances all animations by `dt_secs` (called at 30 FPS).
    pub fn tick(&mut self, dt_secs: f64) {
        self.anim.tick(dt_secs);
    }

    /// Updates spring target values for quota gauges, chance meter, stack pieces, and budgets.
    pub fn sync_springs(&mut self) {
        if let Some(ref status) = self.snapshot.status {
            let p_now = status.chance.as_ref().map(|c| c.p_now).unwrap_or(0.0);
            self.anim.set_spring_target("chance", p_now);

            for q in &status.quota {
                let key = format!("quota:{}:{}", q.provider, q.window);
                self.anim.set_spring_target(key, q.used.clamp(0.0, 1.0));
            }

            let max_gain = status
                .stack
                .iter()
                .filter_map(|p| p.value)
                .map(f64::abs)
                .fold(0.5_f64, f64::max);
            for p in &status.stack {
                let norm = p.value.unwrap_or(0.0).abs() / max_gain;
                self.anim
                    .set_spring_target(format!("stack:{}", p.id), norm.clamp(0.0, 1.0));
            }
        }

        for st in &self.snapshot.slots {
            self.anim.set_spring_target(
                format!("slot_used:{}", st.slot.slot_id),
                st.used_fraction.clamp(0.0, 1.0),
            );
            self.anim.set_spring_target(
                format!("slot_share:{}", st.slot.slot_id),
                (st.slot.share_pct / 100.0).clamp(0.0, 1.0),
            );
        }

        if let Some(ref hdr) = self.snapshot.hard_header {
            let ratio = if hdr.strategist_share_limit > 0.0 {
                (hdr.strategist_share_used / hdr.strategist_share_limit).clamp(0.0, 1.0)
            } else {
                0.0
            };
            self.anim.set_spring_target("strategist_share", ratio);
        }

        let rating_ratio = if self.snapshot.owner_rating_minutes_budget > 0.0 {
            (self.snapshot.owner_rating_minutes_used / self.snapshot.owner_rating_minutes_budget)
                .clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.anim.set_spring_target("rating_budget", rating_ratio);
    }

    fn clamp_selections(&mut self) {
        let feed_len = self.filtered_feed_items().len();
        if feed_len == 0 {
            self.feed_idx = 0;
        } else {
            self.feed_idx = self.feed_idx.min(feed_len - 1);
        }

        let all_feed_len = self.snapshot.team_feed.items.len();
        if all_feed_len == 0 {
            self.cockpit_feed_idx = 0;
        } else {
            self.cockpit_feed_idx = self.cockpit_feed_idx.min(all_feed_len - 1);
        }

        let prop_len = self.snapshot.waiting_proposals.len();
        if prop_len == 0 {
            self.proposal_idx = 0;
        } else {
            self.proposal_idx = self.proposal_idx.min(prop_len - 1);
        }

        let app_len = self.snapshot.approvals.len();
        if app_len == 0 {
            self.approval_idx = 0;
        } else {
            self.approval_idx = self.approval_idx.min(app_len - 1);
        }

        let leg_len = self.snapshot.legs.len();
        if leg_len == 0 {
            self.leg_idx = 0;
        } else {
            self.leg_idx = self.leg_idx.min(leg_len - 1);
        }

        let slot_len = self.snapshot.slots.len();
        if slot_len == 0 {
            self.slot_idx = 0;
        } else {
            self.slot_idx = self.slot_idx.min(slot_len - 1);
        }

        let doc_len = self.snapshot.doctor_rows.len();
        if doc_len == 0 {
            self.doctor_scroll = 0;
        } else {
            self.doctor_scroll = self.doctor_scroll.min(doc_len - 1);
        }
    }

    /// Returns filtered chronological feed items (newest first for ergonomic Mission Control reading).
    pub fn filtered_feed_items(&self) -> Vec<&FeedItem> {
        self.snapshot
            .team_feed
            .items
            .iter()
            .rev()
            .filter(|it| self.feed_filter.matches(it))
            .collect()
    }

    /// Returns combined Strategist timeline bubbles (ledger digests + session owner prompts).
    pub fn combined_strategist_bubbles(&self) -> Vec<StrategistBubble> {
        let mut all = self.snapshot.strategist_history.clone();
        all.extend(self.local_owner_bubbles.clone());
        all.sort_by(|a, b| a.ts.cmp(&b.ts));
        all
    }

    /// Returns the currently displayed blind A/B rating pair (if any remain).
    pub fn current_blind_pair(&self) -> Option<&crate::data::BlindRatePair> {
        let len = self.snapshot.blind_pairs.len();
        if len == 0 {
            return None;
        }
        Some(&self.snapshot.blind_pairs[self.blind_pair_skip_offset % len])
    }

    /// Returns fuzzy-filtered command palette items matching `query`.
    pub fn filtered_palette_commands(query: &str) -> Vec<&'static PaletteCommand> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return PALETTE_COMMANDS.iter().collect();
        }
        PALETTE_COMMANDS
            .iter()
            .filter(|cmd| {
                fuzzy_match(&q, &cmd.label.to_ascii_lowercase())
                    || fuzzy_match(&q, &cmd.id.to_ascii_lowercase())
            })
            .collect()
    }

    pub fn switch_view(&mut self, next: ViewId) {
        if self.view != next {
            self.view = next;
            self.anim.nudge_springs_for_view_transition();
        }
    }

    /// Jumps directly into `[5] Legs & Debrief` with `leg_id` selected.
    pub fn jump_to_leg_debrief(&mut self, leg_id: &str) {
        if let Some(pos) = self.snapshot.legs.iter().position(|l| l.id == leg_id) {
            self.leg_idx = pos;
            self.debrief_tab = DebriefTab::Chat;
            self.switch_view(ViewId::Legs);
            self.anim.trigger_flash("legs");
        } else {
            self.anim.push_toast(
                ToastKind::Warning,
                "Leg Not Found",
                format!("No leg '{leg_id}' in roster"),
            );
        }
    }

    /// Handles a keyboard event cleanly across all modes & views.
    pub fn handle_key(&mut self, key: KeyEvent) {
        // Never double-fire on KeyEventKind::Release (Kitty/CSI-u/Windows terminals).
        if key.kind == KeyEventKind::Release {
            return;
        }
        let is_repeat = key.kind == KeyEventKind::Repeat;

        // Global Ctrl+C always quits cleanly.
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        // Global Ctrl+P toggles Command Palette from anywhere (Press-only).
        if !is_repeat
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && key.code == KeyCode::Char('p')
        {
            self.input_mode = match self.input_mode {
                InputMode::CommandPalette { .. } => InputMode::Normal,
                _ => InputMode::CommandPalette {
                    query: String::new(),
                    selected: 0,
                },
            };
            return;
        }

        // Dispatch based on active InputMode.
        match self.input_mode.clone() {
            InputMode::HelpOverlay => {
                if !is_repeat
                    && matches!(
                        key.code,
                        KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Enter
                    )
                {
                    self.input_mode = InputMode::Normal;
                }
            }
            InputMode::StopConfirmModal => {
                if is_repeat {
                    return;
                }
                match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                        self.input_mode = InputMode::Normal;
                        self.execute_toggle_stop();
                    }
                    KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                        self.input_mode = InputMode::Normal;
                        self.anim
                            .push_toast(ToastKind::Info, "Cancelled", "STOP state unchanged");
                    }
                    _ => {}
                }
            }
            InputMode::CommandPalette {
                mut query,
                mut selected,
            } => {
                let matches = Self::filtered_palette_commands(&query);
                match key.code {
                    KeyCode::Esc => {
                        self.input_mode = InputMode::Normal;
                    }
                    KeyCode::Up => {
                        selected = selected.saturating_sub(1);
                        self.input_mode = InputMode::CommandPalette { query, selected };
                    }
                    KeyCode::Down => {
                        if !matches.is_empty() {
                            selected = (selected + 1).min(matches.len() - 1);
                        }
                        self.input_mode = InputMode::CommandPalette { query, selected };
                    }
                    KeyCode::PageUp => {
                        selected = selected.saturating_sub(6);
                        self.input_mode = InputMode::CommandPalette { query, selected };
                    }
                    KeyCode::PageDown => {
                        if !matches.is_empty() {
                            selected = (selected + 6).min(matches.len() - 1);
                        }
                        self.input_mode = InputMode::CommandPalette { query, selected };
                    }
                    KeyCode::Home => {
                        selected = 0;
                        self.input_mode = InputMode::CommandPalette { query, selected };
                    }
                    KeyCode::End => {
                        if !matches.is_empty() {
                            selected = matches.len() - 1;
                        }
                        self.input_mode = InputMode::CommandPalette { query, selected };
                    }
                    KeyCode::Enter if !is_repeat => {
                        let cmd_id = matches.get(selected).map(|c| c.id);
                        self.input_mode = InputMode::Normal;
                        if let Some(id) = cmd_id {
                            self.execute_palette_command(id);
                        }
                    }
                    _ => {
                        if apply_composer_key(&mut query, key) {
                            selected = 0;
                            self.input_mode = InputMode::CommandPalette { query, selected };
                        }
                    }
                }
            }
            InputMode::ProposalRejectReason {
                proposal_id,
                mut input,
            } => match key.code {
                KeyCode::Esc => {
                    self.input_mode = InputMode::Normal;
                }
                KeyCode::Enter if !is_repeat => {
                    self.input_mode = InputMode::Normal;
                    self.execute_reject_proposal(&proposal_id, Some(&input));
                }
                _ => {
                    if apply_composer_key(&mut input, key) {
                        self.input_mode = InputMode::ProposalRejectReason { proposal_id, input };
                    }
                }
            },
            InputMode::StrategistCompose { mut input } => match key.code {
                KeyCode::Esc => {
                    self.input_mode = InputMode::Normal;
                }
                KeyCode::Enter if !is_repeat => {
                    let msg = input.trim().to_string();
                    self.input_mode = InputMode::Normal;
                    if !msg.is_empty() {
                        self.execute_strategist_talk(&msg);
                    }
                }
                _ => {
                    if apply_composer_key(&mut input, key) {
                        self.input_mode = InputMode::StrategistCompose { input };
                    }
                }
            },
            InputMode::DebriefCompose { mut input } => match key.code {
                KeyCode::Esc => {
                    self.input_mode = InputMode::Normal;
                }
                KeyCode::Enter if !is_repeat => {
                    let msg = input.trim().to_string();
                    self.input_mode = InputMode::Normal;
                    if !msg.is_empty() {
                        self.execute_leg_debrief(&msg);
                    }
                }
                _ => {
                    if apply_composer_key(&mut input, key) {
                        self.input_mode = InputMode::DebriefCompose { input };
                    }
                }
            },
            InputMode::Normal => self.handle_normal_key(key, is_repeat),
        }
    }

    fn handle_normal_key(&mut self, key: KeyEvent, is_repeat: bool) {
        // Special blind A/B vote keys when actively in Decisions -> BlindRate (Press-only!).
        if self.view == ViewId::Decisions && self.decision_tab == DecisionTab::BlindRate {
            match key.code {
                KeyCode::Char('1') | KeyCode::Left if !is_repeat => {
                    self.execute_blind_vote("left");
                    return;
                }
                KeyCode::Char('2') | KeyCode::Right if !is_repeat => {
                    self.execute_blind_vote("right");
                    return;
                }
                KeyCode::Char('=') if !is_repeat => {
                    self.execute_blind_vote("tie");
                    return;
                }
                KeyCode::Char('s') if !is_repeat => {
                    if !self.snapshot.blind_pairs.is_empty() {
                        self.blind_pair_skip_offset =
                            (self.blind_pair_skip_offset + 1) % self.snapshot.blind_pairs.len();
                        self.blind_card_scroll = 0;
                        self.anim.push_toast(
                            ToastKind::Info,
                            "Pair Skipped",
                            "Advanced to next blind A/B pair",
                        );
                    }
                    return;
                }
                KeyCode::Char('1')
                | KeyCode::Left
                | KeyCode::Char('2')
                | KeyCode::Right
                | KeyCode::Char('=')
                | KeyCode::Char('s') => {
                    return;
                }
                _ => {}
            }
        }

        // Global normal-mode keys.
        match key.code {
            KeyCode::Char('q') if !is_repeat => {
                self.should_quit = true;
                return;
            }
            KeyCode::Char('?') if !is_repeat => {
                self.input_mode = InputMode::HelpOverlay;
                return;
            }
            KeyCode::Char(':') if !is_repeat => {
                self.input_mode = InputMode::CommandPalette {
                    query: String::new(),
                    selected: 0,
                };
                return;
            }
            KeyCode::Char('1') if !is_repeat => {
                self.switch_view(ViewId::Cockpit);
                return;
            }
            KeyCode::Char('2') if !is_repeat => {
                self.switch_view(ViewId::Feed);
                return;
            }
            KeyCode::Char('3') if !is_repeat => {
                self.switch_view(ViewId::Decisions);
                return;
            }
            KeyCode::Char('4') if !is_repeat => {
                self.switch_view(ViewId::Strategist);
                return;
            }
            KeyCode::Char('5') if !is_repeat => {
                self.switch_view(ViewId::Legs);
                return;
            }
            KeyCode::Char('6') if !is_repeat => {
                self.switch_view(ViewId::System);
                return;
            }
            KeyCode::Tab if !is_repeat => {
                self.switch_view(self.view.next());
                return;
            }
            KeyCode::BackTab if !is_repeat => {
                self.switch_view(self.view.prev());
                return;
            }
            KeyCode::Char('r') if !is_repeat => {
                self.refresh();
                self.anim.trigger_flash("refresh");
                self.anim.push_toast(
                    ToastKind::Info,
                    "Refreshed",
                    "Reloaded ledger truth snapshot",
                );
                return;
            }
            KeyCode::Char(' ') if self.demo_mode && self.view != ViewId::System && !is_repeat => {
                self.execute_demo_tick();
                return;
            }
            _ => {}
        }

        // View-specific bindings.
        match self.view {
            ViewId::Cockpit => self.handle_cockpit_key(key, is_repeat),
            ViewId::Feed => self.handle_feed_key(key, is_repeat),
            ViewId::Decisions => self.handle_decisions_key(key, is_repeat),
            ViewId::Strategist => self.handle_strategist_key(key, is_repeat),
            ViewId::Legs => self.handle_legs_key(key, is_repeat),
            ViewId::System => self.handle_system_key(key, is_repeat),
        }
    }

    fn handle_cockpit_key(&mut self, key: KeyEvent, is_repeat: bool) {
        let feed_len = self.snapshot.team_feed.items.len();
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                if feed_len > 0 {
                    self.cockpit_feed_idx = (self.cockpit_feed_idx + 1).min(feed_len - 1);
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.cockpit_feed_idx = self.cockpit_feed_idx.saturating_sub(1);
            }
            KeyCode::PageDown => {
                if feed_len > 0 {
                    self.cockpit_feed_idx = (self.cockpit_feed_idx + 8).min(feed_len - 1);
                }
            }
            KeyCode::PageUp => {
                self.cockpit_feed_idx = self.cockpit_feed_idx.saturating_sub(8);
            }
            KeyCode::Home => {
                self.cockpit_feed_idx = 0;
            }
            KeyCode::End => {
                if feed_len > 0 {
                    self.cockpit_feed_idx = feed_len - 1;
                }
            }
            KeyCode::Char('d') | KeyCode::Char('n') if !is_repeat => {
                self.switch_view(ViewId::Decisions);
            }
            KeyCode::Enter if !is_repeat => {
                let items: Vec<&FeedItem> = self.snapshot.team_feed.items.iter().rev().collect();
                if let Some(item) = items.get(self.cockpit_feed_idx) {
                    if item.kind == "leg_outcome" {
                        let lid = item.record_id.clone();
                        self.jump_to_leg_debrief(&lid);
                    } else if item.kind == "proposal_waiting" {
                        self.decision_tab = DecisionTab::Proposals;
                        self.switch_view(ViewId::Decisions);
                    } else {
                        self.feed_filter = FeedFilter::All;
                        self.feed_idx = self.cockpit_feed_idx;
                        self.switch_view(ViewId::Feed);
                    }
                } else {
                    self.switch_view(ViewId::Decisions);
                }
            }
            _ => {}
        }
    }

    fn handle_feed_key(&mut self, key: KeyEvent, is_repeat: bool) {
        let len = self.filtered_feed_items().len();
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                if len > 0 {
                    self.feed_idx = (self.feed_idx + 1).min(len - 1);
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.feed_idx = self.feed_idx.saturating_sub(1);
            }
            KeyCode::PageDown => {
                if len > 0 {
                    self.feed_idx = (self.feed_idx + 10).min(len - 1);
                }
            }
            KeyCode::PageUp => {
                self.feed_idx = self.feed_idx.saturating_sub(10);
            }
            KeyCode::Home => {
                self.feed_idx = 0;
            }
            KeyCode::End => {
                if len > 0 {
                    self.feed_idx = len - 1;
                }
            }
            KeyCode::Char('l') | KeyCode::Right | KeyCode::Char('f') if !is_repeat => {
                self.feed_filter = self.feed_filter.next();
                self.feed_idx = 0;
            }
            KeyCode::Char('h') | KeyCode::Left if !is_repeat => {
                self.feed_filter = self.feed_filter.prev();
                self.feed_idx = 0;
            }
            KeyCode::Char('d') | KeyCode::Enter if !is_repeat => {
                let items = self.filtered_feed_items();
                if let Some(item) = items.get(self.feed_idx) {
                    if item.kind == "leg_outcome" {
                        let lid = item.record_id.clone();
                        self.jump_to_leg_debrief(&lid);
                    } else if item.kind == "proposal_waiting" {
                        self.decision_tab = DecisionTab::Proposals;
                        self.switch_view(ViewId::Decisions);
                    } else {
                        self.anim.push_toast(
                            ToastKind::Info,
                            "Inspecting Record",
                            format!("{} ({})", item.record_id, item.kind),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_decisions_key(&mut self, key: KeyEvent, is_repeat: bool) {
        match key.code {
            KeyCode::Char('h') | KeyCode::Char('[') if !is_repeat => {
                self.decision_tab = self.decision_tab.prev();
                self.blind_card_scroll = 0;
                return;
            }
            KeyCode::Char('l') | KeyCode::Char(']') if !is_repeat => {
                self.decision_tab = self.decision_tab.next();
                self.blind_card_scroll = 0;
                return;
            }
            KeyCode::Left if self.decision_tab != DecisionTab::BlindRate && !is_repeat => {
                self.decision_tab = self.decision_tab.prev();
                return;
            }
            KeyCode::Right if self.decision_tab != DecisionTab::BlindRate && !is_repeat => {
                self.decision_tab = self.decision_tab.next();
                return;
            }
            _ => {}
        }

        match self.decision_tab {
            DecisionTab::Proposals => {
                let len = self.snapshot.waiting_proposals.len();
                match key.code {
                    KeyCode::Char('j') | KeyCode::Down if len > 0 => {
                        self.proposal_idx = (self.proposal_idx + 1).min(len - 1);
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        self.proposal_idx = self.proposal_idx.saturating_sub(1);
                    }
                    KeyCode::PageDown if len > 0 => {
                        self.proposal_idx = (self.proposal_idx + 8).min(len - 1);
                    }
                    KeyCode::PageUp => {
                        self.proposal_idx = self.proposal_idx.saturating_sub(8);
                    }
                    KeyCode::Home => {
                        self.proposal_idx = 0;
                    }
                    KeyCode::End if len > 0 => {
                        self.proposal_idx = len - 1;
                    }
                    KeyCode::Char('a') if !is_repeat => {
                        if let Some(p) = self.snapshot.waiting_proposals.get(self.proposal_idx) {
                            let pid = p.id.clone();
                            self.execute_accept_proposal(&pid);
                        }
                    }
                    KeyCode::Char('x') if !is_repeat => {
                        if let Some(p) = self.snapshot.waiting_proposals.get(self.proposal_idx) {
                            self.input_mode = InputMode::ProposalRejectReason {
                                proposal_id: p.id.clone(),
                                input: String::new(),
                            };
                        }
                    }
                    _ => {}
                }
            }
            DecisionTab::Approvals => {
                let len = self.snapshot.approvals.len();
                match key.code {
                    KeyCode::Char('j') | KeyCode::Down if len > 0 => {
                        self.approval_idx = (self.approval_idx + 1).min(len - 1);
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        self.approval_idx = self.approval_idx.saturating_sub(1);
                    }
                    KeyCode::PageDown if len > 0 => {
                        self.approval_idx = (self.approval_idx + 8).min(len - 1);
                    }
                    KeyCode::PageUp => {
                        self.approval_idx = self.approval_idx.saturating_sub(8);
                    }
                    KeyCode::Home => {
                        self.approval_idx = 0;
                    }
                    KeyCode::End if len > 0 => {
                        self.approval_idx = len - 1;
                    }
                    KeyCode::Char('a') if !is_repeat => {
                        if let Some(item) = self.snapshot.approvals.get(self.approval_idx).cloned()
                        {
                            self.execute_approve_pending(&item);
                        }
                    }
                    KeyCode::Char('x') if !is_repeat => {
                        if let Some(item) = self.snapshot.approvals.get(self.approval_idx).cloned()
                        {
                            self.execute_decline_pending(&item);
                        }
                    }
                    _ => {}
                }
            }
            DecisionTab::BlindRate => match key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    self.blind_card_scroll = self
                        .blind_card_scroll
                        .saturating_add(2)
                        .min(self.blind_card_max_scroll);
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.blind_card_scroll = self.blind_card_scroll.saturating_sub(2);
                }
                KeyCode::PageDown => {
                    self.blind_card_scroll = self
                        .blind_card_scroll
                        .saturating_add(8)
                        .min(self.blind_card_max_scroll);
                }
                KeyCode::PageUp => {
                    self.blind_card_scroll = self.blind_card_scroll.saturating_sub(8);
                }
                KeyCode::Home => {
                    self.blind_card_scroll = 0;
                }
                KeyCode::End => {
                    self.blind_card_scroll = self.blind_card_max_scroll;
                }
                _ => {}
            },
        }
    }

    fn handle_strategist_key(&mut self, key: KeyEvent, is_repeat: bool) {
        match key.code {
            KeyCode::Char('i') if !is_repeat => {
                if self.snapshot.active_goal_id.is_none() {
                    self.anim.push_toast(
                        ToastKind::Warning,
                        "No Active Goal",
                        "Record a goal charter first (hx goal new)",
                    );
                } else if !self.demo_mode {
                    self.anim.push_toast(
                        ToastKind::Warning,
                        "Use hx talk in Terminal",
                        "Stub strategist disabled on real HX_HOME — run `hx talk` instead",
                    );
                } else if !self.snapshot.strategist_enabled {
                    self.anim.push_toast(
                        ToastKind::Warning,
                        "Strategist Disabled",
                        "Press [e] to enable the optional strategist first",
                    );
                } else {
                    self.input_mode = InputMode::StrategistCompose {
                        input: String::new(),
                    };
                }
            }
            KeyCode::Char('m') if !is_repeat => self.execute_toggle_strategist_mode(),
            KeyCode::Char('e') if !is_repeat => self.execute_toggle_strategist_enabled(),
            KeyCode::Char('R') if !is_repeat => self.execute_reset_strategist_notebook(),
            KeyCode::Char('j') | KeyCode::Down => {
                self.strategist_follow_bottom = false;
                self.strategist_scroll = self
                    .strategist_scroll
                    .saturating_add(2)
                    .min(self.strategist_max_scroll);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.strategist_follow_bottom = false;
                self.strategist_scroll = self.strategist_scroll.saturating_sub(2);
            }
            KeyCode::PageDown => {
                self.strategist_follow_bottom = false;
                self.strategist_scroll = self
                    .strategist_scroll
                    .saturating_add(10)
                    .min(self.strategist_max_scroll);
            }
            KeyCode::PageUp => {
                self.strategist_follow_bottom = false;
                self.strategist_scroll = self.strategist_scroll.saturating_sub(10);
            }
            KeyCode::Home => {
                self.strategist_follow_bottom = false;
                self.strategist_scroll = 0;
            }
            KeyCode::End => {
                self.strategist_follow_bottom = true;
                self.strategist_scroll = self.strategist_max_scroll;
            }
            _ => {}
        }
    }

    fn handle_legs_key(&mut self, key: KeyEvent, is_repeat: bool) {
        let len = self.snapshot.legs.len();
        match key.code {
            KeyCode::Char('j') | KeyCode::Down if len > 0 => {
                let next = (self.leg_idx + 1).min(len - 1);
                if next != self.leg_idx {
                    self.leg_idx = next;
                    self.debrief_scroll = 0;
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let next = self.leg_idx.saturating_sub(1);
                if next != self.leg_idx {
                    self.leg_idx = next;
                    self.debrief_scroll = 0;
                }
            }
            KeyCode::PageDown => {
                self.debrief_scroll = self
                    .debrief_scroll
                    .saturating_add(8)
                    .min(self.debrief_max_scroll);
            }
            KeyCode::PageUp => {
                self.debrief_scroll = self.debrief_scroll.saturating_sub(8);
            }
            KeyCode::Home => {
                self.debrief_scroll = 0;
            }
            KeyCode::End => {
                self.debrief_scroll = self.debrief_max_scroll;
            }
            KeyCode::Char('J') => {
                self.debrief_scroll = self
                    .debrief_scroll
                    .saturating_add(2)
                    .min(self.debrief_max_scroll);
            }
            KeyCode::Char('K') => {
                self.debrief_scroll = self.debrief_scroll.saturating_sub(2);
            }
            KeyCode::Char('l') | KeyCode::Right if !is_repeat => {
                self.debrief_tab = self.debrief_tab.next();
                self.debrief_scroll = 0;
            }
            KeyCode::Char('h') | KeyCode::Left if !is_repeat => {
                self.debrief_tab = self.debrief_tab.prev();
                self.debrief_scroll = 0;
            }
            KeyCode::Char('i') if !is_repeat => {
                if let Some(leg) = self.snapshot.legs.get(self.leg_idx) {
                    if matches!(leg.state.as_str(), "running" | "starting") {
                        self.anim.trigger_flash("debrief_guard");
                        self.anim.push_toast(
                            ToastKind::Danger,
                            "LEG_RUNNING",
                            format!("Debrief refused while {} is active (D63)", leg.id),
                        );
                    } else if !self.demo_mode {
                        self.anim.push_toast(
                            ToastKind::Warning,
                            "Use hx leg debrief",
                            format!(
                                "Stub debrief disabled on real HX_HOME — run `hx leg debrief {}` instead",
                                leg.id
                            ),
                        );
                    } else {
                        self.debrief_tab = DebriefTab::Chat;
                        self.input_mode = InputMode::DebriefCompose {
                            input: String::new(),
                        };
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_system_key(&mut self, key: KeyEvent, is_repeat: bool) {
        let slot_len = self.snapshot.slots.len();
        let doc_len = self.snapshot.doctor_rows.len();
        match key.code {
            KeyCode::Char('j') | KeyCode::Down if slot_len > 0 => {
                self.slot_idx = (self.slot_idx + 1).min(slot_len - 1);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.slot_idx = self.slot_idx.saturating_sub(1);
            }
            KeyCode::Char('[') if !is_repeat => {
                if self.guard_initialized() {
                    self.execute_adjust_selected_slot_share(-5.0);
                }
            }
            KeyCode::Char(']') if !is_repeat => {
                if self.guard_initialized() {
                    self.execute_adjust_selected_slot_share(5.0);
                }
            }
            KeyCode::Char(' ') if !is_repeat => {
                if self.guard_initialized() {
                    self.execute_toggle_selected_slot_enabled();
                }
            }
            KeyCode::Char('+') | KeyCode::Char('=') if !is_repeat => {
                if self.guard_initialized() {
                    self.execute_adjust_fleet_max_legs(1);
                }
            }
            KeyCode::Char('-') | KeyCode::Char('_') if !is_repeat => {
                if self.guard_initialized() {
                    self.execute_adjust_fleet_max_legs(-1);
                }
            }
            KeyCode::Char('J') if doc_len > 0 => {
                self.doctor_scroll = (self.doctor_scroll + 1).min(doc_len - 1);
            }
            KeyCode::Char('K') => {
                self.doctor_scroll = self.doctor_scroll.saturating_sub(1);
            }
            KeyCode::PageDown if doc_len > 0 => {
                self.doctor_scroll = (self.doctor_scroll + 8).min(doc_len - 1);
            }
            KeyCode::PageUp => {
                self.doctor_scroll = self.doctor_scroll.saturating_sub(8);
            }
            KeyCode::Home => {
                self.doctor_scroll = 0;
            }
            KeyCode::End if doc_len > 0 => {
                self.doctor_scroll = doc_len - 1;
            }
            KeyCode::Char('L') if !is_repeat => {
                if !self.guard_initialized() {
                    return;
                }
                self.execute_extend_lease();
            }
            KeyCode::Char('P') if !is_repeat => {
                if !self.guard_initialized() {
                    return;
                }
                self.execute_toggle_pause();
            }
            KeyCode::Char('S') if !is_repeat => {
                if !self.guard_initialized() {
                    return;
                }
                self.input_mode = InputMode::StopConfirmModal;
            }
            _ => {}
        }
    }

    fn guard_initialized(&mut self) -> bool {
        if !self.snapshot.initialized {
            self.anim.push_toast(
                ToastKind::Warning,
                "Not Initialized",
                "Initialize HX_HOME first (e.g. `hx goal new`) or launch `hx tui --demo`",
            );
            return false;
        }
        true
    }

    /// Handles mouse clicks and wheel scrolling against registered UI hitboxes.
    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        if self.input_mode != InputMode::Normal {
            return;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.handle_mouse_scroll(mouse.column, mouse.row, -1);
                return;
            }
            MouseEventKind::ScrollDown => {
                self.handle_mouse_scroll(mouse.column, mouse.row, 1);
                return;
            }
            MouseEventKind::Down(MouseButton::Left) => {}
            _ => return,
        }
        let col = mouse.column;
        let row = mouse.row;
        let clicked = self
            .hitboxes
            .iter()
            .rev()
            .find(|(rect, _)| {
                col >= rect.x
                    && col < rect.x.saturating_add(rect.width)
                    && row >= rect.y
                    && row < rect.y.saturating_add(rect.height)
            })
            .map(|(_, target)| target.clone());

        if let Some(target) = clicked {
            match target {
                ClickTarget::NavTab(v) => self.switch_view(v),
                ClickTarget::FeedChip(f) => {
                    self.feed_filter = f;
                    self.feed_idx = 0;
                }
                ClickTarget::FeedRow(i) => self.feed_idx = i,
                ClickTarget::DecisionSubTab(t) => {
                    self.decision_tab = t;
                    self.blind_card_scroll = 0;
                }
                ClickTarget::ProposalRow(i) => self.proposal_idx = i,
                ClickTarget::ApprovalRow(i) => self.approval_idx = i,
                ClickTarget::LegRow(i) => {
                    if self.leg_idx != i {
                        self.leg_idx = i;
                        self.debrief_scroll = 0;
                    }
                }
                ClickTarget::DebriefSubTab(t) => {
                    self.debrief_tab = t;
                    self.debrief_scroll = 0;
                }
                ClickTarget::CockpitDecisionCard => self.switch_view(ViewId::Decisions),
                ClickTarget::CockpitFeedRow(i) => self.cockpit_feed_idx = i,
                ClickTarget::SlotRow(i) => self.slot_idx = i,
            }
        }
    }

    fn handle_mouse_scroll(&mut self, col: u16, row: u16, dir: i32) {
        match self.view {
            ViewId::Cockpit => {
                let len = self.snapshot.team_feed.items.len();
                if dir > 0 && len > 0 {
                    self.cockpit_feed_idx = (self.cockpit_feed_idx + 1).min(len - 1);
                } else if dir < 0 {
                    self.cockpit_feed_idx = self.cockpit_feed_idx.saturating_sub(1);
                }
            }
            ViewId::Feed => {
                let len = self.filtered_feed_items().len();
                if dir > 0 && len > 0 {
                    self.feed_idx = (self.feed_idx + 1).min(len - 1);
                } else if dir < 0 {
                    self.feed_idx = self.feed_idx.saturating_sub(1);
                }
            }
            ViewId::Decisions => match self.decision_tab {
                DecisionTab::Proposals => {
                    let len = self.snapshot.waiting_proposals.len();
                    if dir > 0 && len > 0 {
                        self.proposal_idx = (self.proposal_idx + 1).min(len - 1);
                    } else if dir < 0 {
                        self.proposal_idx = self.proposal_idx.saturating_sub(1);
                    }
                }
                DecisionTab::Approvals => {
                    let len = self.snapshot.approvals.len();
                    if dir > 0 && len > 0 {
                        self.approval_idx = (self.approval_idx + 1).min(len - 1);
                    } else if dir < 0 {
                        self.approval_idx = self.approval_idx.saturating_sub(1);
                    }
                }
                DecisionTab::BlindRate => {
                    if dir > 0 {
                        self.blind_card_scroll = self
                            .blind_card_scroll
                            .saturating_add(2)
                            .min(self.blind_card_max_scroll);
                    } else if dir < 0 {
                        self.blind_card_scroll = self.blind_card_scroll.saturating_sub(2);
                    }
                }
            },
            ViewId::Strategist => {
                self.strategist_follow_bottom = false;
                if dir > 0 {
                    self.strategist_scroll = self
                        .strategist_scroll
                        .saturating_add(2)
                        .min(self.strategist_max_scroll);
                } else if dir < 0 {
                    self.strategist_scroll = self.strategist_scroll.saturating_sub(2);
                }
            }
            ViewId::Legs => {
                let over_roster = self.legs_roster_rect.is_some_and(|r| {
                    col >= r.x
                        && col < r.x.saturating_add(r.width)
                        && row >= r.y
                        && row < r.y.saturating_add(r.height)
                });
                if over_roster {
                    let len = self.snapshot.legs.len();
                    if dir > 0 && len > 0 {
                        let next = (self.leg_idx + 1).min(len - 1);
                        if next != self.leg_idx {
                            self.leg_idx = next;
                            self.debrief_scroll = 0;
                        }
                    } else if dir < 0 {
                        let next = self.leg_idx.saturating_sub(1);
                        if next != self.leg_idx {
                            self.leg_idx = next;
                            self.debrief_scroll = 0;
                        }
                    }
                } else if dir > 0 {
                    self.debrief_scroll = self
                        .debrief_scroll
                        .saturating_add(2)
                        .min(self.debrief_max_scroll);
                } else if dir < 0 {
                    self.debrief_scroll = self.debrief_scroll.saturating_sub(2);
                }
            }
            ViewId::System => {
                let over_doctor = self.system_doctor_rect.is_some_and(|r| {
                    col >= r.x
                        && col < r.x.saturating_add(r.width)
                        && row >= r.y
                        && row < r.y.saturating_add(r.height)
                });
                if over_doctor {
                    let len = self.snapshot.doctor_rows.len();
                    if dir > 0 && len > 0 {
                        self.doctor_scroll = (self.doctor_scroll + 1).min(len - 1);
                    } else if dir < 0 {
                        self.doctor_scroll = self.doctor_scroll.saturating_sub(1);
                    }
                } else {
                    let len = self.snapshot.slots.len();
                    if dir > 0 && len > 0 {
                        self.slot_idx = (self.slot_idx + 1).min(len - 1);
                    } else if dir < 0 {
                        self.slot_idx = self.slot_idx.saturating_sub(1);
                    }
                }
            }
        }
    }

    fn execute_palette_command(&mut self, id: &str) {
        match id {
            "view_cockpit" => self.switch_view(ViewId::Cockpit),
            "view_feed" => self.switch_view(ViewId::Feed),
            "view_decisions" => self.switch_view(ViewId::Decisions),
            "view_rate" => {
                self.decision_tab = DecisionTab::BlindRate;
                self.switch_view(ViewId::Decisions);
            }
            "view_strategist" => self.switch_view(ViewId::Strategist),
            "view_legs" => self.switch_view(ViewId::Legs),
            "view_system" => self.switch_view(ViewId::System),
            "refresh" => {
                self.refresh();
                self.anim
                    .push_toast(ToastKind::Info, "Refreshed", "Reloaded ledger truth");
            }
            "lease_12h" => {
                if self.guard_initialized() {
                    self.execute_extend_lease();
                }
            }
            "toggle_pause" => {
                if self.guard_initialized() {
                    self.execute_toggle_pause();
                }
            }
            "toggle_stop" => {
                if self.guard_initialized() {
                    self.input_mode = InputMode::StopConfirmModal;
                }
            }
            "strat_mode" => {
                if self.guard_initialized() {
                    self.execute_toggle_strategist_mode();
                }
            }
            "strat_enable" => {
                if self.guard_initialized() {
                    self.execute_toggle_strategist_enabled();
                }
            }
            "strat_reset" => {
                if self.guard_initialized() {
                    self.execute_reset_strategist_notebook();
                }
            }
            "fleet_up" => {
                if self.guard_initialized() {
                    self.execute_adjust_fleet_max_legs(1);
                }
            }
            "fleet_down" => {
                if self.guard_initialized() {
                    self.execute_adjust_fleet_max_legs(-1);
                }
            }
            "demo_tick" if self.demo_mode => {
                if self.guard_initialized() {
                    self.execute_demo_tick();
                }
            }
            "demo_tick" => {
                self.anim.push_toast(
                    ToastKind::Warning,
                    "Demo Only",
                    "Live simulation tick is available in --demo mode",
                );
            }
            "help" => self.input_mode = InputMode::HelpOverlay,
            "quit" => self.should_quit = true,
            _ => {}
        }
    }

    // -----------------------------------------------------------------------
    // Ledger Action Executors (with Flash + Toast feedback)
    // -----------------------------------------------------------------------

    pub fn execute_accept_proposal(&mut self, proposal_id: &str) {
        match action_accept_proposal(&self.home, proposal_id) {
            Ok(msg) => {
                self.refresh();
                self.anim.trigger_flash("proposals");
                self.anim.trigger_flash("pools");
                self.anim
                    .push_toast(ToastKind::Success, "Proposal Accepted", msg);
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "Accept Failed", err.to_string());
            }
        }
    }

    pub fn execute_reject_proposal(&mut self, proposal_id: &str, reason: Option<&str>) {
        match action_reject_proposal(&self.home, proposal_id, reason) {
            Ok(msg) => {
                self.refresh();
                self.anim.trigger_flash("proposals");
                self.anim
                    .push_toast(ToastKind::Decision, "Proposal Rejected", msg);
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "Reject Failed", err.to_string());
            }
        }
    }

    pub fn execute_approve_pending(&mut self, item: &crate::data::PendingApproval) {
        match action_approve_pending(&self.home, item) {
            Ok(msg) => {
                self.refresh();
                self.anim.trigger_flash("approvals");
                self.anim.push_toast(ToastKind::Success, "Approved", msg);
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "Approve Failed", err.to_string());
            }
        }
    }

    pub fn execute_decline_pending(&mut self, item: &crate::data::PendingApproval) {
        match action_decline_pending(&self.home, item) {
            Ok(msg) => {
                self.refresh();
                self.anim.trigger_flash("approvals");
                self.anim.push_toast(ToastKind::Warning, "Declined", msg);
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "Decline Failed", err.to_string());
            }
        }
    }

    pub fn execute_blind_vote(&mut self, pick: &str) {
        if self.snapshot.owner_rating_minutes_budget > 0.0
            && self.snapshot.owner_rating_minutes_used >= self.snapshot.owner_rating_minutes_budget
        {
            self.anim.push_toast(
                ToastKind::Warning,
                "Weekly Budget Cap Reached",
                format!(
                    "Used {:.1}/{:.0} min this week — rating paused until budget resets",
                    self.snapshot.owner_rating_minutes_used,
                    self.snapshot.owner_rating_minutes_budget
                ),
            );
            return;
        }
        let Some(pair) = self.current_blind_pair().cloned() else {
            self.anim.push_toast(
                ToastKind::Info,
                "Queue Clear",
                "All blind A/B pairs are rated",
            );
            return;
        };
        match action_record_blind_rating(&self.home, &pair, pick) {
            Ok(msg) => {
                self.blind_card_scroll = 0;
                self.refresh();
                self.anim.trigger_flash("blind_rate");
                self.anim
                    .push_toast(ToastKind::Success, "Blind Vote Recorded", msg);
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "Rating Failed", err.to_string());
            }
        }
    }

    pub fn execute_strategist_talk(&mut self, prompt: &str) {
        let Some(goal_id) = self.snapshot.active_goal_id.clone() else {
            self.anim.push_toast(
                ToastKind::Warning,
                "No Active Goal",
                "Record a goal charter first (hx goal new)",
            );
            return;
        };
        let provider = self.snapshot.strategist_provider.clone();
        match action_strategist_talk(&self.home, &goal_id, &provider, prompt, self.demo_mode) {
            Ok(report) => {
                self.local_owner_bubbles.push(StrategistBubble {
                    role: "owner".to_string(),
                    ts: chrono::Utc::now().to_rfc3339(),
                    run_id: None,
                    text: prompt.to_string(),
                    cited_ids: extract_cited_ids(prompt),
                });
                self.strategist_follow_bottom = true;
                self.refresh();
                self.anim.trigger_flash("strategist");
                let extra = if !report.proposal_outcomes.is_empty() {
                    format!(" ({} proposal staged)", report.proposal_outcomes.len())
                } else {
                    String::new()
                };
                self.anim.push_toast(
                    ToastKind::Discovery,
                    "Strategist Replied",
                    format!("Run {} completed{extra}", report.run_id),
                );
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "Talk Failed", err.to_string());
            }
        }
    }

    pub fn execute_toggle_strategist_enabled(&mut self) {
        let Some(goal_id) = self.snapshot.active_goal_id.clone() else {
            self.anim.push_toast(
                ToastKind::Warning,
                "No Active Goal",
                "Record a goal charter first (hx goal new)",
            );
            return;
        };
        match action_toggle_strategist_enabled(
            &self.home,
            &goal_id,
            self.snapshot.strategist_enabled,
        ) {
            Ok(now_enabled) => {
                self.refresh();
                self.anim.trigger_flash("strategist");
                self.anim.push_toast(
                    ToastKind::Decision,
                    "Strategist Updated",
                    if now_enabled {
                        format!("Enabled strategist on {goal_id}")
                    } else {
                        format!("Disabled strategist on {goal_id}")
                    },
                );
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "Toggle Failed", err.to_string());
            }
        }
    }

    pub fn execute_toggle_strategist_mode(&mut self) {
        let Some(goal_id) = self.snapshot.active_goal_id.clone() else {
            self.anim.push_toast(
                ToastKind::Warning,
                "No Active Goal",
                "Record a goal charter first (hx goal new)",
            );
            return;
        };
        match action_toggle_strategist_mode(&self.home, &goal_id, self.snapshot.strategist_mode) {
            Ok(next_mode) => {
                self.refresh();
                self.anim.trigger_flash("strategist");
                self.anim.push_toast(
                    ToastKind::Decision,
                    "Strategist Mode",
                    format!("Switched {goal_id} to '{}' mode", next_mode.as_str()),
                );
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "Mode Switch Failed", err.to_string());
            }
        }
    }

    pub fn execute_reset_strategist_notebook(&mut self) {
        let Some(goal_id) = self.snapshot.active_goal_id.clone() else {
            self.anim.push_toast(
                ToastKind::Warning,
                "No Active Goal",
                "Record a goal charter first (hx goal new)",
            );
            return;
        };
        let provider = self.snapshot.strategist_provider.clone();
        match action_reset_strategist_notebook(&self.home, &goal_id, &provider) {
            Ok(hash) => {
                self.refresh();
                self.anim.trigger_flash("strategist");
                self.anim.push_toast(
                    ToastKind::Info,
                    "Notebook Compacted",
                    format!("Reset session ({})", take_chars(&hash, 10)),
                );
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "Reset Failed", err.to_string());
            }
        }
    }

    pub fn execute_leg_debrief(&mut self, prompt: &str) {
        let Some(leg) = self.snapshot.legs.get(self.leg_idx).cloned() else {
            return;
        };
        match action_run_leg_debrief(&self.home, &leg.id, prompt, self.demo_mode) {
            Ok(res) => {
                self.refresh();
                self.anim.trigger_flash("legs");
                self.anim.push_toast(
                    ToastKind::Success,
                    "Debrief Recorded",
                    format!(
                        "{} on {} ({}, isolated)",
                        res.debrief_id,
                        res.leg_id,
                        res.mode.as_str()
                    ),
                );
            }
            Err(err) => {
                self.anim.trigger_flash("debrief_guard");
                self.anim
                    .push_toast(ToastKind::Danger, "Debrief Refused", err.to_string());
            }
        }
    }

    pub fn execute_adjust_selected_slot_share(&mut self, delta: f64) {
        let Some(st) = self.snapshot.slots.get(self.slot_idx).cloned() else {
            self.anim.push_toast(
                ToastKind::Warning,
                "No Slot Selected",
                "No provider slots available",
            );
            return;
        };
        let next_pct = (st.slot.share_pct + delta).clamp(0.0, 100.0);
        match action_set_slot_share_pct(&self.home, &st.slot.slot_id, next_pct) {
            Ok(msg) => {
                self.refresh();
                self.anim.trigger_flash("pools");
                self.anim
                    .push_toast(ToastKind::Decision, "Slot Quota Cap", msg);
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "Slot Update Failed", err.to_string());
            }
        }
    }

    pub fn execute_toggle_selected_slot_enabled(&mut self) {
        let Some(st) = self.snapshot.slots.get(self.slot_idx).cloned() else {
            self.anim.push_toast(
                ToastKind::Warning,
                "No Slot Selected",
                "No provider slots available",
            );
            return;
        };
        let next_enabled = !st.slot.enabled;
        match action_toggle_slot_enabled(&self.home, &st.slot.slot_id, next_enabled) {
            Ok(msg) => {
                self.refresh();
                self.anim.trigger_flash("pools");
                self.anim.push_toast(
                    if next_enabled {
                        ToastKind::Success
                    } else {
                        ToastKind::Warning
                    },
                    "Slot Pool Updated",
                    msg,
                );
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "Slot Toggle Failed", err.to_string());
            }
        }
    }

    pub fn execute_adjust_fleet_max_legs(&mut self, delta: i32) {
        let cur = self.snapshot.fleet_config.max_total_legs as i32;
        let next = (cur + delta).clamp(1, 16) as u32;
        match action_set_fleet_max_legs(&self.home, next) {
            Ok(msg) => {
                self.refresh();
                self.anim.trigger_flash("pools");
                self.anim.push_toast(ToastKind::Decision, "Fleet Dial", msg);
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "Fleet Dial Failed", err.to_string());
            }
        }
    }

    pub fn execute_extend_lease(&mut self) {
        match action_extend_lease_12h(&self.home) {
            Ok(msg) => {
                self.refresh();
                self.anim.trigger_flash("controls");
                self.anim
                    .push_toast(ToastKind::Success, "Lease Extended", msg);
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "Lease Failed", err.to_string());
            }
        }
    }

    pub fn execute_toggle_pause(&mut self) {
        let paused = self
            .snapshot
            .status
            .as_ref()
            .is_some_and(|s| s.controls.paused);
        match action_toggle_pause(&self.home, paused) {
            Ok(msg) => {
                self.refresh();
                self.anim.trigger_flash("controls");
                self.anim.push_toast(
                    if paused {
                        ToastKind::Success
                    } else {
                        ToastKind::Warning
                    },
                    if paused { "Resumed" } else { "Paused" },
                    msg,
                );
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "Control Failed", err.to_string());
            }
        }
    }

    pub fn execute_toggle_stop(&mut self) {
        let stop_present = self
            .snapshot
            .status
            .as_ref()
            .is_some_and(|s| s.controls.stop_file_present);
        match action_toggle_stop(&self.home, stop_present) {
            Ok(msg) => {
                self.refresh();
                self.anim.trigger_flash("controls");
                self.anim.push_toast(
                    if stop_present {
                        ToastKind::Success
                    } else {
                        ToastKind::Danger
                    },
                    if stop_present {
                        "STOP Cleared"
                    } else {
                        "STOP Engaged"
                    },
                    msg,
                );
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "STOP Failed", err.to_string());
            }
        }
    }

    pub fn execute_demo_tick(&mut self) {
        match simulate_demo_tick(&self.home, self.demo_tick_count) {
            Ok(msg) => {
                self.demo_tick_count += 1;
                self.refresh();
                self.anim.trigger_flash("cockpit");
                self.anim
                    .push_toast(ToastKind::Discovery, "Live Telemetry Tick", msg);
            }
            Err(err) => {
                self.anim
                    .push_toast(ToastKind::Danger, "Demo Tick Failed", err.to_string());
            }
        }
    }
}

/// Applies text-editing keystrokes to a single-line composer buffer while rejecting `Ctrl+`/`Alt+`
/// character chords (supporting `Ctrl+U` clear and `Ctrl+W` delete last word).
fn apply_composer_key(input: &mut String, key: KeyEvent) -> bool {
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return match key.code {
            KeyCode::Char('u') | KeyCode::Char('U') => {
                input.clear();
                true
            }
            KeyCode::Char('w') | KeyCode::Char('W') => {
                while input.ends_with(char::is_whitespace) {
                    input.pop();
                }
                while input.chars().last().is_some_and(|c| !c.is_whitespace()) {
                    input.pop();
                }
                true
            }
            _ => false,
        };
    }
    if key.modifiers.contains(KeyModifiers::ALT) {
        return false;
    }
    match key.code {
        KeyCode::Backspace => {
            input.pop();
            true
        }
        KeyCode::Char(ch) => {
            input.push(ch);
            true
        }
        _ => false,
    }
}

fn fuzzy_match(needle: &str, haystack: &str) -> bool {
    let mut chars = needle.chars();
    let Some(mut cur) = chars.next() else {
        return true;
    };
    for h in haystack.chars() {
        if h == cur {
            if let Some(next) = chars.next() {
                cur = next;
            } else {
                return true;
            }
        }
    }
    false
}
