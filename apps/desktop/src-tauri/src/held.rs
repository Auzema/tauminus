// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Terminals that go on when the app ends (ADR 0053): what starts them, and
//! finding them again before the page asks which sessions there are.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tauminus_app::agents::AgentSessions;
use tauminus_app::guard_broker::{HelperSource as _, Target};
use tauminus_app::held::{HistoryLimit, Looks, Renewed, is_older, renew_older};
use tauminus_app::held_host::{HostShells, NoHelper};
use tauminus_app::ports::{KeptShells, PtyLauncher, ScreenModel};
use tauminus_app::{LocalShells, SessionManager, SessionSummary};
use tauminus_domain::agent_journal::HELPER_VERSION;
use tauminus_domain::hold::{Launch, Rgb, Secret, Upgrade};
use tauminus_domain::settings::Value;
use tauminus_domain::{HostId, SessionKind};
use tauminus_pty::{IntegratedPtyLauncher, NativeShellFinder, ShellIntegration};
use tokio::sync::watch;

use crate::guard::BundledHelpers;
use crate::ipc::{CommandError, ErrorCode};

/// The sessions of the app before this one, and whether they were looked for.
pub(crate) struct Kept {
    shells: Option<Arc<dyn KeptShells>>,
    /// The same on saved hosts.
    hosts: OnceLock<HostShells>,
    key: OwnKey,
    /// Where this app has the helpers for hosts.
    helpers: Option<PathBuf>,
    looked: watch::Sender<bool>,
    search: OnceLock<Search>,
    /// Whether those of this computer, and those on hosts, could be listed.
    here: tokio::sync::Mutex<Listed>,
    on_hosts: tokio::sync::Mutex<Listed>,
}

/// Where the sessions that are found go.
struct Search {
    shells: LocalShells,
    agents: Arc<AgentSessions>,
    screens: Arc<dyn ScreenModel>,
}

#[derive(Clone, Copy, Default)]
struct Listed {
    all: bool,
    /// When the last look ended.
    looked: Option<Instant>,
}

impl Listed {
    /// Whether to look, for one who asked then. A look that ended after that
    /// counts: every tab of a page asks, and one look may take long.
    fn wants_look(&self, asked: Instant) -> bool {
        !self.all && self.looked.is_none_or(|at| at < asked)
    }

    fn set(&mut self, all: bool) {
        *self = Self {
            all,
            looked: Some(Instant::now()),
        };
    }
}

/// Looks for the sessions before a page is told that they cannot be listed.
const LOOKS: u32 = 3;
const BETWEEN_LOOKS: Duration = Duration::from_millis(300);
/// A look that took this long is not worth another before the page asks.
const SLOW_LOOK: Duration = Duration::from_secs(5);

impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kept")
            .field("looked", &*self.looked.borrow())
            .finish_non_exhaustive()
    }
}

impl Kept {
    fn new(shells: Option<Arc<dyn KeptShells>>, key: OwnKey, helpers: Option<PathBuf>) -> Self {
        Self {
            shells,
            hosts: OnceLock::new(),
            key,
            helpers,
            looked: watch::Sender::new(false),
            search: OnceLock::new(),
            here: tokio::sync::Mutex::default(),
            on_hosts: tokio::sync::Mutex::default(),
        }
    }

    /// Waits until every session there is to go on with is known, or those of
    /// one `kind`. A page that asked before would open new shells in place of
    /// those. `false` when they could not be listed, now either.
    pub(crate) async fn known(&self, kind: Option<SessionKind>) -> bool {
        let (here, hosts) = match kind {
            None => (true, true),
            Some(SessionKind::Local) => (true, false),
            Some(SessionKind::Ssh) => (false, true),
            // Nothing keeps these, so one that is not here is gone.
            Some(SessionKind::Telnet | SessionKind::Serial | SessionKind::Mosh) => return true,
        };
        let asked = Instant::now();
        let _ = self.looked.subscribe().wait_for(|looked| *looked).await;
        // Those on hosts first: none of them waits for an answer.
        let hosts = !hosts || self.find_on_hosts(asked).await;
        let here = !here || self.find_here(asked).await;
        hosts && here
    }

    /// Looks for those on hosts if they could not be listed yet, and says
    /// whether they are known.
    async fn find_on_hosts(&self, asked: Instant) -> bool {
        let (Some(search), Some(hosts)) = (self.search.get(), self.hosts.get()) else {
            return true;
        };
        let mut listed = self.on_hosts.lock().await;
        if listed.wants_look(asked) {
            let agents = Some((&search.agents, &*search.screens));
            listed.set(hosts.restore(search.shells.sessions(), agents).await);
        }
        listed.all
    }

    /// The same for those of this computer.
    async fn find_here(&self, asked: Instant) -> bool {
        let (Some(search), Some(local)) = (self.search.get(), self.shells.clone()) else {
            return true;
        };
        let mut listed = self.here.lock().await;
        if listed.wants_look(asked) {
            let (shells, agents) = (search.shells.clone(), Arc::clone(&search.agents));
            let screens = Arc::clone(&search.screens);
            let work = move || shells.restore(&*local, Some((&agents, &*screens)));
            let all = tauri::async_runtime::spawn_blocking(work).await;
            listed.set(all.unwrap_or(false));
        }
        listed.all
    }

    /// What keeps terminals on saved hosts.
    pub(crate) fn on_hosts(&self) -> Option<&HostShells> {
        self.hosts.get()
    }

    fn set_looks(&self, looks: &Looks) {
        if let Some(shells) = &self.shells {
            shells.set_looks(looks);
        }
        if let Some(hosts) = self.hosts.get() {
            hosts.set_looks(looks);
        }
    }

    /// Looks for them, off the async workers.
    pub(crate) fn look(
        self: &Arc<Self>,
        shells: LocalShells,
        agents: Arc<AgentSessions>,
        screens: Arc<dyn ScreenModel>,
    ) {
        /// Says so however the search ends.
        struct Looked(Arc<Kept>);
        impl Drop for Looked {
            fn drop(&mut self) {
                self.0.looked.send_replace(true);
            }
        }
        let looked = Looked(Arc::clone(self));
        let _ = self.search.set(Search {
            shells,
            agents,
            screens,
        });
        tauri::async_runtime::spawn(async move {
            for look in 1..=LOOKS {
                let start = Instant::now();
                let hosts = looked.0.find_on_hosts(start).await;
                let known = looked.0.find_here(start).await && hosts;
                if known || look == LOOKS || start.elapsed() > SLOW_LOOK {
                    break;
                }
                tokio::time::sleep(BETWEEN_LOOKS).await;
            }
            drop(looked);
        });
    }
}

/// The terminals of one place that one release of the helper keeps.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KeptReleaseView {
    version: String,
    terminals: u32,
    /// They can go on with the one this app has.
    older: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KeptReleasesView {
    /// What this app starts terminals with.
    current: String,
    kept: Vec<KeptReleaseView>,
}

/// How an update of kept terminals went.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KeptRenewedView {
    updated: u32,
    /// Why each of the others stays as it is.
    failed: Vec<String>,
}

fn place(host: Option<String>) -> Result<Option<HostId>, CommandError> {
    let invalid = |error| CommandError::new(ErrorCode::InvalidArgument, format!("{error}"));
    host.map(|id| HostId::parse(&id).map_err(invalid))
        .transpose()
}

fn releases(all: &[SessionSummary], host: Option<&HostId>) -> Vec<KeptReleaseView> {
    let mut kept: Vec<KeptReleaseView> = Vec::new();
    for one in all.iter().filter(|one| one.meta.saved_host() == host) {
        let Some(version) = &one.keeper else {
            continue;
        };
        if let Some(known) = kept.iter_mut().find(|known| known.version == *version) {
            known.terminals += 1;
        } else {
            kept.push(KeptReleaseView {
                version: version.clone(),
                terminals: 1,
                older: is_older(version, HELPER_VERSION),
            });
        }
    }
    // What can be updated first.
    kept.sort_by(|a, b| (b.older, &a.version).cmp(&(a.older, &b.version)));
    kept
}

/// The releases that keep the terminals of a saved host, `null` for this
/// computer.
#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn kept_releases(
    sessions: tauri::State<'_, Arc<SessionManager>>,
    host: Option<String>,
) -> Result<KeptReleasesView, CommandError> {
    let host = place(host)?;
    Ok(KeptReleasesView {
        current: HELPER_VERSION.to_owned(),
        kept: releases(&sessions.list(), host.as_ref()),
    })
}

/// Has the older of them go on with the release this app has, one after
/// another. What runs in them does not notice.
#[tauri::command]
#[specta::specta]
pub(crate) async fn kept_renew(
    sessions: tauri::State<'_, Arc<SessionManager>>,
    kept: tauri::State<'_, Arc<Kept>>,
    host: Option<String>,
) -> Result<KeptRenewedView, CommandError> {
    let host = place(host)?;
    let failed = |why: String| CommandError::new(ErrorCode::Internal, why);
    let to = if let Some(host) = &host {
        let shells = kept.on_hosts();
        let shells = shells.ok_or_else(|| failed("terminals on hosts are not kept".into()))?;
        shells.installed(host).await.map_err(|why| {
            failed(match why {
                NoHelper::Absent => {
                    format!(
                        "Install guard helper {HELPER_VERSION} on this host in Host tools first."
                    )
                }
                why => format!("The new version cannot be used: {why}."),
            })
        })?;
        let source = BundledHelpers::new(kept.helpers.clone());
        let mut to = Vec::new();
        // Which machine the host is does not matter: only one of them fits.
        for target in Target::ALL {
            let helper = source.helper(target).await;
            to.extend(helper.and_then(|helper| release(helper.sha256())));
        }
        to
    } else {
        let shells = kept.shells.clone();
        let shells = shells.ok_or_else(|| failed("terminals are not kept here".into()))?;
        let release = tauri::async_runtime::spawn_blocking(move || shells.release()).await;
        vec![
            release
                .map_err(|error| failed(error.to_string()))?
                .map_err(failed)?,
        ]
    };
    let Renewed { done, failed } = renew_older(&sessions, host.as_ref(), &to).await;
    Ok(KeptRenewedView {
        updated: u32::try_from(done).unwrap_or(u32::MAX),
        failed,
    })
}

/// This app's release, as the hash of one build of it.
fn release(sha256: &str) -> Option<Upgrade> {
    let mut bytes = [0; 32];
    if sha256.len() != 64 || !sha256.is_ascii() {
        return None;
    }
    for (n, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(sha256.get(2 * n..2 * n + 2)?, 16).ok()?;
    }
    Some(Upgrade {
        version: HELPER_VERSION.to_owned(),
        sha256: bytes,
    })
}

/// The colours the page draws terminals with, each as `#rrggbb`.
#[derive(Debug, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TerminalLooks {
    foreground: Option<String>,
    background: Option<String>,
    cursor: Option<String>,
    /// From black to bright white.
    palette: Vec<String>,
}

fn colour(text: &str) -> Option<Rgb> {
    let digits = text.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(digits, 16).ok()?.to_be_bytes();
    Some(Rgb(r, g, b))
}

impl From<TerminalLooks> for Looks {
    /// What is no colour is left out. A palette ends there, since the place
    /// of a colour is its number.
    fn from(looks: TerminalLooks) -> Self {
        let one = |text: Option<String>| text.as_deref().and_then(colour);
        Self {
            foreground: one(looks.foreground),
            background: one(looks.background),
            cursor: one(looks.cursor),
            palette: looks
                .palette
                .iter()
                .take(16)
                .map_while(|text| colour(text))
                .collect(),
        }
    }
}

/// Tells the terminals their colours, which a program may ask for while the
/// app is closed.
#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn terminal_looks(kept: tauri::State<'_, Arc<Kept>>, looks: TerminalLooks) {
    kept.set_looks(&looks.into());
}

/// The local terminals, held where this build and system can.
pub(crate) fn local_shells<R: tauri::Runtime>(
    app: &tauri::App<R>,
    local_data_dir: &Path,
    home: Option<&Path>,
    sessions: &Arc<SessionManager>,
) -> (LocalShells, Arc<Kept>) {
    let plain = IntegratedPtyLauncher::new(ShellIntegration::new(
        local_data_dir.join("shell-integration"),
    ));
    let key = own_key(local_data_dir);
    let (launcher, kept) = launchers(app, plain, local_data_dir, home, Arc::clone(&key));
    let shells =
        LocalShells::new(launcher, Arc::clone(sessions)).with_finder(Arc::new(NativeShellFinder));
    let resources = tauri::Manager::path(app).resource_dir().ok();
    let helpers = resources.map(|dir| dir.join(crate::guard::BUNDLE_DIR));
    let kept = Arc::new(Kept::new(kept, key, helpers));
    (shells, kept)
}

/// Gives this user's own key. It may ask the keychain, and blocks.
type OwnKey = Arc<dyn Fn() -> Result<Secret, String> + Send + Sync>;

/// Reads the key once: the keychain asks about every new build that is not
/// signed, and each terminal would wait for the answer.
fn own_key(local_data_dir: &Path) -> OwnKey {
    let file = local_data_dir.join("holder").join("key");
    let known = std::sync::Mutex::new(None::<Secret>);
    Arc::new(move || {
        let mut known = known
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(key) = &*known {
            return Ok(key.clone());
        }
        let key = read_key(&file)?;
        *known = Some(key.clone());
        Ok(key)
    })
}

#[cfg(not(test))]
fn read_key(file: &Path) -> Result<Secret, String> {
    #[cfg(unix)]
    if cfg!(debug_assertions) {
        return key_in_file(file).map_err(|error| error.to_string());
    }
    let _ = file;
    key_in_keychain()
}

/// Tests leave the keychain alone.
#[cfg(test)]
fn read_key(_file: &Path) -> Result<Secret, String> {
    Err("tests keep no sessions".into())
}

/// Keeps terminals on saved hosts too, before their sessions are looked for.
pub(crate) fn keep_on_hosts<R: tauri::Runtime>(
    app: &tauri::App<R>,
    local_data_dir: &Path,
    saved: Arc<tauminus_app::SshHosts>,
) {
    use tauri::Manager as _;
    let kept = app.state::<Arc<Kept>>();
    let key = Arc::clone(&kept.key);
    let folder = local_data_dir.join("holder").join("hosts");
    let shells = HostShells::new(
        saved,
        Arc::new(tauminus_store::HostSessionFiles::new(folder)),
        Arc::new(move |id| Ok(key()?.of_session(id))),
        Arc::new(|| Ok(rand::random())),
        history_limit(app),
    );
    match shells {
        Ok(shells) => {
            app.state::<tauminus_app::SshSessions>()
                .keep_with(shells.clone());
            let _ = kept.hosts.set(shells);
        }
        Err(error) => tracing::warn!(%error, "terminals on hosts end with the app"),
    }
}

/// What the settings say when a terminal starts.
fn history_limit<R: tauri::Runtime>(app: &tauri::App<R>) -> HistoryLimit {
    use tauri::Manager as _;
    let app = app.handle().clone();
    Arc::new(move |host| {
        let settings = app.try_state::<crate::settings::Settings>();
        let set = settings.and_then(|settings| {
            let book = settings.book().ok()?;
            Some(book.get(HISTORY_SETTING, host).ok()?.0)
        });
        history_bytes(set.as_ref())
    })
}

const HISTORY_SETTING: &str = "terminal.keptHistoryMiB";

/// The default for settings that cannot be read.
fn history_bytes(set: Option<&Value>) -> u32 {
    match set {
        Some(Value::Int(mib)) => u32::try_from(*mib)
            .ok()
            .and_then(|mib| mib.checked_mul(1024 * 1024))
            .map_or(Launch::HISTORY, |bytes| {
                bytes.clamp(Launch::HISTORY, Launch::MAX_HISTORY)
            }),
        _ => Launch::HISTORY,
    }
}

type Launchers = (Arc<dyn PtyLauncher>, Option<Arc<dyn KeptShells>>);

#[cfg(all(unix, not(test)))]
fn launchers<R: tauri::Runtime>(
    app: &tauri::App<R>,
    plain: IntegratedPtyLauncher,
    local_data_dir: &Path,
    home: Option<&Path>,
    key: OwnKey,
) -> Launchers {
    use tauri::Manager as _;
    let helper = home
        .zip(app.path().resource_dir().ok())
        .and_then(|(home, resources)| {
            let (path, digest) = crate::agents::native_helper(&resources)?;
            Some((home, path, digest))
        });
    let Some((home, path, digest)) = helper else {
        tracing::info!("this build carries no helper; terminals end with the app");
        return (Arc::new(plain), None);
    };
    let folder = local_data_dir.join("holder");
    let held = tauminus_pty::held::HeldPtyLauncher::new(
        plain.clone(),
        home,
        Arc::new(move || tauminus_pty::installed_helper(&path, digest, &folder)),
        key,
        history_limit(app),
    );
    match held {
        Ok(held) => {
            let held = Arc::new(held);
            (Arc::clone(&held) as _, Some(held))
        }
        Err(error) => {
            tracing::warn!(%error, "terminals end with the app");
            (Arc::new(plain), None)
        }
    }
}

/// Tests start no process that outlives them, and leave the keychain alone.
#[cfg(any(windows, test))]
fn launchers<R: tauri::Runtime>(
    _app: &tauri::App<R>,
    plain: IntegratedPtyLauncher,
    _local_data_dir: &Path,
    _home: Option<&Path>,
    _key: OwnKey,
) -> Launchers {
    (Arc::new(plain), None)
}

/// The key from which every held session's secret comes, made on first use.
/// It is on this device only, and not in what sync carries.
#[cfg(not(test))]
fn key_in_keychain() -> Result<Secret, String> {
    use tauminus_store::KeyStore as _;
    const NAME: &str = "held-sessions";
    let keychain = tauminus_store::OsKeychain::new();
    if let Some(key) = keychain.get(NAME)? {
        let key: [u8; 32] = key.as_slice().try_into().map_err(|_| "the key is broken")?;
        return Ok(Secret::from_bytes(key));
    }
    let key = zeroize::Zeroizing::new(rand::random::<[u8; 32]>());
    keychain.set(NAME, &*key)?;
    Ok(Secret::from_bytes(*key))
}

/// The same for a debug build, in a file only this user reads.
#[cfg(unix)]
fn key_in_file(path: &Path) -> std::io::Result<Secret> {
    use std::io::{Read as _, Write as _};
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut key = zeroize::Zeroizing::new([0; 32]);
    match std::fs::File::open(path) {
        Ok(mut file) => file.read_exact(&mut *key)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            *key = rand::random();
            if let Some(folder) = path.parent() {
                std::fs::create_dir_all(folder)?;
            }
            let mut options = std::fs::OpenOptions::new();
            let mut file = options
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)?;
            file.write_all(&*key)?;
        }
        Err(error) => return Err(error),
    }
    Ok(Secret::from_bytes(*key))
}

#[cfg(all(unix, test))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use tauminus_app::agents::AgentSessions;
    use tauminus_app::held::Looks;
    use tauminus_app::ports::{HeldNote, KeptSession, KeptShells, KeptState, TerminalStream};
    use tauminus_app::{LocalShells, SessionConfig, SessionManager, SessionSummary};
    use tauminus_domain::SessionKind;
    use tauminus_domain::agent_journal::HELPER_VERSION;
    use tauminus_domain::hold::{Rgb, Upgrade};
    use tauminus_domain::{SessionId, SessionMeta, TerminalSize};
    use tauminus_pty::{IntegratedPtyLauncher, ShellIntegration};

    use super::{Kept, TerminalLooks, key_in_file, release, releases};

    #[test]
    fn kept_terminals_are_counted_by_release_and_the_old_ones_come_first() {
        let one = |id, keeper: Option<&str>| SessionSummary {
            id: SessionId::new(id),
            meta: SessionMeta::local(),
            outlives: keeper.is_some(),
            keeper: keeper.map(str::to_owned),
            end: None,
            seen: false,
        };
        let all = [
            one(1, Some(HELPER_VERSION)),
            one(2, Some("0.0.1")),
            one(3, None),
            one(4, Some("0.0.1")),
            one(5, Some("99.0.0")),
        ];
        let got: Vec<_> = releases(&all, None)
            .into_iter()
            .map(|one| (one.version, one.terminals, one.older))
            .collect();
        let want = [
            ("0.0.1", 2, true),
            (HELPER_VERSION, 1, false),
            ("99.0.0", 1, false),
        ];
        assert_eq!(got, want.map(|(v, n, older)| (v.to_owned(), n, older)));
        let host = tauminus_domain::HostId::parse("0123456789abcdef0123456789abcdef").unwrap();
        assert_eq!(releases(&all, Some(&host)), []);
    }

    #[test]
    fn a_release_is_named_by_the_hash_of_its_file() {
        let hash = "00ff".repeat(16);
        assert_eq!(release(&hash).unwrap().sha256[..3], [0, 255, 0]);
        assert_eq!(release("00ff"), None);
        assert_eq!(release(&"zz".repeat(32)), None);
    }

    #[test]
    fn the_history_setting_is_what_a_holder_may_keep() {
        use tauminus_domain::hold::Launch;
        use tauminus_domain::settings::{DefaultValue, Kind, Registry, Value};
        let registry = Registry::builtin();
        let def = registry.get(super::HISTORY_SETTING).unwrap();
        let bytes = |mib| super::history_bytes(Some(&Value::Int(mib)));
        let Kind::Int { min, max } = def.kind else {
            panic!("a number of MiB");
        };
        assert_eq!(def.default, DefaultValue::Int(1));
        assert_eq!(
            (bytes(min), bytes(max)),
            (Launch::HISTORY, Launch::MAX_HISTORY)
        );
        assert_eq!(bytes(3), 3 << 20);
        assert_eq!(super::history_bytes(None), Launch::HISTORY);
        assert_eq!(
            (bytes(-1), bytes(i64::MAX)),
            (Launch::HISTORY, Launch::HISTORY)
        );
    }

    /// Cannot say which sessions there are for the first `fails` times.
    struct Shaky {
        fails: u32,
        asked: AtomicU32,
    }

    impl KeptShells for Shaky {
        fn list(&self) -> Result<Vec<KeptSession>, String> {
            let asked = self.asked.fetch_add(1, Ordering::Relaxed);
            if asked < self.fails {
                return Err("no list".into());
            }
            let id = SessionId::new(7);
            let state = KeptState::Ended { code: Some(3) };
            Ok(vec![KeptSession { id, state }])
        }

        fn attach(&self, _: SessionId) -> Result<(HeldNote, TerminalSize, TerminalStream), String> {
            Err("nothing runs".into())
        }

        fn forget(&self, _: SessionId) {}

        fn set_looks(&self, _: &Looks) {}

        fn release(&self) -> Result<Upgrade, String> {
            Err("no release".into())
        }
    }

    #[test]
    fn a_page_is_not_told_that_there_are_no_sessions_when_nobody_could_look() {
        tauri::async_runtime::block_on(async {
            for (fails, first, asked) in [(0, true, 1), (2, true, 3), (3, false, 3)] {
                let shaky = Arc::new(Shaky {
                    fails,
                    asked: AtomicU32::new(0),
                });
                let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
                let plain = IntegratedPtyLauncher::new(ShellIntegration::new(PathBuf::new()));
                let shells = LocalShells::new(Arc::new(plain), Arc::clone(&sessions));
                let kept = Arc::new(Kept::new(
                    Some(Arc::clone(&shaky) as _),
                    Arc::new(|| Err("no key".into())),
                    None,
                ));
                let screens = Arc::new(tauminus_agents::AgentScreens::new(
                    tauminus_agents::rules::RuleBook::built_in(),
                    tauri::async_runtime::handle().inner().clone(),
                ));
                let agents = Arc::new(AgentSessions::new(
                    Arc::clone(&sessions),
                    crate::agents::now,
                ));
                kept.look(shells, agents, screens);
                assert_eq!(kept.known(None).await, first, "{fails} failures");
                // Nothing keeps these, and nobody has to look for them.
                for kind in [SessionKind::Telnet, SessionKind::Serial, SessionKind::Mosh] {
                    assert!(kept.known(Some(kind)).await);
                }
                assert_eq!(shaky.asked.load(Ordering::Relaxed), asked);
                assert_eq!(sessions.list().len(), usize::from(first));
                // Asked again, it looks again, and only until it knows.
                if !first {
                    // The hosts are not what could not be listed, and nobody
                    // looks here again for them.
                    assert!(kept.known(Some(SessionKind::Ssh)).await);
                    assert_eq!(sessions.list().len(), 0);
                }
                assert!(kept.known(Some(SessionKind::Local)).await);
                assert!(kept.known(None).await);
                let last = if first { asked } else { asked + 1 };
                assert_eq!(shaky.asked.load(Ordering::Relaxed), last);
                assert_eq!(sessions.list().len(), 1);
            }
        });
    }

    #[test]
    fn colours_are_read_and_anything_else_is_left_out() {
        let text = |text: &str| Some(text.to_owned());
        let looks = Looks::from(TerminalLooks {
            foreground: text("#e8E8e8"),
            background: text("#121"),
            cursor: text("#+12345"),
            palette: ["#000000", "#010203", "red", "#ffffff"]
                .map(Into::into)
                .into(),
        });
        let expected = Looks {
            foreground: Some(Rgb(0xe8, 0xe8, 0xe8)),
            background: None,
            cursor: None,
            palette: vec![Rgb(0, 0, 0), Rgb(1, 2, 3)],
        };
        assert_eq!(looks, expected);
    }

    #[test]
    fn a_debug_build_keeps_one_key_that_only_its_user_reads() {
        let folder = std::env::temp_dir().join(format!("tauminus-key-{}", std::process::id()));
        let path = folder.join("holder/key");
        key_in_file(&path).unwrap();
        let first = std::fs::read(&path).unwrap();
        key_in_file(&path).unwrap();
        let again = std::fs::read(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!((first.len(), &first), (32, &again));
        assert_eq!(mode & 0o777, 0o600);
    }
}
