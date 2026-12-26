//! Persists, aggregates, and dismisses diagnostic reports.
//!
//! Nothing in this module may block the caller on disk I/O: [`DiagnosticsHub::record`]
//! only updates the in-memory aggregate and enqueues a snapshot for the background
//! writer task. Writer failures are logged and never recurse into diagnostics.

use std::{
    collections::{BTreeMap, HashMap},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, Weak},
    time::Duration,
};

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{self, error::TrySendError};
#[cfg(test)]
use tokio::sync::oneshot;

use crate::{
    diagnostics::{
        code::{
            is_ignorable_provider_error, is_ignorable_renderer_error, DiagnosticCode, Severity,
        },
        event::{DiagnosticContext, DiagnosticEvent},
        redact::Redactor,
    },
    store::Store,
    Error, Result,
};

/// A fingerprint seen again inside this window aggregates into the same report.
const AGGREGATION_WINDOW_MS: i64 = 10 * 60 * 1000;
/// How long a dismissed report stays hidden unless its severity escalates.
const DISMISS_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
const EVENTS_FILE: &str = "events.jsonl";
const DISMISSED_FILE: &str = "dismissed.json";
const EVENTS_FILE_LIMIT_BYTES: usize = 5 * 1024 * 1024;
const WRITER_QUEUE: usize = 256;
const CLEANUP_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Configuration for the diagnostics subsystem.
#[derive(Debug, Clone)]
pub struct DiagnosticsConfig {
    pub enabled: bool,
    pub upload_url: Option<String>,
    pub github_repository: String,
    pub retention_days: u32,
    pub max_events: usize,
    pub log_window: Duration,
    pub data_dir: PathBuf,
    /// Desktop application version shown in reports and issue templates.
    pub app_version: String,
}

/// A deduplicated report exposed to the control plane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportSummary {
    pub report_id: String,
    pub code: String,
    pub severity: Severity,
    pub summary: String,
    pub occurrences: u32,
    pub first_seen: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
    pub dismissed: bool,
}

struct ReportState {
    event: DiagnosticEvent,
    fingerprint: String,
    occurrences: u32,
    first_seen: DateTime<Utc>,
    last_seen: DateTime<Utc>,
}

struct State {
    reports: BTreeMap<String, ReportState>,
    latest_by_fingerprint: HashMap<String, String>,
    dismissed: HashMap<String, DismissedEntry>,
}

impl State {
    fn from_loaded(
        persisted: &BTreeMap<String, PersistedEvent>,
        dismissed: HashMap<String, DismissedEntry>,
        now: DateTime<Utc>,
        config: &DiagnosticsConfig,
    ) -> Self {
        let reports: BTreeMap<String, ReportState> = persisted
            .iter()
            .map(|(report_id, record)| {
                (
                    report_id.clone(),
                    ReportState {
                        event: record.event.clone(),
                        fingerprint: record.event.fingerprint.clone(),
                        occurrences: record.occurrences,
                        first_seen: record.first_seen,
                        last_seen: record.last_seen,
                    },
                )
            })
            .collect();

        let mut latest_by_fingerprint = HashMap::new();
        for (report_id, report) in &reports {
            let replace = match latest_by_fingerprint
                .get(&report.fingerprint)
                .and_then(|existing: &String| reports.get(existing))
            {
                Some(existing) => report.last_seen > existing.last_seen,
                None => true,
            };
            if replace {
                latest_by_fingerprint.insert(report.fingerprint.clone(), report_id.clone());
            }
        }

        let mut state = Self {
            reports,
            latest_by_fingerprint,
            dismissed,
        };
        prune_state(&mut state, now, config);
        state
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedEvent {
    event: DiagnosticEvent,
    occurrences: u32,
    first_seen: DateTime<Utc>,
    last_seen: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DismissedEntry {
    dismissed_at: DateTime<Utc>,
    severity: Severity,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DismissedFile {
    #[serde(default = "dismissed_schema_version")]
    version: u32,
    #[serde(default)]
    entries: HashMap<String, DismissedEntry>,
}

impl Default for DismissedFile {
    fn default() -> Self {
        Self {
            version: dismissed_schema_version(),
            entries: HashMap::new(),
        }
    }
}

fn dismissed_schema_version() -> u32 {
    1
}

enum Command {
    Write(Box<PersistedEvent>),
    Dismiss {
        fingerprint: String,
        at: DateTime<Utc>,
        severity: Severity,
    },
    Compact,
    #[cfg(test)]
    Flush(oneshot::Sender<()>),
}

struct Inner {
    config: DiagnosticsConfig,
    database_store: Store,
    state: Mutex<State>,
    writer: mpsc::Sender<Command>,
    /// Test-only gate used to force a scheduling window at enqueue time.
    #[cfg(test)]
    enqueue_hook: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

/// Owns the in-memory report index and the background persistence writer.
pub struct DiagnosticsHub {
    inner: Arc<Inner>,
}

impl DiagnosticsHub {
    /// Loads existing persisted reports, compacts them, and starts the writer.
    pub async fn new(config: DiagnosticsConfig, store: Store) -> Result<Arc<Self>> {
        ensure_data_dir(&config.data_dir)?;

        let now = Utc::now();
        let mut persisted = load_events(&config.data_dir).await;
        let redactor = Redactor::new();
        for record in persisted.values_mut() {
            record.event = redact_event(&redactor, record.event.clone());
        }
        let events_bytes = prune_and_serialize_events(&mut persisted, now, &config);
        let mut dismissed = load_dismissed(&config.data_dir).await;
        prune_dismissed(&mut dismissed, now);

        // Compaction failures are non-fatal: the hub can still serve reports from
        // memory and the writer retries on later updates.
        if let Err(error) = write_events_bytes(&config.data_dir, events_bytes).await {
            tracing::warn!(%error, "failed to compact diagnostics events at startup");
        }
        if let Err(error) = write_dismissed_file(&config.data_dir, &dismissed).await {
            tracing::warn!(%error, "failed to compact diagnostic dismissals at startup");
        }

        let state = State::from_loaded(&persisted, dismissed.clone(), now, &config);
        let (writer, receiver) = mpsc::channel(WRITER_QUEUE);
        let inner = Arc::new(Inner {
            config: config.clone(),
            database_store: store,
            state: Mutex::new(state),
            writer,
            #[cfg(test)]
            enqueue_hook: Mutex::new(None),
        });

        let writer_dir = config.data_dir.clone();
        let writer_config = config.clone();
        tokio::spawn(async move {
            writer_loop(receiver, writer_dir, writer_config, persisted, dismissed).await;
        });

        let cleanup = Arc::downgrade(&inner);
        tokio::spawn(async move { cleanup_loop(cleanup).await });

        Ok(Arc::new(Self { inner }))
    }

    /// Records an event without performing any disk I/O.
    pub fn record(&self, event: DiagnosticEvent) {
        if !self.inner.config.enabled {
            return;
        }
        self.record_at(event, Utc::now());
    }

    fn record_at(&self, mut event: DiagnosticEvent, now: DateTime<Utc>) {
        event.captured_at = now;
        let event = redact_event(&Redactor::new(), event);
        if is_ignorable_event(&event) {
            return;
        }
        // Enqueue while the state lock is still held. The writer never takes
        // this lock, so this keeps aggregate snapshots in state-update order:
        // a stale snapshot can never be enqueued after a newer one.
        let mut state = self.inner.state.lock();
        let snapshot = apply_event(&mut state, &self.inner.config, event, now);
        self.enqueue(Command::Write(Box::new(snapshot)));
    }

    /// Returns visible reports, newest first. Dismissed reports stay hidden for
    /// 24 hours unless their severity has escalated.
    pub async fn reports(&self) -> Vec<ReportSummary> {
        self.reports_at(Utc::now()).await
    }

    async fn reports_at(&self, now: DateTime<Utc>) -> Vec<ReportSummary> {
        let mut state = self.inner.state.lock();
        prune_state(&mut state, now, &self.inner.config);

        let mut reports = Vec::with_capacity(state.reports.len());
        for report in state.reports.values() {
            // Reports persisted before noise filters shipped must not
            // resurface in the UI after an upgrade.
            if is_ignorable_event(&report.event) {
                continue;
            }
            let hidden = state
                .dismissed
                .get(&report.fingerprint)
                .map(|entry| severity_rank(report.event.severity) <= severity_rank(entry.severity))
                .unwrap_or(false);
            if hidden {
                continue;
            }
            reports.push(ReportSummary {
                report_id: report.event.report_id.clone(),
                code: report.event.code.as_str().to_string(),
                severity: report.event.severity,
                summary: report.event.summary.clone(),
                occurrences: report.occurrences,
                first_seen: report.first_seen,
                last_seen: report.last_seen,
                dismissed: false,
            });
        }
        drop(state);

        reports.sort_by(|left, right| {
            right
                .last_seen
                .cmp(&left.last_seen)
                .then_with(|| left.report_id.cmp(&right.report_id))
        });
        reports
    }

    /// Returns the representative event for a report.
    pub async fn event(&self, report_id: &str) -> Option<DiagnosticEvent> {
        self.inner
            .state
            .lock()
            .reports
            .get(report_id)
            .map(|report| report.event.clone())
    }

    /// Hides a report for 24 hours (or until its severity escalates).
    pub async fn dismiss(&self, report_id: &str) -> Result<()> {
        self.dismiss_at(report_id, Utc::now()).await
    }

    async fn dismiss_at(&self, report_id: &str, now: DateTime<Utc>) -> Result<()> {
        let (fingerprint, severity) = {
            let mut state = self.inner.state.lock();
            let report = state
                .reports
                .get(report_id)
                .ok_or_else(|| Error::NotFound(format!("diagnostic report {report_id}")))?;
            let fingerprint = report.fingerprint.clone();
            let severity = report.event.severity;
            state.dismissed.insert(
                fingerprint.clone(),
                DismissedEntry {
                    dismissed_at: now,
                    severity,
                },
            );
            prune_dismissed(&mut state.dismissed, now);
            (fingerprint, severity)
        };

        if let Err(error) = self
            .inner
            .writer
            .send(Command::Dismiss {
                fingerprint,
                at: now,
                severity,
            })
            .await
        {
            tracing::warn!(%error, "diagnostics writer stopped; dismissal not persisted");
        }
        Ok(())
    }

    /// Installs this hub as the process-wide recording target.
    pub fn install_global(hub: Arc<Self>) {
        if GLOBAL.set(hub).is_err() {
            tracing::debug!("diagnostics hub is already installed");
        }
    }

    /// Used by report assembly to collect database evidence.
    pub(crate) fn database_store(&self) -> &Store {
        &self.inner.database_store
    }

    /// Used by report assembly for environment and log-window settings.
    pub(crate) fn config(&self) -> &DiagnosticsConfig {
        &self.inner.config
    }

    fn enqueue(&self, command: Command) {
        #[cfg(test)]
        let hook = self.inner.enqueue_hook.lock().take();
        #[cfg(test)]
        if let Some(notify) = hook {
            let _ = notify.send(());
            // Holding the state lock here must block other records until the
            // snapshot has been sent; otherwise a newer snapshot can overtake.
            std::thread::sleep(Duration::from_millis(50));
        }
        match self.inner.writer.try_send(command) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                tracing::warn!("diagnostics writer queue is full; dropping update");
            }
            Err(TrySendError::Closed(_)) => {}
        }
    }

    #[cfg(test)]
    async fn flush(&self) {
        let (ack, receiver) = oneshot::channel();
        if self.inner.writer.send(Command::Flush(ack)).await.is_ok() {
            let _ = receiver.await;
        }
    }
}

static GLOBAL: OnceLock<Arc<DiagnosticsHub>> = OnceLock::new();

/// Returns the globally installed hub, if any.
pub fn global() -> Option<&'static Arc<DiagnosticsHub>> {
    GLOBAL.get()
}

/// Records an event through the global hub; a no-op when diagnostics is off.
pub fn record(event: DiagnosticEvent) {
    if let Some(hub) = global() {
        hub.record(event);
    }
}

fn apply_event(
    state: &mut State,
    config: &DiagnosticsConfig,
    event: DiagnosticEvent,
    now: DateTime<Utc>,
) -> PersistedEvent {
    let fingerprint = event.fingerprint.clone();
    let aggregate_id = state
        .latest_by_fingerprint
        .get(&fingerprint)
        .and_then(|report_id| state.reports.get(report_id))
        .filter(|report| within_window(now, report.last_seen, AGGREGATION_WINDOW_MS))
        .map(|report| report.event.report_id.clone());

    let report_id = match aggregate_id {
        Some(report_id) => {
            let report = state
                .reports
                .get_mut(&report_id)
                .expect("aggregate id points at an existing report");
            report.occurrences = report.occurrences.saturating_add(1);
            report.last_seen = later(report.last_seen, now);
            if severity_rank(event.severity) > severity_rank(report.event.severity) {
                report.event.severity = event.severity;
            }
            report_id
        }
        None => {
            let report_id = event.report_id.clone();
            state.reports.insert(
                report_id.clone(),
                ReportState {
                    event,
                    fingerprint: fingerprint.clone(),
                    occurrences: 1,
                    first_seen: now,
                    last_seen: now,
                },
            );
            report_id
        }
    };
    state
        .latest_by_fingerprint
        .insert(fingerprint, report_id.clone());

    let snapshot = state
        .reports
        .get(&report_id)
        .map(|report| PersistedEvent {
            event: report.event.clone(),
            occurrences: report.occurrences,
            first_seen: report.first_seen,
            last_seen: report.last_seen,
        })
        .expect("report exists before pruning");

    prune_state(state, now, config);
    snapshot
}

fn prune_state(state: &mut State, now: DateTime<Utc>, config: &DiagnosticsConfig) {
    let retention_ms = i64::from(config.retention_days) * 24 * 60 * 60 * 1000;
    let cutoff = now.timestamp_millis() - retention_ms;
    state
        .reports
        .retain(|_, report| report.last_seen.timestamp_millis() >= cutoff);

    if state.reports.len() > config.max_events {
        let excess = state.reports.len() - config.max_events;
        let mut oldest: Vec<(String, i64)> = state
            .reports
            .iter()
            .map(|(report_id, report)| (report_id.clone(), report.last_seen.timestamp_millis()))
            .collect();
        oldest.sort_by_key(|(_, last_seen)| *last_seen);
        for (report_id, _) in oldest.into_iter().take(excess) {
            state.reports.remove(&report_id);
        }
    }

    state
        .latest_by_fingerprint
        .retain(|_, report_id| state.reports.contains_key(report_id));
    prune_dismissed(&mut state.dismissed, now);
}

fn prune_and_serialize_events(
    records: &mut BTreeMap<String, PersistedEvent>,
    now: DateTime<Utc>,
    config: &DiagnosticsConfig,
) -> Vec<u8> {
    prune_and_serialize_events_with_limit(records, now, config, EVENTS_FILE_LIMIT_BYTES)
}

fn prune_and_serialize_events_with_limit(
    records: &mut BTreeMap<String, PersistedEvent>,
    now: DateTime<Utc>,
    config: &DiagnosticsConfig,
    limit_bytes: usize,
) -> Vec<u8> {
    let retention_ms = i64::from(config.retention_days) * 24 * 60 * 60 * 1000;
    let cutoff = now.timestamp_millis() - retention_ms;
    records.retain(|_, record| record.last_seen.timestamp_millis() >= cutoff);

    let mut order: Vec<(i64, String)> = records
        .iter()
        .map(|(report_id, record)| (record.last_seen.timestamp_millis(), report_id.clone()))
        .collect();
    order.sort();

    if order.len() > config.max_events {
        let excess = order.len() - config.max_events;
        for (_, report_id) in order.drain(..excess) {
            records.remove(&report_id);
        }
    }

    let mut serialized: Vec<(String, Vec<u8>)> = Vec::with_capacity(order.len());
    let mut total_bytes: usize = 0;
    for (_, report_id) in order {
        let Some(record) = records.get(&report_id) else {
            continue;
        };
        match serde_json::to_vec(record) {
            Ok(line) => {
                total_bytes = total_bytes.saturating_add(line.len() + 1);
                serialized.push((report_id, line));
            }
            Err(error) => {
                tracing::warn!(%error, "failed to serialize diagnostic event");
                records.remove(&report_id);
            }
        }
    }

    let mut start = 0;
    while start < serialized.len() && total_bytes > limit_bytes {
        let (report_id, line) = &serialized[start];
        total_bytes = total_bytes.saturating_sub(line.len() + 1);
        records.remove(report_id);
        start += 1;
    }

    let mut bytes = Vec::with_capacity(total_bytes);
    for (_, line) in &serialized[start..] {
        bytes.extend_from_slice(line);
        bytes.push(b'\n');
    }
    bytes
}

fn prune_dismissed(dismissed: &mut HashMap<String, DismissedEntry>, now: DateTime<Utc>) {
    dismissed.retain(|_, entry| within_window(now, entry.dismissed_at, DISMISS_WINDOW_MS));
}

fn within_window(now: DateTime<Utc>, then: DateTime<Utc>, window_ms: i64) -> bool {
    now.timestamp_millis()
        .saturating_sub(then.timestamp_millis())
        <= window_ms
}

fn later(left: DateTime<Utc>, right: DateTime<Utc>) -> DateTime<Utc> {
    if left > right {
        left
    } else {
        right
    }
}

fn is_ignorable_event(event: &DiagnosticEvent) -> bool {
    if event.code.is_ui() && is_ignorable_renderer_error(&event.summary) {
        return true;
    }
    if event.code == DiagnosticCode::ProviderRetry {
        let detail = event.error_message.as_deref().unwrap_or(&event.summary);
        return is_ignorable_provider_error(event.context.http_status, detail);
    }
    false
}

fn severity_rank(severity: Severity) -> u8 {
    match severity {
        Severity::Warning => 0,
        Severity::Error => 1,
        Severity::Fatal => 2,
    }
}

fn redact_event(redactor: &Redactor, mut event: DiagnosticEvent) -> DiagnosticEvent {
    event.summary = redactor.redact(&event.summary);
    if let Some(value) = event.error_kind.take() {
        event.error_kind = Some(redactor.redact(&value));
    }
    if let Some(value) = event.error_message.take() {
        event.error_message = Some(redactor.redact(&value));
    }
    event.error_chain = event
        .error_chain
        .iter()
        .map(|line| redactor.redact(line))
        .collect();
    event.context = redact_context(redactor, event.context);
    event
}

fn redact_context(redactor: &Redactor, mut context: DiagnosticContext) -> DiagnosticContext {
    context.area = redactor.redact(&context.area);
    context.operation = redactor.redact(&context.operation);
    context.run_id = context.run_id.map(|value| redactor.redact(&value));
    context.request_id = context.request_id.map(|value| redactor.redact(&value));
    context.conversation_id = context.conversation_id.map(|value| redactor.redact(&value));
    context.model_hash = context.model_hash.map(|value| redactor.redact(&value));
    context.provider_type = context.provider_type.map(|value| redactor.redact(&value));
    context
}

fn ensure_data_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

async fn load_events(dir: &Path) -> BTreeMap<String, PersistedEvent> {
    let path = dir.join(EVENTS_FILE);
    let text = match tokio::fs::read_to_string(&path).await {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return BTreeMap::new(),
        Err(error) => {
            tracing::warn!(%error, "failed to read diagnostics events");
            return BTreeMap::new();
        }
    };

    let mut records = BTreeMap::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<PersistedEvent>(line) {
            Ok(record) if !record.event.report_id.is_empty() => {
                records.insert(record.event.report_id.clone(), record);
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "skipping malformed diagnostics event"),
        }
    }
    records
}

async fn load_dismissed(dir: &Path) -> HashMap<String, DismissedEntry> {
    let path = dir.join(DISMISSED_FILE);
    let text = match tokio::fs::read_to_string(&path).await {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return HashMap::new(),
        Err(error) => {
            tracing::warn!(%error, "failed to read diagnostic dismissals");
            return HashMap::new();
        }
    };
    match serde_json::from_str::<DismissedFile>(&text) {
        Ok(file) => file.entries,
        Err(error) => {
            tracing::warn!(%error, "ignoring malformed diagnostic dismissals");
            HashMap::new()
        }
    }
}

async fn persist_events(
    dir: &Path,
    records: &mut BTreeMap<String, PersistedEvent>,
    now: DateTime<Utc>,
    config: &DiagnosticsConfig,
) -> Result<()> {
    let bytes = prune_and_serialize_events(records, now, config);
    write_events_bytes(dir, bytes).await
}

async fn write_events_bytes(dir: &Path, bytes: Vec<u8>) -> Result<()> {
    write_atomic(dir.join(EVENTS_FILE), ".events-", bytes).await?;
    Ok(())
}

async fn write_dismissed_file(
    dir: &Path,
    dismissed: &HashMap<String, DismissedEntry>,
) -> Result<()> {
    let file = DismissedFile {
        version: dismissed_schema_version(),
        entries: dismissed.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&file)?;
    write_atomic(dir.join(DISMISSED_FILE), ".dismissed-", bytes).await?;
    Ok(())
}

async fn write_atomic(path: PathBuf, prefix: &'static str, bytes: Vec<u8>) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || write_atomic_sync(&path, prefix, &bytes))
        .await
        .map_err(std::io::Error::other)?
}

fn write_atomic_sync(path: &Path, prefix: &str, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "atomic write target has no parent directory",
        )
    })?;
    let mut temp = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(".tmp")
        .tempfile_in(dir)?;
    temp.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

async fn writer_loop(
    mut receiver: mpsc::Receiver<Command>,
    dir: PathBuf,
    config: DiagnosticsConfig,
    mut records: BTreeMap<String, PersistedEvent>,
    mut dismissed: HashMap<String, DismissedEntry>,
) {
    while let Some(command) = receiver.recv().await {
        match command {
            Command::Write(record) => {
                let record = *record;
                records.insert(record.event.report_id.clone(), record);
                if let Err(error) = persist_events(&dir, &mut records, Utc::now(), &config).await {
                    tracing::warn!(%error, "failed to persist diagnostic event");
                }
            }
            Command::Dismiss {
                fingerprint,
                at,
                severity,
            } => {
                dismissed.insert(
                    fingerprint,
                    DismissedEntry {
                        dismissed_at: at,
                        severity,
                    },
                );
                prune_dismissed(&mut dismissed, Utc::now());
                if let Err(error) = write_dismissed_file(&dir, &dismissed).await {
                    tracing::warn!(%error, "failed to persist diagnostic dismissal");
                }
            }
            Command::Compact => {
                let now = Utc::now();
                prune_dismissed(&mut dismissed, now);
                if let Err(error) = persist_events(&dir, &mut records, now, &config).await {
                    tracing::warn!(%error, "failed to compact diagnostic events");
                }
                if let Err(error) = write_dismissed_file(&dir, &dismissed).await {
                    tracing::warn!(%error, "failed to compact diagnostic dismissals");
                }
            }
            #[cfg(test)]
            Command::Flush(ack) => {
                let _ = ack.send(());
            }
        }
    }
}

async fn cleanup_loop(weak: Weak<Inner>) {
    let mut interval = tokio::time::interval(CLEANUP_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval.tick().await;
    loop {
        interval.tick().await;
        let Some(inner) = weak.upgrade() else {
            break;
        };
        {
            let mut state = inner.state.lock();
            prune_state(&mut state, Utc::now(), &inner.config);
        }
        let _ = inner.writer.try_send(Command::Compact);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::code::DiagnosticCode;
    use tempfile::TempDir;

    fn at(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn test_config(temp: &TempDir) -> DiagnosticsConfig {
        DiagnosticsConfig {
            enabled: true,
            upload_url: None,
            github_repository: "ApexGP/cursor-byok".to_string(),
            retention_days: 7,
            max_events: 200,
            log_window: Duration::from_secs(20),
            data_dir: temp.path().join("diagnostics"),
            app_version: "1.0.6".to_string(),
        }
    }

    async fn test_store() -> Store {
        Store::connect("sqlite::memory:").await.unwrap()
    }

    fn sync_event(summary: &str) -> DiagnosticEvent {
        DiagnosticEvent::new(DiagnosticCode::Sync, summary)
    }

    #[tokio::test]
    async fn same_fingerprint_is_aggregated() {
        let temp = tempfile::tempdir().unwrap();
        let hub = DiagnosticsHub::new(test_config(&temp), test_store().await)
            .await
            .unwrap();
        hub.record(sync_event("database is locked"));
        hub.record(sync_event("database is locked"));
        let reports = hub.reports().await;
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].occurrences, 2);
        assert_eq!(reports[0].code, "CB-SYNC-001");
    }

    #[tokio::test]
    async fn resize_observer_noise_is_dropped_before_storage() {
        let temp = tempfile::tempdir().unwrap();
        let hub = DiagnosticsHub::new(test_config(&temp), test_store().await)
            .await
            .unwrap();
        hub.record(DiagnosticEvent::new(
            DiagnosticCode::UiUnhandled,
            "ResizeObserver loop completed with undelivered notifications.",
        ));
        assert!(hub.reports().await.is_empty());
    }

    #[tokio::test]
    async fn legacy_resize_observer_reports_are_hidden() {
        let temp = tempfile::tempdir().unwrap();
        let hub = DiagnosticsHub::new(test_config(&temp), test_store().await)
            .await
            .unwrap();
        let now = Utc::now();
        let event = DiagnosticEvent::new(
            DiagnosticCode::UiUnhandled,
            "resizeobserver loop limit exceeded",
        );
        hub.inner.state.lock().reports.insert(
            event.report_id.clone(),
            ReportState {
                fingerprint: event.fingerprint.clone(),
                occurrences: 1,
                first_seen: now,
                last_seen: now,
                event,
            },
        );
        assert!(hub.reports().await.is_empty());
    }

    #[tokio::test]
    async fn dismissed_report_is_hidden_until_retention_window() {
        let temp = tempfile::tempdir().unwrap();
        let hub = DiagnosticsHub::new(test_config(&temp), test_store().await)
            .await
            .unwrap();
        hub.record(DiagnosticEvent::new(
            DiagnosticCode::UiBoundary,
            "render failed",
        ));
        let id = hub.reports().await[0].report_id.clone();
        hub.dismiss(&id).await.unwrap();
        assert!(hub.reports().await.is_empty());
    }

    #[tokio::test]
    async fn dismissed_report_surfaces_again_after_24_hours() {
        let temp = tempfile::tempdir().unwrap();
        let hub = DiagnosticsHub::new(test_config(&temp), test_store().await)
            .await
            .unwrap();
        let start = at("2026-11-11T12:00:00Z");
        hub.record_at(sync_event("database is locked"), start);
        let id = hub.reports_at(start).await[0].report_id.clone();
        hub.dismiss_at(&id, start).await.unwrap();

        assert!(hub
            .reports_at(start + chrono::Duration::hours(23))
            .await
            .is_empty());
        assert_eq!(
            hub.reports_at(start + chrono::Duration::hours(25))
                .await
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn severity_escalation_resurfaces_a_dismissed_report() {
        let temp = tempfile::tempdir().unwrap();
        let hub = DiagnosticsHub::new(test_config(&temp), test_store().await)
            .await
            .unwrap();
        let start = at("2026-11-11T12:00:00Z");
        let mut initial = DiagnosticEvent::new(DiagnosticCode::Sync, "state locked");
        initial.severity = Severity::Warning;
        hub.record_at(initial, start);
        let id = hub.reports_at(start).await[0].report_id.clone();
        hub.dismiss_at(&id, start).await.unwrap();
        assert!(hub.reports_at(start).await.is_empty());

        let mut escalated = DiagnosticEvent::new(DiagnosticCode::Sync, "state locked");
        escalated.severity = Severity::Error;
        hub.record_at(escalated, start + chrono::Duration::seconds(30));
        let reports = hub.reports_at(start + chrono::Duration::seconds(30)).await;
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].severity, Severity::Error);
        assert_eq!(reports[0].occurrences, 2);
    }

    #[tokio::test]
    async fn different_fingerprints_stay_separate() {
        let temp = tempfile::tempdir().unwrap();
        let hub = DiagnosticsHub::new(test_config(&temp), test_store().await)
            .await
            .unwrap();
        hub.record(sync_event("database is locked"));
        hub.record(DiagnosticEvent::new(
            DiagnosticCode::Run,
            "database is locked",
        ));
        assert_eq!(hub.reports().await.len(), 2);
    }

    #[tokio::test]
    async fn aggregation_window_creates_a_new_report_after_ten_minutes() {
        let temp = tempfile::tempdir().unwrap();
        let hub = DiagnosticsHub::new(test_config(&temp), test_store().await)
            .await
            .unwrap();
        let start = at("2026-11-11T12:00:00Z");
        hub.record_at(sync_event("database is locked"), start);
        hub.record_at(
            sync_event("database is locked"),
            start + chrono::Duration::minutes(11),
        );
        assert_eq!(
            hub.reports_at(start + chrono::Duration::minutes(11))
                .await
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn redacts_before_storing_and_writing() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let hub = DiagnosticsHub::new(config.clone(), test_store().await)
            .await
            .unwrap();
        let mut event = DiagnosticEvent::new(DiagnosticCode::Sync, "sync failed api_key=SENTINEL");
        event.error_message = Some("Authorization: Bearer TOKEN-SENTINEL".to_string());
        event.error_chain = vec!["/Users/alice/secret".to_string()];
        hub.record(event);
        hub.flush().await;

        let reports = hub.reports().await;
        assert_eq!(reports.len(), 1);
        assert!(!reports[0].summary.contains("SENTINEL"));
        let stored_event = hub.event(&reports[0].report_id).await.unwrap();
        assert!(!stored_event
            .error_message
            .unwrap_or_default()
            .contains("SENTINEL"));
        assert!(!stored_event.error_chain.join(" ").contains("alice"));

        let raw = std::fs::read_to_string(config.data_dir.join("events.jsonl")).unwrap();
        for secret in ["SENTINEL", "TOKEN-SENTINEL", "alice"] {
            assert!(!raw.contains(secret), "leaked {secret}: {raw}");
        }
    }

    #[tokio::test]
    async fn reports_survive_a_hub_restart() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let store = test_store().await;
        let hub = DiagnosticsHub::new(config.clone(), store.clone())
            .await
            .unwrap();
        hub.record(sync_event("database is locked"));
        hub.record(sync_event("database is locked"));
        hub.flush().await;
        drop(hub);

        let hub = DiagnosticsHub::new(config, store).await.unwrap();
        let reports = hub.reports().await;
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].occurrences, 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_records_never_leave_an_older_snapshot_on_disk() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let store = test_store().await;
        let hub = DiagnosticsHub::new(config.clone(), store.clone())
            .await
            .unwrap();

        // Pause the first record inside `enqueue`. With the fix this happens
        // while the state lock is held, so the second record cannot overtake
        // it. If enqueue ever moves outside the lock, the second record will
        // persist count=2 first and the stale count=1 snapshot will overwrite
        // it on disk.
        let (notify, reached) = std::sync::mpsc::channel();
        *hub.inner.enqueue_hook.lock() = Some(notify);

        let first_hub = hub.clone();
        let first = std::thread::spawn(move || first_hub.record(sync_event("database is locked")));
        reached
            .recv_timeout(Duration::from_secs(5))
            .expect("first record must reach enqueue");
        let second_hub = hub.clone();
        let second =
            std::thread::spawn(move || second_hub.record(sync_event("database is locked")));
        first.join().unwrap();
        second.join().unwrap();

        hub.flush().await;
        assert_eq!(hub.reports().await[0].occurrences, 2);
        drop(hub);

        let reloaded = DiagnosticsHub::new(config, store).await.unwrap();
        let reports = reloaded.reports().await;
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].occurrences, 2);
    }

    #[tokio::test]
    async fn startup_drops_expired_events_and_compacts_the_file() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        std::fs::create_dir_all(&config.data_dir).unwrap();
        let expired = DiagnosticEvent::new(DiagnosticCode::Sync, "expired");
        let fresh = DiagnosticEvent::new(DiagnosticCode::Sync, "fresh");
        let lines = [
            serde_json::json!({
                "event": expired,
                "occurrences": 1,
                "firstSeen": "2020-01-01T00:00:00Z",
                "lastSeen": "2020-01-01T00:00:00Z",
            })
            .to_string(),
            serde_json::json!({
                "event": fresh,
                "occurrences": 1,
                "firstSeen": Utc::now(),
                "lastSeen": Utc::now(),
            })
            .to_string(),
        ];
        std::fs::write(
            config.data_dir.join("events.jsonl"),
            format!("{}\n{}\n", lines[0], lines[1]),
        )
        .unwrap();

        let hub = DiagnosticsHub::new(config.clone(), test_store().await)
            .await
            .unwrap();
        let reports = hub.reports().await;
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].summary, "fresh");
        let raw = std::fs::read_to_string(config.data_dir.join("events.jsonl")).unwrap();
        assert!(!raw.contains("expired"));
    }

    #[tokio::test]
    async fn max_events_is_a_hard_cap() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = test_config(&temp);
        config.max_events = 2;
        let hub = DiagnosticsHub::new(config, test_store().await)
            .await
            .unwrap();
        let start = at("2026-11-11T12:00:00Z");
        for (index, summary) in ["first", "second", "third"].into_iter().enumerate() {
            hub.record_at(
                sync_event(summary),
                start + chrono::Duration::seconds(index as i64),
            );
        }
        let reports = hub.reports_at(start + chrono::Duration::seconds(3)).await;
        assert_eq!(reports.len(), 2);
        assert!(!reports.iter().any(|report| report.summary == "first"));
    }

    #[tokio::test]
    async fn dismissing_an_unknown_report_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let hub = DiagnosticsHub::new(test_config(&temp), test_store().await)
            .await
            .unwrap();
        let error = hub.dismiss("r-missing").await.unwrap_err();
        assert!(
            matches!(error, Error::NotFound(_)),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn prune_and_serialize_enforces_expiry_count_and_byte_budget_in_one_pass() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = test_config(&temp);
        config.max_events = 3;
        let now = at("2026-11-11T12:00:00Z");

        let make_record = |summary: &str, seen: DateTime<Utc>| {
            let event = sync_event(summary);
            let id = event.report_id.clone();
            (
                id,
                PersistedEvent {
                    event,
                    occurrences: 1,
                    first_seen: seen,
                    last_seen: seen,
                },
            )
        };

        let mut records = BTreeMap::new();
        for (summary, seen) in [
            ("expired", now - chrono::Duration::days(10)),
            ("oldest-cut-by-count", now - chrono::Duration::seconds(30)),
            ("oldest-cut-by-bytes", now - chrono::Duration::seconds(20)),
            ("kept-1", now - chrono::Duration::seconds(10)),
            ("kept-2", now),
        ] {
            let (id, record) = make_record(summary, seen);
            records.insert(id, record);
        }

        let kept_budget: usize = records
            .values()
            .filter(|record| matches!(record.event.summary.as_str(), "kept-1" | "kept-2"))
            .map(|record| serde_json::to_vec(record).unwrap().len() + 1)
            .sum();

        let bytes = prune_and_serialize_events_with_limit(&mut records, now, &config, kept_budget);
        assert!(bytes.len() <= kept_budget);
        assert_eq!(records.len(), 2);

        let summaries: Vec<String> = String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|line| {
                serde_json::from_str::<PersistedEvent>(line)
                    .unwrap()
                    .event
                    .summary
            })
            .collect();
        assert_eq!(summaries, vec!["kept-1".to_string(), "kept-2".to_string()]);
    }

    #[tokio::test]
    async fn atomic_writes_overwrite_cleanly_without_leaving_temp_files() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join(EVENTS_FILE);

        write_atomic(target.clone(), ".events-", b"first\n".to_vec())
            .await
            .unwrap();
        write_atomic(target.clone(), ".events-", b"second\n".to_vec())
            .await
            .unwrap();

        assert_eq!(std::fs::read_to_string(&target).unwrap(), "second\n");
        let entries: Vec<String> = std::fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![EVENTS_FILE.to_string()]);
    }

    #[tokio::test]
    async fn global_hub_receives_events() {
        let temp = tempfile::tempdir().unwrap();
        let hub = DiagnosticsHub::new(test_config(&temp), test_store().await)
            .await
            .unwrap();
        DiagnosticsHub::install_global(hub.clone());
        assert!(global().is_some());
        record(sync_event("database is locked"));
        assert_eq!(hub.reports().await.len(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn storage_permissions_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let hub = DiagnosticsHub::new(config.clone(), test_store().await)
            .await
            .unwrap();
        hub.record(sync_event("database is locked"));
        hub.flush().await;

        let dir_mode = std::fs::metadata(&config.data_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        for file in ["events.jsonl", "dismissed.json"] {
            let mode = std::fs::metadata(config.data_dir.join(file))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "unexpected mode for {file}");
        }
    }

    #[tokio::test]
    async fn ignorable_upstream_provider_errors_are_dropped_while_actionable_ones_remain() {
        let temp = tempfile::tempdir().unwrap();
        let hub = DiagnosticsHub::new(test_config(&temp), test_store().await)
            .await
            .unwrap();
        let now = at("2026-12-06T12:00:00Z");

        for message in [
            "OpenAI Responses 401 Unauthorized: invalid api key",
            "OpenAI Responses 402 Payment Required: insufficient balance",
            "OpenAI Responses 403 Forbidden: AWS Quick OIDC denied",
            "Anthropic 429 Too Many Requests: rate limit",
        ] {
            let event = DiagnosticEvent::new(
                DiagnosticCode::ProviderRetry,
                format!("Agent run failed: {message}"),
            )
            .with_error("provider", message);
            hub.record_at(event, now);
        }
        assert!(hub.reports_at(now).await.is_empty());

        let actionable = DiagnosticEvent::new(
            DiagnosticCode::ProviderRetry,
            "Agent run failed: OpenAI Responses 400 Bad Request: invalid schema",
        )
        .with_error(
            "provider",
            "OpenAI Responses 400 Bad Request: invalid schema",
        );
        hub.record_at(actionable, now);

        let reports = hub.reports_at(now).await;
        assert_eq!(reports.len(), 1);
        assert!(reports[0].summary.contains("400 Bad Request"));
    }

    #[tokio::test]
    async fn persisted_upstream_403_reports_are_hidden_after_upgrade() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        std::fs::create_dir_all(&config.data_dir).unwrap();
        let stale = DiagnosticEvent::new(
            DiagnosticCode::ProviderRetry,
            "Agent run failed: OpenAI Responses 403 Forbidden: upstream denied",
        )
        .with_error(
            "provider",
            "OpenAI Responses 403 Forbidden: upstream denied",
        );
        let now = Utc::now();
        let persisted = PersistedEvent {
            event: stale,
            occurrences: 1,
            first_seen: now,
            last_seen: now,
        };
        std::fs::write(
            config.data_dir.join(EVENTS_FILE),
            format!("{}\n", serde_json::to_string(&persisted).unwrap()),
        )
        .unwrap();

        let hub = DiagnosticsHub::new(config, test_store().await)
            .await
            .unwrap();
        assert!(hub.reports().await.is_empty());
    }
}
