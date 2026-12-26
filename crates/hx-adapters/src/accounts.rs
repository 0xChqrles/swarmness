//! The owner's accounts: their folders, their limits, and which one the next session uses.
//!
//! hx never sees a sign-in. It gives every account its own folder, starts the tool's own login
//! command there, and asks the tool afterwards whether it worked.

use std::collections::BTreeMap;
use std::env;
use std::fs::{self, DirBuilder, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use fs2::FileExt;
use hx_core::keeper::SessionEnd;
use serde::{Deserialize, Serialize};

use crate::adapter::{run_command_with_timeout, Adapter};
use crate::agy::{AgyAdapter, AgyAdapterConfig};
use crate::claude::{extract_version_token, ClaudeAdapter, ClaudeAdapterConfig, QuotaProbeMode};
use crate::codex::{CodexAdapter, CodexAdapterConfig};
use crate::env::{is_forbidden_api_key_var, AllowListEnvBuilder, EnvConfig};
use crate::error::{AdapterError, Result};
use crate::types::{
    LimitWhat, NormalEventKind, ParsedStream, ProviderKind, QuotaProbeRow, PAID_USAGE,
};
use crate::wall::SANDBOX_EXEC;

/// Also the order in which accounts are listed.
pub const VENDORS: [ProviderKind; 3] =
    [ProviderKind::Claude, ProviderKind::Codex, ProviderKind::Agy];

/// How long an account rests when nobody said when it opens again (PROPOSED).
const REST: TimeDelta = TimeDelta::minutes(10);

/// Why an account rests after a session that failed.
pub const FAILED_LAST: &str = "the last session failed";

/// From this part on a window counts as used up; the vendors round.
const USED_UP: f64 = 0.995;

/// `accounts/<id>.json`. Several sessions and several goals use an account at the same time, so it is
/// only changed under the lock of [`locked`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub vendor: ProviderKind,
    pub signed_in: bool,
    /// When the owner signed in here last. A session from before then says nothing about it.
    #[serde(default)]
    pub signed_in_at: Option<DateTime<Utc>>,
    /// The sign-in that the tool has on this Mac anyway. hx names no folder to the tool then: to
    /// name the usual one is not the same.
    #[serde(default)]
    pub already_here: bool,
    pub limits: Limits,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    /// The used part, from 0.0 to 1.0, of the fullest window that the tool reported.
    pub used: Option<f64>,
    /// When that window starts again.
    pub resets_at: Option<DateTime<Utc>>,
    pub last_start: Option<DateTime<Utc>>,
    /// When the tool was last asked about its limits.
    #[serde(default)]
    pub read_at: Option<DateTime<Utc>>,
    /// The vendor said then that it would bill usage beyond the plan.
    #[serde(default)]
    pub is_paid: bool,
    /// By model as it was named; `""` when none was named.
    pub closed: BTreeMap<String, Closed>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Closed {
    pub until: DateTime<Utc>,
    pub why: String,
}

impl Account {
    fn closed(&self, model: &str, now: DateTime<Utc>) -> Option<&Closed> {
        self.limits.closed.get(model).filter(|c| c.until > now)
    }

    /// Until when hx does not even ask again whether paid usage is still on.
    fn paid_until(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let until = self.limits.read_at? + REST;
        (self.limits.is_paid && until > now).then_some(until)
    }

    /// Whether the tool has to be asked about its limits before a session starts.
    pub fn is_unread(&self, now: DateTime<Utc>) -> bool {
        self.limits.read_at.is_none_or(|at| at + REST <= now)
    }

    fn used(&self, now: DateTime<Utc>) -> f64 {
        match self.limits.resets_at {
            Some(reset) if reset <= now => 0.0,
            _ => self.limits.used.unwrap_or(0.0),
        }
    }
}

/// What a session is asked to be: a vendor or one account, with a model if one was named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Want {
    pub vendor: ProviderKind,
    pub account: Option<String>,
    pub model: Option<String>,
}

impl Want {
    /// `claude` or `claude-2`, with `/NAME` for a model.
    pub fn read(words: &str) -> Option<Self> {
        let (who, model) = match words.split_once('/') {
            Some((who, model)) => (who, Some(model)),
            None => (words, None),
        };
        if model.is_some_and(|m| m.is_empty() || m.starts_with('-')) {
            return None;
        }
        let vendor = VENDORS.into_iter().find(|v| v.as_str() == who);
        Some(Self {
            vendor: vendor.or_else(|| read_id(who).map(|(place, _)| VENDORS[place]))?,
            account: vendor.is_none().then(|| who.to_string()),
            model: model.map(str::to_string),
        })
    }

    /// Whether the account `id` is one of those that are asked for.
    pub fn fits(&self, id: &str) -> bool {
        match &self.account {
            Some(account) => account == id,
            None => is_account_of(self.vendor, id),
        }
    }

    /// Whether one of those accounts is usable, now or when a limit ends. Else nothing changes
    /// before the owner does something.
    pub fn can_be_met(&self, all: &[Account]) -> bool {
        let is_usable = |a: &Account| a.signed_in && !a.limits.is_paid;
        all.iter().any(|a| self.fits(&a.id) && is_usable(a))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    Use(String),
    Wait {
        until: Option<DateTime<Utc>>,
        why: String,
    },
    Never(String),
}

/// Of the open accounts the one with the fewest sessions in `running`, then the lowest used part, then
/// the longest rest.
pub fn pick(
    all: &[Account],
    running: &BTreeMap<String, usize>,
    want: Option<&Want>,
    now: DateTime<Utc>,
) -> Pick {
    let model = want.and_then(|w| w.model.as_deref()).unwrap_or("");
    let suited: Vec<&Account> = all
        .iter()
        .filter(|a| want.is_none_or(|w| w.fits(&a.id)))
        .collect();
    let Some(first) = suited.first() else {
        return Pick::Never(match want {
            Some(Want {
                account: Some(id), ..
            }) => format!("there is no account {id}"),
            Some(w) => format!("no account of {} is connected", w.vendor),
            None => "no account is connected".to_string(),
        });
    };
    let wait = |until, why: &str| Pick::Wait {
        until,
        why: why.to_string(),
    };

    let signed_in: Vec<&Account> = suited.iter().copied().filter(|a| a.signed_in).collect();
    if signed_in.is_empty() {
        return wait(None, &format!("{} is signed out", first.id));
    }
    let unpaid: Vec<&Account> = signed_in
        .iter()
        .copied()
        .filter(|a| a.paid_until(now).is_none())
        .collect();
    if unpaid.is_empty() {
        let next = signed_in.iter().filter_map(|a| a.paid_until(now)).min();
        return wait(next, "paid extra usage is on");
    }
    let sessions = |a: &Account| running.get(&a.id).copied().unwrap_or_default();
    let open = unpaid.iter().filter(|a| a.closed(model, now).is_none());
    let next = open.min_by(|a, b| {
        sessions(a)
            .cmp(&sessions(b))
            .then(a.used(now).total_cmp(&b.used(now)))
            .then(a.limits.last_start.cmp(&b.limits.last_start))
    });
    if let Some(next) = next {
        return Pick::Use(next.id.clone());
    }
    let closed = unpaid.iter().filter_map(|a| a.closed(model, now));
    let next = closed.min_by_key(|c| c.until);
    wait(next.map(|c| c.until), next.map_or("", |c| &c.why))
}

type Windows<'a> = BTreeMap<&'a str, (f64, Option<DateTime<Utc>>)>;

/// Later readings of a window replace earlier ones.
fn windows(seen: &[QuotaProbeRow], now: DateTime<Utc>) -> Windows<'_> {
    seen.iter()
        .filter(|row| row.resets_at.is_none_or(|t| t > now))
        .filter_map(|row| Some((row.window.as_str(), (row.used_fraction?, row.resets_at))))
        .collect()
}

fn note_fullest(a: &mut Account, windows: &Windows) {
    if let Some((used, reset)) = windows.values().max_by(|x, y| x.0.total_cmp(&y.0)) {
        a.limits.used = Some(*used);
        a.limits.resets_at = *reset;
    }
}

/// Notes what the tool answered when it was asked about its limits.
pub fn note_limits(a: &mut Account, answer: &[QuotaProbeRow], now: DateTime<Utc>) {
    a.limits.read_at = Some(now);
    a.limits.is_paid = answer.iter().any(|row| row.window == PAID_USAGE);
    note_fullest(a, &windows(answer, now));
}

/// What a session that ended says about its account. `model` as it was named, `""` for none.
pub fn after(
    a: &mut Account,
    model: &str,
    started: DateTime<Utc>,
    end: SessionEnd,
    resets_at: Option<DateTime<Utc>>,
    seen: &[QuotaProbeRow],
    now: DateTime<Utc>,
) {
    let windows = windows(seen, now);
    note_fullest(a, &windows);

    a.limits.closed.retain(|_, c| c.until > now);
    let why = match end {
        SessionEnd::Limit => "limit reached",
        SessionEnd::Throttle => "too many requests",
        SessionEnd::Failed => FAILED_LAST,
        SessionEnd::SignedOut => {
            a.signed_in &= a.signed_in_at.is_some_and(|at| started < at);
            return;
        }
        SessionEnd::Ended | SessionEnd::Silent | SessionEnd::Stopped | SessionEnd::Lost => return,
    };
    // A reading of a full window is exact; the time in the tool's words is a clock without a date.
    let reset = windows
        .values()
        .filter(|(used, _)| *used >= USED_UP)
        .filter_map(|(_, reset)| *reset)
        .max()
        .or(resets_at)
        .filter(|t| end == SessionEnd::Limit && *t > now);
    let closed = Closed {
        until: reset.unwrap_or(now + REST),
        why: why.to_string(),
    };
    // Another session on this account may know better how long it lasts.
    if a.closed(model, now).is_none_or(|c| c.until < closed.until) {
        a.limits.closed.insert(model.to_string(), closed);
    }
}

/// How a session ended, when its limit resets, and the tool's own words.
///
/// `classify` is not used: it hides a limit behind one refused tool call.
pub fn how_it_ended(
    parsed: &ParsedStream,
    stderr: &str,
    exit_code: Option<i32>,
    signal: Option<i32>,
) -> (SessionEnd, Option<DateTime<Utc>>, Option<String>) {
    let events = || parsed.events.iter().map(|e| &e.kind);
    let last_text = events().rposition(|e| matches!(e, NormalEventKind::Text { .. }));
    let last_end_is_error = events().rev().find_map(|e| match e {
        NormalEventKind::End { is_error, .. } => Some(*is_error),
        _ => None,
    });
    let ended_well = exit_code == Some(0) && signal.is_none() && last_end_is_error != Some(true);
    // A complaint without a place in the stream, in a session that answered and ended well, is
    // something the tool got over.
    let got_over = ended_well && last_text.is_some();

    if let Some(words) = parsed.auth_error.as_ref().filter(|_| !got_over) {
        return (SessionEnd::SignedOut, None, Some(shortened(words)));
    }

    // After a limit the model may go on: only what comes after its last text ended the session.
    let limits: Vec<_> = events()
        .skip(last_text.map_or(0, |n| n + 1))
        .filter_map(|e| match e {
            NormalEventKind::Limit {
                what,
                resets_at,
                raw_text,
                ..
            } => Some((*what, *resets_at, raw_text)),
            _ => None,
        })
        .collect();
    let plan_limits: Vec<_> = limits
        .iter()
        .filter(|(what, ..)| *what == LimitWhat::Quota)
        .collect();
    if let Some((_, _, words)) = plan_limits.last() {
        let times = || plan_limits.iter().filter_map(|(_, reset, _)| *reset);
        // A time that the tool sent as data is exact; the one in its words is a clock without a date.
        let exact =
            times().filter(|t| parsed.quota_samples.iter().any(|s| s.resets_at == Some(*t)));
        let reset = exact.max().or(times().max());
        return (SessionEnd::Limit, reset, Some(shortened(words)));
    }
    if let Some((_, _, words)) = limits
        .iter()
        .rfind(|(.., words)| !(got_over && stderr.contains(words.as_str())))
    {
        return (SessionEnd::Throttle, None, Some(shortened(words)));
    }

    if ended_well {
        return (SessionEnd::Ended, None, None);
    }
    let last_line = || stderr.lines().rev().map(str::trim).find(|l| !l.is_empty());
    let words = parsed.last_error.as_deref().or_else(last_line);
    (SessionEnd::Failed, None, words.map(shortened))
}

/// These words go into a record and on a screen.
fn shortened(words: &str) -> String {
    words.trim().chars().take(500).collect()
}

/// All connected accounts, Claude first, then by number.
pub fn load(root: &Path) -> Result<Vec<Account>> {
    let entries = match fs::read_dir(root.join("accounts")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut found = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        let id = name.to_str().and_then(|n| n.strip_suffix(".json"));
        if let Some((id, order)) = id.and_then(|id| Some((id, read_id(id)?))) {
            found.push((order, read_account(root, id)?));
        }
    }
    found.sort_by_key(|(order, _)| *order);
    Ok(found.into_iter().map(|(_, account)| account).collect())
}

fn read_account(root: &Path, id: &str) -> Result<Account> {
    let file = account_folder(root, id).with_extension("json");
    let account: Account = serde_json::from_slice(&fs::read(&file)?)?;
    if account.id != id || !is_account_of(account.vendor, id) {
        return Err(AdapterError::InvalidConfig(format!(
            "{} holds the account {}",
            file.display(),
            account.id
        )));
    }
    Ok(account)
}

/// Runs `change` alone, over all goals: between a reading and the writing after it nobody else writes.
fn locked<T>(root: &Path, change: impl FnOnce() -> Result<T>) -> Result<T> {
    let lock = File::create(root.join("accounts/.lock"))?;
    lock.lock_exclusive()?;
    let done = change();
    // Closing the file is not enough: a program that is being started at this moment has it too.
    let _ = FileExt::unlock(&lock);
    done
}

fn write_account(root: &Path, a: &Account) -> Result<()> {
    let file = account_folder(root, &a.id).with_extension("json");
    let new = file.with_extension("json.new");
    fs::write(&new, serde_json::to_vec_pretty(a)?)?;
    Ok(fs::rename(&new, &file)?)
}

fn account_folder(root: &Path, id: &str) -> PathBuf {
    root.join("accounts").join(id)
}

/// `claude-2` is the vendor's place in `VENDORS` and 2. Ids become file names: nothing else passes.
fn read_id(id: &str) -> Option<(usize, u32)> {
    let (vendor, number) = id.split_once('-')?;
    let place = VENDORS.iter().position(|v| v.as_str() == vendor)?;
    let number = number.parse().ok()?;
    (id == format!("{vendor}-{number}")).then_some((place, number))
}

fn is_account_of(vendor: ProviderKind, id: &str) -> bool {
    read_id(id).is_some_and(|(place, _)| VENDORS[place] == vendor)
}

/// The names that the owner reads.
pub fn shown(vendor: ProviderKind) -> &'static str {
    match vendor {
        ProviderKind::Claude => "Claude",
        ProviderKind::Codex => "ChatGPT",
        ProviderKind::Agy => "Antigravity",
    }
}

/// A sign-in under way: the caller runs `login` in the owner's terminal, then calls `finish`.
pub struct Connecting {
    pub login: Command,
    account: Account,
    tool: PathBuf,
    root: PathBuf,
}

/// Takes the sign-in that the tool already has on this Mac. There is one at most for each tool.
pub fn use_present(root: &Path, vendor: ProviderKind) -> Result<Account> {
    let is_it = |a: &Account| a.vendor == vendor && a.already_here;
    if let Some(known) = load(root)?.into_iter().find(is_it) {
        return Ok(known);
    }
    let tool = installed(vendor)?;
    let account = Account {
        id: new_id(root, vendor),
        vendor,
        signed_in: true,
        signed_in_at: None,
        already_here: true,
        limits: Limits::default(),
    };
    // It stays empty, but the wall of a session names it.
    make_folder(&account_folder(root, &account.id))?;
    if !is_signed_in(&tool, &account, root)? {
        let name = shown(vendor);
        let words = format!("{name} is not signed in on this Mac yet. Choose Add {name}.");
        return Err(AdapterError::Plain(words));
    }
    locked(root, || write_account(root, &account))?;
    Ok(account)
}

/// A call is the owner's yes. `id` is an account that is there; without one a new account is made.
pub fn connect(root: &Path, vendor: ProviderKind, id: Option<&str>) -> Result<Connecting> {
    let tool = installed(vendor)?;
    let id = match id {
        Some(id) if !is_account_of(vendor, id) => {
            return Err(AdapterError::InvalidConfig(format!(
                "{id} is not an account of {vendor}"
            )))
        }
        Some(id) => id.to_string(),
        None => new_id(root, vendor),
    };
    let already_here = read_account(root, &id).is_ok_and(|known| known.already_here);
    let account = Account {
        id,
        vendor,
        signed_in: true,
        signed_in_at: None,
        already_here,
        limits: Limits::default(),
    };
    let folder = account_folder(root, &account.id);
    make_folder(&folder)?;
    if vendor == ProviderKind::Codex && !already_here {
        // Else the sign-in goes into the keychain, where all accounts are together.
        let config = folder.join("config.toml");
        if !config.exists() {
            fs::write(config, "cli_auth_credentials_store = \"file\"\n")?;
        }
    }

    let mut login = Command::new(&tool);
    match vendor {
        ProviderKind::Claude => login.args(["auth", "login"]),
        ProviderKind::Codex | ProviderKind::Agy => login.arg("login"),
    };
    for (name, _) in env::vars_os() {
        if is_forbidden_api_key_var(&name.to_string_lossy()) {
            login.env_remove(name);
        }
    }
    login.envs(account_env(&account, &folder, &real_home()?));

    Ok(Connecting {
        login,
        account,
        tool,
        root: root.to_path_buf(),
    })
}

/// The first number without an account.
fn new_id(root: &Path, vendor: ProviderKind) -> String {
    let is_free = |id: &String| !account_folder(root, id).with_extension("json").exists();
    let mut ids = (1..).map(|number| format!("{vendor}-{number}"));
    ids.find(is_free).unwrap_or_default()
}

impl Connecting {
    /// Asks the tool for its status and writes `<id>.json`.
    pub fn finish(self) -> Result<Account> {
        let Self {
            account,
            tool,
            root,
            ..
        } = self;
        if !is_signed_in(&tool, &account, &root)? {
            return Err(AdapterError::Plain(
                "The sign-in did not finish. Enter tries again.".to_string(),
            ));
        }
        locked(&root, || {
            // A new sign-in does not open a limit again.
            let known = read_account(&root, &account.id).ok();
            let limits = known.map(|known| known.limits).unwrap_or_default();
            let account = Account {
                signed_in_at: Some(Utc::now()),
                limits,
                ..account
            };
            write_account(&root, &account)?;
            Ok(account)
        })
    }
}

fn is_signed_in(tool: &Path, account: &Account, root: &Path) -> Result<bool> {
    let mut status = Command::new(tool);
    status.args(match account.vendor {
        ProviderKind::Claude => ["auth", "status", "--json"].as_slice(),
        ProviderKind::Codex => ["login", "status"].as_slice(),
        ProviderKind::Agy => ["login", "--status"].as_slice(),
    });
    let answer = ask_tool(&mut status, account, &account_folder(root, &account.id))?;
    Ok(says_signed_in(&answer))
}

/// The exit code first. The answer can name the owner, so it is never shown. Only Claude also answers in JSON.
fn says_signed_in(answer: &Output) -> bool {
    let json: Option<serde_json::Value> = serde_json::from_slice(&answer.stdout).ok();
    answer.status.success() && json.is_none_or(|j| j["loggedIn"] != false)
}

/// `HX_TOOL_DIR` replaces the search, for the tests.
pub fn tool_path(vendor: ProviderKind) -> Option<PathBuf> {
    let folders = env::var_os("HX_TOOL_DIR").unwrap_or_else(|| search_path().into());
    env::split_paths(&folders)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(vendor.as_str()))
        .find(|tool| can_start(tool))
}

/// Whether there is a program that can be started.
pub fn can_start(program: &Path) -> bool {
    fs::metadata(program).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn installed(vendor: ProviderKind) -> Result<PathBuf> {
    tool_path(vendor).ok_or_else(|| {
        AdapterError::Plain(format!(
            "{}'s tool is not installed. Install it, then try again.",
            shown(vendor)
        ))
    })
}

/// The owner's PATH, and the folders where the tools usually are: a program that was not started
/// from a shell does not have them.
fn search_path() -> String {
    let present = env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
    let mut folders: Vec<String> = present.split(':').map(String::from).collect();
    let home = env::var("HOME").unwrap_or_default();
    for more in [
        format!("{home}/.local/bin"),
        format!("{home}/.cargo/bin"),
        "/opt/homebrew/bin".to_string(),
    ] {
        if !folders.contains(&more) {
            folders.push(more);
        }
    }
    folders.join(":")
}

fn real_home() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or_else(|| AdapterError::InvalidConfig("HOME is not set".to_string()))
}

/// What a program that hx starts for the owner finds: their own folder and programs, and none of the
/// other variables of the supervisor.
pub fn owner_env() -> Result<EnvConfig> {
    let var = |name: &str, or: &str| env::var(name).unwrap_or_else(|_| or.to_string());
    let user = var("USER", "");
    Ok(EnvConfig {
        path: search_path(),
        home: real_home()?.to_string_lossy().into_owned(),
        logname: user.clone(),
        user,
        lang: var("LANG", "en_US.UTF-8"),
        term: "dumb".to_string(),
        tmpdir: user_temp_dir(),
    })
}

/// Not the present TMPDIR: the supervisor's own is inside the closed folder.
fn user_temp_dir() -> String {
    Command::new("/usr/bin/getconf")
        .arg("DARWIN_USER_TEMP_DIR")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map_or_else(|| "/tmp".to_string(), |dir| dir.trim().to_string())
}

/// What makes the tool use this account and no other.
fn account_env(account: &Account, folder: &Path, home: &Path) -> BTreeMap<String, String> {
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let own = text(folder);
    let mut vars = BTreeMap::new();
    if account.already_here {
        return vars;
    }
    let mut set = |name: &str, value: String| vars.insert(name.to_string(), value);
    match account.vendor {
        ProviderKind::Claude => {
            set("CLAUDE_CONFIG_DIR", own);
        }
        ProviderKind::Codex => {
            set("CODEX_HOME", own);
        }
        // agy has no variable for its folder, so it gets another home; the build tools and git
        // still need the real one.
        ProviderKind::Agy => {
            set("HOME", own);
            set("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1".to_string());
            for (name, usual) in [
                ("CARGO_HOME", ".cargo"),
                ("RUSTUP_HOME", ".rustup"),
                ("GIT_CONFIG_GLOBAL", ".gitconfig"),
            ] {
                set(name, env::var(name).unwrap_or(text(&home.join(usual))));
            }
        }
    }
    vars
}

/// One short question to a tool, such as its version: no model call.
fn ask_tool(command: &mut Command, account: &Account, folder: &Path) -> Result<Output> {
    let vendor = account.vendor;
    let owner = owner_env()?;
    let mut vars = AllowListEnvBuilder::from_config(&owner);
    vars.extend(account_env(account, folder, Path::new(&owner.home)));
    command.env_clear().envs(vars.build(vendor.as_str())?);
    run_command_with_timeout(command, Duration::from_secs(30), Duration::from_secs(2))
        .map_err(|e| AdapterError::SpawnFailed(format!("{vendor}: {e}")))
}

fn make_folder(folder: &Path) -> Result<()> {
    Ok(DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?)
}

/// The only seam that the tests of the loop replace.
pub trait Tools: Send + Sync {
    fn accounts(&self) -> Result<Vec<Account>>;
    /// `wall` is the file that `Wall::write` made for this session.
    fn adapter(&self, a: &Account, wall: &Path) -> Result<Box<dyn Adapter>>;
    /// Changes what is on record of an account, and returns it as it is then.
    fn change(&self, id: &str, how: &mut dyn FnMut(&mut Account)) -> Result<Account>;
}

pub struct RealTools {
    pub root: PathBuf,
}

impl Tools for RealTools {
    fn accounts(&self) -> Result<Vec<Account>> {
        load(&self.root)
    }

    fn adapter(&self, a: &Account, wall: &Path) -> Result<Box<dyn Adapter>> {
        let tool = installed(a.vendor)?;
        let folder = account_folder(&self.root, &a.id);
        // The adapters put these first in every call, so every call of the tool is in the wall.
        let extra_args = vec![
            "-f".to_string(),
            wall.to_string_lossy().into_owned(),
            tool.to_string_lossy().into_owned(),
        ];
        let binary_path = PathBuf::from(SANDBOX_EXEC);

        let mut ask = Command::new(&binary_path);
        ask.args(&extra_args).arg("--version");
        let answer = ask_tool(&mut ask, a, &folder)?;
        if !answer.status.success() {
            return Err(AdapterError::SpawnFailed(format!(
                "{} --version: {}",
                a.vendor,
                String::from_utf8_lossy(&answer.stderr).trim()
            )));
        }
        // The tools update themselves: the version is noted, not demanded.
        let pinned_version = extract_version_token(&String::from_utf8_lossy(&answer.stdout));
        let doctor_passed_version = Some(pinned_version.clone());

        // Read from the vendor before a session starts (`note_limits`), and not asked of the owner.
        let overflow_attested_off = true;
        let signed_in = a.signed_in;
        let env_config = owner_env()?;
        let extra_env = account_env(a, &folder, Path::new(&env_config.home));
        Ok(match a.vendor {
            ProviderKind::Claude => Box::new(ClaudeAdapter::new(ClaudeAdapterConfig {
                binary_path,
                extra_args,
                pinned_version,
                doctor_passed_version,
                overflow_attested_off,
                signed_in,
                env_config,
                extra_env,
                disable_web_search: false,
                quota_probe_mode: QuotaProbeMode::Usage,
                ..Default::default()
            })),
            ProviderKind::Codex => Box::new(CodexAdapter::new(CodexAdapterConfig {
                binary_path,
                extra_args,
                pinned_version,
                doctor_passed_version,
                overflow_attested_off,
                signed_in,
                env_config,
                extra_env,
                disable_web_search: false,
                closed_by_hx: true,
                ..Default::default()
            })),
            ProviderKind::Agy => Box::new(AgyAdapter::new(AgyAdapterConfig {
                binary_path,
                extra_args,
                pinned_version,
                doctor_passed_version,
                overflow_attested_off,
                signed_in,
                env_config,
                extra_env,
                use_no_server: true,
                dangerously_skip_permissions: true,
                // The default would end every session after 15 minutes.
                print_timeout: None,
                ..Default::default()
            })),
        })
    }

    fn change(&self, id: &str, how: &mut dyn FnMut(&mut Account)) -> Result<Account> {
        locked(&self.root, || {
            let mut account = read_account(&self.root, id)?;
            how(&mut account);
            write_account(&self.root, &account)?;
            Ok(account)
        })
    }
}
