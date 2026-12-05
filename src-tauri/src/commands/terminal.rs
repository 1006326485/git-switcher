use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde::Serialize;
use sysinfo::{Pid, ProcessesToUpdate, System};
use tauri::{AppHandle, Emitter, Manager, State};
use uuid::Uuid;

use crate::AppError;

/// Monotonic-enough wall clock (epoch milliseconds) shared with the pty reader
/// thread. The reader bumps it on every chunk without taking the session list
/// lock, so a chatty shell cannot contend with the UI.
type ActivityClock = Arc<AtomicU64>;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Tab metadata for one terminal session, shared by every window.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SessionMeta {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub project_key: String,
    pub project_title: String,
    pub command: Option<String>,
    pub exited: bool,
}

#[derive(Serialize, Clone)]
struct TerminalDataEvent {
    id: String,
    data: String,
}

/// Broadcast payload naming the tab every window should treat as active.
#[derive(Serialize, Clone)]
struct ActiveEvent {
    id: String,
}

pub struct TerminalSession {
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    child: Mutex<Box<dyn Child + Send + Sync>>,
    /// PID of the shell process. The idle reaper uses it to tell a shell that
    /// is merely sitting at its prompt from one still running a foreground job
    /// (ssh, an editor, a dev server…), which must never be torn down for being
    /// "quiet".
    pid: Option<u32>,
}

impl TerminalSession {
    /// Spawns the system default shell in a new pty; the returned reader streams its output.
    fn spawn(cwd: &str, cols: u16, rows: u16) -> Result<(Self, Box<dyn Read + Send>), AppError> {
        let pair = native_pty_system()
            .openpty(pty_size(cols, rows))
            .map_err(|e| AppError::Other(format!("failed to open pty: {}", e)))?;
        let mut cmd = CommandBuilder::new_default_prog();
        cmd.cwd(resolve_cwd(cwd));
        if std::env::var_os("TERM").is_none() {
            cmd.env("TERM", "xterm-256color");
        }
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| AppError::Other(format!("failed to spawn shell: {}", e)))?;
        drop(pair.slave);
        let pid = child.process_id();
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| AppError::Other(format!("failed to open pty reader: {}", e)))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| AppError::Other(format!("failed to open pty writer: {}", e)))?;
        let session = Self {
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            child: Mutex::new(child),
            pid,
        };
        Ok((session, reader))
    }

    fn kill(&self) {
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(e) = child.kill() {
            log::warn!("failed to kill terminal child: {}", e);
        }
    }
}

/// One tracked terminal. The pty is dropped when the shell exits but the
/// metadata stays as a tombstone until the session is explicitly closed,
/// so open tabs survive in every window.
struct TerminalEntry {
    session: Option<TerminalSession>,
    meta: SessionMeta,
    /// Epoch millis of the last sign of life (spawn, input, output, resize,
    /// selection, exit). Read by the idle reaper to decide what to reclaim.
    last_activity: ActivityClock,
}

/// A tiny, lock-free-while-collected view of one tracked tab used by the task
/// manager: enough to identify the process tree without holding the entry lock
/// while sysinfo walks the process table.
struct SessionUsage {
    id: String,
    title: String,
    pid: Option<u32>,
    exited: bool,
    command: Option<String>,
    idle_ms: u64,
    project_key: String,
    project_title: String,
}

#[derive(Default)]
pub struct TerminalManager {
    entries: Mutex<Vec<TerminalEntry>>,
    /// The tab last brought to the front, shared by every window so the
    /// built-in panel and the summoned window cannot disagree. `None` until a
    /// window has reported a selection.
    active: Mutex<Option<String>>,
}

impl TerminalManager {
    fn entries(&self) -> MutexGuard<'_, Vec<TerminalEntry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn active_guard(&self) -> MutexGuard<'_, Option<String>> {
        self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn insert(
        &self,
        session: TerminalSession,
        meta: SessionMeta,
        last_activity: ActivityClock,
    ) {
        self.entries().push(TerminalEntry {
            session: Some(session),
            meta,
            last_activity,
        });
    }

    /// Session metadata in creation order — the shared tab list of all windows.
    pub fn list(&self) -> Vec<SessionMeta> {
        self.entries().iter().map(|e| e.meta.clone()).collect()
    }

    /// The tab whichever window last switched to, if that session still
    /// exists. A stale id (its session closed underneath) reads as no
    /// selection so a fresh window falls back to its own default.
    pub fn active_id(&self) -> Option<String> {
        let entries = self.entries();
        let active = self.active_guard();
        match active.as_deref() {
            Some(id) if entries.iter().any(|e| e.meta.id == id) => Some(id.to_string()),
            _ => None,
        }
    }

    /// Records the tab a window brought to the front. Returns whether it
    /// actually changed so the caller broadcasts only on a real switch — the
    /// windows echo each other's selections back, and this keeps that from
    /// looping. An unknown id is rejected rather than remembered: no window
    /// could honour a selection pointing at a tab that does not exist.
    pub fn set_active(&self, id: &str) -> Result<bool, AppError> {
        let mut entries = self.entries();
        let entry = entries
            .iter_mut()
            .find(|e| e.meta.id == id)
            .ok_or_else(|| AppError::NotFound(format!("terminal session {}", id)))?;
        // Bringing a tab to the front is itself a sign of life: reset its idle
        // clock so the reaper never acts on the tab the user is looking at.
        entry.last_activity.store(now_ms(), Ordering::Relaxed);
        let mut active = self.active_guard();
        if active.as_deref() == Some(id) {
            return Ok(false);
        }
        *active = Some(id.to_string());
        Ok(true)
    }

    /// Replaces the shared tab order. `ordered_ids` must be a permutation of
    /// the tracked sessions — a partial or stale list (a window that raced a
    /// close or a new tab) is rejected rather than silently reordering a list
    /// it does not fully describe.
    pub fn reorder(&self, ordered_ids: &[String]) -> Result<(), AppError> {
        let mut entries = self.entries();
        if ordered_ids.len() != entries.len() {
            return Err(AppError::Other(format!(
                "reorder expected {} sessions, got {}",
                entries.len(),
                ordered_ids.len()
            )));
        }
        let mut position = HashMap::with_capacity(ordered_ids.len());
        for (index, id) in ordered_ids.iter().enumerate() {
            if position.insert(id.as_str(), index).is_some() {
                return Err(AppError::Other("reorder ids are not unique".to_string()));
            }
        }
        for entry in entries.iter() {
            if !position.contains_key(entry.meta.id.as_str()) {
                return Err(AppError::Other(format!(
                    "reorder missing session {}",
                    entry.meta.id
                )));
            }
        }
        entries.sort_by_key(|entry| position[entry.meta.id.as_str()]);
        Ok(())
    }

    /// Retitles a session from the shell's own title report (OSC 0/2), which
    /// is how iTerm2's tabs track the cwd and the running command. A session
    /// opened with an explicit command keeps the name it was given: "pnpm run
    /// dev" says more than whatever that process later reports. Returns
    /// whether anything changed so the caller can skip a pointless broadcast —
    /// shells re-report the same title on every prompt.
    pub fn set_title(&self, id: &str, title: &str) -> Result<bool, AppError> {
        let title = title.trim();
        let mut entries = self.entries();
        let entry = entries
            .iter_mut()
            .find(|entry| entry.meta.id == id)
            .ok_or_else(|| AppError::NotFound(format!("terminal session {}", id)))?;
        if title.is_empty() || entry.meta.command.is_some() || entry.meta.title == title {
            return Ok(false);
        }
        entry.meta.title = title.to_string();
        Ok(true)
    }

    pub fn write(&self, id: &str, data: &str) -> Result<(), AppError> {
        let entries = self.entries();
        let entry = Self::get(&entries, id)?;
        let session = Self::live(entry)?;
        let mut writer = session
            .writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        writer.write_all(data.as_bytes()).map_err(AppError::Io)?;
        writer.flush().map_err(AppError::Io)?;
        entry.last_activity.store(now_ms(), Ordering::Relaxed);
        Ok(())
    }

    pub fn resize(&self, id: &str, cols: u16, rows: u16) -> Result<(), AppError> {
        let entries = self.entries();
        let entry = Self::get(&entries, id)?;
        let session = Self::live(entry)?;
        let master = session
            .master
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        master
            .resize(pty_size(cols, rows))
            .map_err(|e| AppError::Other(format!("failed to resize terminal: {}", e)))?;
        entry.last_activity.store(now_ms(), Ordering::Relaxed);
        Ok(())
    }

    pub fn kill_all(&self) {
        {
            let mut entries = self.entries();
            for entry in entries.iter() {
                if let Some(session) = &entry.session {
                    session.kill();
                }
            }
            entries.clear();
        }
        *self.active_guard() = None;
    }

    /// Removes the session (live or exited) for good.
    pub fn close(&self, id: &str) -> Result<(), AppError> {
        {
            let mut entries = self.entries();
            let index = entries
                .iter()
                .position(|e| e.meta.id == id)
                .ok_or_else(|| AppError::NotFound(format!("terminal session {}", id)))?;
            let entry = entries.remove(index);
            if let Some(session) = entry.session {
                session.kill();
            }
        }
        // Closing the tab that was in front leaves no selection behind; the
        // closing window immediately reports the sibling it falls back to.
        let mut active = self.active_guard();
        if active.as_deref() == Some(id) {
            *active = None;
        }
        Ok(())
    }

    /// Shell exited: drop the pty, keep the tab metadata as a tombstone.
    pub fn mark_exited(&self, id: &str) {
        let mut entries = self.entries();
        if let Some(entry) = entries.iter_mut().find(|e| e.meta.id == id) {
            entry.session = None;
            entry.meta.exited = true;
            // Start the tombstone's idle clock now, so a finished tab lingers
            // for a full timeout before the reaper closes it.
            entry.last_activity.store(now_ms(), Ordering::Relaxed);
        }
    }

    /// Reclaims idle sessions. A live shell that has been quiet for `timeout`
    /// **and is sitting at its prompt with no child processes** is stopped (its
    /// tab stays as a tombstone and can be restarted); a shell still running a
    /// foreground job (ssh, an editor, a server…) is left alone no matter how
    /// quiet it is. An already-exited tab that has sat untouched for `timeout`
    /// is closed outright. The tab currently in front is never touched, and if
    /// no window has reported a selection we do nothing rather than guess.
    /// Returns the number of sessions reclaimed.
    pub fn reap_idle(&self, timeout: Duration) -> usize {
        // No shared selection means we cannot tell which tab a window is
        // showing; leave everything alone instead of reaping blindly.
        let active = match self.active_id() {
            Some(id) => id,
            None => return 0,
        };
        let timeout_ms = timeout.as_millis() as u64;
        let now = now_ms();
        let mut entries = self.entries();
        let mut reclaimed = 0usize;
        for entry in entries.iter_mut() {
            if entry.meta.id == active {
                continue;
            }
            if now.saturating_sub(entry.last_activity.load(Ordering::Relaxed)) < timeout_ms {
                continue;
            }
            if let Some(session) = &entry.session {
                // Never stop a shell that is still running something (ssh, an
                // editor, a dev server…). "Quiet" only means reclaimable when
                // the shell is back at an idle prompt with no child processes.
                let busy = match session.pid {
                    Some(pid) => has_living_descendants(pid),
                    None => true,
                };
                if busy {
                    continue;
                }
                session.kill();
                reclaimed += 1;
            }
        }
        let before = entries.len();
        entries.retain(|entry| {
            if entry.meta.id == active || entry.session.is_some() {
                return true;
            }
            !(entry.meta.exited
                && now.saturating_sub(entry.last_activity.load(Ordering::Relaxed)) >= timeout_ms)
        });
        reclaimed += before - entries.len();
        reclaimed
    }

    /// Snapshot of every tracked tab (live or tombstone) for the task manager.
    /// Collects under the entry lock, then releases it; caller scans processes.
    fn usage_snapshot(&self) -> Vec<SessionUsage> {
        let now = now_ms();
        let entries = self.entries();
        entries
            .iter()
            .map(|entry| SessionUsage {
                id: entry.meta.id.clone(),
                title: entry.meta.title.clone(),
                pid: entry.session.as_ref().and_then(|session| session.pid),
                exited: entry.meta.exited,
                command: entry.meta.command.clone(),
                idle_ms: now.saturating_sub(entry.last_activity.load(Ordering::Relaxed)),
                project_key: entry.meta.project_key.clone(),
                project_title: entry.meta.project_title.clone(),
            })
            .collect()
    }

    fn get<'a>(entries: &'a [TerminalEntry], id: &str) -> Result<&'a TerminalEntry, AppError> {
        entries
            .iter()
            .find(|e| e.meta.id == id)
            .ok_or_else(|| AppError::NotFound(format!("terminal session {}", id)))
    }

    fn live(entry: &TerminalEntry) -> Result<&TerminalSession, AppError> {
        entry
            .session
            .as_ref()
            .ok_or_else(|| AppError::NotFound(format!("terminal session {}", entry.meta.id)))
    }
}

fn pty_size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows: rows.max(1),
        cols: cols.max(1),
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn resolve_cwd(cwd: &str) -> PathBuf {
    let path = Path::new(cwd);
    if !cwd.is_empty() && path.is_dir() {
        return path.to_path_buf();
    }
    if let Some(home) = dirs::home_dir() {
        return home;
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn default_shell_name() -> String {
    #[cfg(unix)]
    let (var, fallback) = ("SHELL", "sh");
    #[cfg(windows)]
    let (var, fallback) = ("COMSPEC", "cmd");
    std::env::var(var)
        .ok()
        .and_then(|p| {
            Path::new(&p)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| fallback.to_string())
}

/// Whether `pid` has at least one living descendant process.
///
/// A shell resting at its prompt has none, so it is safe to reclaim once it has
/// been quiet long enough. A shell that is running `ssh`, `vim`, a test runner
/// or a long-lived server has at least the foreground job (and everything it
/// spawned), so it is "busy" even if no bytes have crossed the pty recently —
/// tearing it down would kill the remote session or the running task. When we
/// cannot resolve the pid we report busy, to fail safe.
fn has_living_descendants(pid: u32) -> bool {
    let mut system = match System::new() {
        Ok(system) => system,
        // Can't enumerate processes → assume busy so we never kill blindly.
        Err(_) => return true,
    };
    system.refresh_processes(ProcessesToUpdate::All, true);
    let root = Pid::from_u32(pid);
    // Any descendant implies at least one direct child, so checking for a
    // child of `pid` is enough to know the shell is running a foreground job.
    system
        .processes()
        .values()
        .any(|process| process.parent() == Some(root))
}

fn broadcast_sessions(app: &AppHandle, manager: &TerminalManager) {
    if let Err(e) = app.emit("terminal-sessions", manager.list()) {
        log::warn!("failed to emit terminal-sessions: {}", e);
    }
}

/// Reads the idle-reclaim setting and, when enabled, reclaims idle terminals.
/// Called from a periodic task in `lib.rs`; a no-op when the switch is off.
pub fn reap_idle_if_enabled(app: &AppHandle) {
    let settings = match app
        .state::<crate::commands::settings::SettingsStore>()
        .get_all()
    {
        Ok(settings) => settings,
        Err(e) => {
            log::warn!("idle reaper could not read settings: {}", e);
            return;
        }
    };
    if !settings.terminal_idle_reclaim {
        return;
    }
    let minutes = settings.terminal_idle_timeout_mins.max(1);
    let timeout = Duration::from_secs(u64::from(minutes) * 60);
    let state = app.state::<TerminalManager>();
    let reclaimed = state.reap_idle(timeout);
    if reclaimed > 0 {
        log::info!("Reclaimed {} idle terminal session(s)", reclaimed);
        broadcast_sessions(app, &state);
    }
}

/// Persistent sysinfo handle for the task manager. Keeping one `System` lets
/// process CPU% be computed as a delta between snapshots (a fresh `System` per
/// call would read 0% every time). Guarded by a mutex and only touched while the
/// task-manager dialog is polling.
#[derive(Default)]
pub struct ResourceMonitor {
    system: Mutex<Option<System>>,
}

/// One row of the Chrome-style task manager.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskUsageRow {
    pub id: String,
    /// "terminal" | "app" | "webview"
    pub kind: String,
    pub title: String,
    pub pid: Option<u32>,
    /// CPU percent (may exceed 100 on multi-core machines).
    pub cpu: f32,
    /// Resident memory in bytes.
    pub memory: u64,
    pub process_count: u32,
    /// "running" | "exited"
    pub status: String,
    pub idle_ms: Option<u64>,
    pub command: Option<String>,
    /// Project this terminal belongs to (empty for the app/webview rows). Tasks
    /// sharing a project key are grouped together in the task manager.
    pub project_key: String,
    pub project_title: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSnapshot {
    pub rows: Vec<TaskUsageRow>,
    pub total_cpu: f32,
    pub total_memory: u64,
    pub process_count: u32,
    pub sampled_at_ms: u64,
    /// False when sysinfo could not be initialized; the frontend shows a hint.
    pub supported: bool,
}

/// Builds a parent → children index so a shell's whole job tree can be summed.
fn build_child_map(system: &System) -> HashMap<Pid, Vec<Pid>> {
    let mut map: HashMap<Pid, Vec<Pid>> = HashMap::new();
    for (pid, process) in system.processes() {
        if let Some(parent) = process.parent() {
            map.entry(parent).or_default().push(*pid);
        }
    }
    map
}

/// Aggregated (cpu%, resident bytes, process count) for a pid and all of its
/// descendants. Returns zeros when the pid is not visible (e.g. it just exited).
fn subtree_usage(system: &System, children: &HashMap<Pid, Vec<Pid>>, root: Pid) -> (f32, u64, u32) {
    let mut total_cpu = 0.0f32;
    let mut total_mem = 0u64;
    let mut count = 0u32;
    let mut seen = std::collections::HashSet::new();
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        if let Some(process) = system.process(pid) {
            total_cpu += process.cpu_usage();
            total_mem += process.memory();
            count += 1;
        }
        if let Some(kids) = children.get(&pid) {
            stack.extend(kids.iter().copied());
        }
    }
    (total_cpu, total_mem, count)
}

/// Chrome-style resource snapshot for the in-app task manager. One row per
/// terminal tab (its shell + the job tree it spawned), plus the host process and
/// the WebKit render helpers. Synchronous so it can reuse the persistent
/// `ResourceMonitor` `System`; the frontend only calls it while the panel is open.
#[tauri::command]
pub fn task_manager_snapshot(
    manager: State<'_, TerminalManager>,
    monitor: State<'_, ResourceMonitor>,
) -> TaskSnapshot {
    let sessions = manager.usage_snapshot();

    let mut guard = monitor
        .system
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if guard.is_none() {
        match System::new() {
            Ok(system) => *guard = Some(system),
            Err(e) => {
                log::warn!("task manager: cannot initialize sysinfo: {}", e);
                let rows = sessions
                    .into_iter()
                    .map(|session| TaskUsageRow {
                        id: session.id,
                        kind: "terminal".to_string(),
                        title: session.title,
                        pid: session.pid,
                        cpu: 0.0,
                        memory: 0,
                        process_count: 0,
                        status: if session.exited { "exited" } else { "running" }.to_string(),
                        idle_ms: Some(session.idle_ms),
                        command: session.command,
                        project_key: session.project_key,
                        project_title: session.project_title,
                    })
                    .collect();
                return TaskSnapshot {
                    rows,
                    total_cpu: 0.0,
                    total_memory: 0,
                    process_count: 0,
                    sampled_at_ms: now_ms(),
                    supported: false,
                };
            }
        }
    }
    let system = guard.as_mut().expect("system initialized above");
    system.refresh_processes(ProcessesToUpdate::All, true);
    let children = build_child_map(system);

    let mut rows: Vec<TaskUsageRow> = Vec::with_capacity(sessions.len() + 2);
    for session in sessions {
        let (cpu, memory, process_count) = match session.pid {
            Some(pid) if !session.exited => subtree_usage(system, &children, Pid::from_u32(pid)),
            _ => (0.0, 0, 0),
        };
        rows.push(TaskUsageRow {
            id: session.id,
            kind: "terminal".to_string(),
            title: session.title,
            pid: session.pid,
            cpu,
            memory,
            process_count,
            status: if session.exited { "exited" } else { "running" }.to_string(),
            idle_ms: Some(session.idle_ms),
            command: session.command,
            project_key: session.project_key,
            project_title: session.project_title,
        });
    }

    // The app's own process (Rust backend + background-service tasks). Counted
    // as a single process — its descendants include every terminal shell, and
    // those are already itemised above, so summing the subtree would double-count.
    let host_pid = std::process::id();
    let (host_cpu, host_mem, host_count) = match system.process(Pid::from_u32(host_pid)) {
        Some(process) => (process.cpu_usage(), process.memory(), 1u32),
        None => (0.0, 0, 0u32),
    };
    rows.push(TaskUsageRow {
        id: "__app__".to_string(),
        kind: "app".to_string(),
        title: String::new(),
        pid: Some(host_pid),
        cpu: host_cpu,
        memory: host_mem,
        process_count: host_count,
        status: "running".to_string(),
        idle_ms: None,
        command: None,
        project_key: String::new(),
        project_title: String::new(),
    });

    // WebKit render helpers (WebContent / GPU / Networking on macOS) roll up
    // into a single "interface" row so the UI's memory is visible too.
    let mut web_cpu = 0.0f32;
    let mut web_mem = 0u64;
    let mut web_count = 0u32;
    for process in system.processes().values() {
        if process.name().to_string_lossy().contains("WebKit") {
            web_cpu += process.cpu_usage();
            web_mem += process.memory();
            web_count += 1;
        }
    }
    if web_count > 0 {
        rows.push(TaskUsageRow {
            id: "__webview__".to_string(),
            kind: "webview".to_string(),
            title: String::new(),
            pid: None,
            cpu: web_cpu,
            memory: web_mem,
            process_count: web_count,
            status: "running".to_string(),
            idle_ms: None,
            command: None,
            project_key: String::new(),
            project_title: String::new(),
        });
    }

    let total_cpu = rows.iter().map(|row| row.cpu).sum();
    let total_memory = rows.iter().map(|row| row.memory).sum();
    let process_count = rows.iter().map(|row| row.process_count).sum();
    TaskSnapshot {
        rows,
        total_cpu,
        total_memory,
        process_count,
        sampled_at_ms: now_ms(),
        supported: true,
    }
}

fn spawn_reader_thread(
    app: AppHandle,
    id: String,
    mut reader: Box<dyn Read + Send>,
    activity: ActivityClock,
) {
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    // Any output is a sign of life: bump the idle clock before
                    // fanning the bytes out to every window.
                    activity.store(now_ms(), Ordering::Relaxed);
                    let data = base64::engine::general_purpose::STANDARD.encode(&buf[..n]);
                    // Broadcast: every window renders its own xterm for the
                    // same shared pty stream.
                    if let Err(e) = app.emit(
                        "terminal-data",
                        TerminalDataEvent {
                            id: id.clone(),
                            data,
                        },
                    ) {
                        log::warn!("failed to emit terminal-data: {}", e);
                    }
                }
            }
        }
        let state = app.state::<TerminalManager>();
        state.mark_exited(&id);
        broadcast_sessions(&app, &state);
    });
}

fn spawn_registered_session(
    app: &AppHandle,
    cwd: &str,
    cols: u16,
    rows: u16,
    title: Option<String>,
    project_title: Option<String>,
    command: Option<String>,
) -> Result<SessionMeta, AppError> {
    let (session, reader) = TerminalSession::spawn(cwd, cols, rows)?;
    let state = app.state::<TerminalManager>();
    let id = Uuid::new_v4().to_string();
    let meta = SessionMeta {
        id: id.clone(),
        title: title.unwrap_or_else(default_shell_name),
        project_key: cwd.to_string(),
        project_title: project_title.unwrap_or_else(|| "Terminal".to_string()),
        cwd: cwd.to_string(),
        command,
        exited: false,
    };
    let activity: ActivityClock = Arc::new(AtomicU64::new(now_ms()));
    state.insert(session, meta.clone(), activity.clone());
    spawn_reader_thread(app.clone(), id, reader, activity);
    broadcast_sessions(app, &state);
    Ok(meta)
}

/// Tray quick-launch: opens a session and types `command` into it, without
/// any window open. Every window picks the new tab up via `terminal-sessions`.
pub fn open_and_run(
    app: &AppHandle,
    cwd: &str,
    project_title: &str,
    title: &str,
    command: Option<&str>,
) -> Result<SessionMeta, AppError> {
    let meta = spawn_registered_session(
        app,
        cwd,
        80,
        24,
        Some(title.to_string()),
        Some(project_title.to_string()),
        command.map(|c| c.to_string()),
    )?;
    if let Some(cmd) = command {
        let state = app.state::<TerminalManager>();
        state.write(&meta.id, &format!("{}\r", cmd))?;
    }
    Ok(meta)
}

#[tauri::command]
pub async fn terminal_open(
    app: AppHandle,
    cwd: String,
    cols: u16,
    rows: u16,
    title: Option<String>,
    project_title: Option<String>,
    command: Option<String>,
) -> Result<SessionMeta, AppError> {
    spawn_registered_session(&app, &cwd, cols, rows, title, project_title, command)
}

#[tauri::command]
pub async fn terminal_list(
    state: State<'_, TerminalManager>,
) -> Result<Vec<SessionMeta>, AppError> {
    Ok(state.list())
}

/// The tab currently in front, shared by every window. `None` until a window
/// has reported a selection, so a freshly opened window falls back to its own
/// default instead of assuming an arbitrary tab.
#[tauri::command]
pub fn terminal_get_active(state: State<'_, TerminalManager>) -> Option<String> {
    state.active_id()
}

/// A window brought a tab to the front. Record it and tell the others so the
/// built-in panel and the summoned window cannot disagree about the active
/// tab. Only a real switch broadcasts, which stops the windows' echo loop.
#[tauri::command]
pub fn terminal_set_active(
    app: AppHandle,
    state: State<'_, TerminalManager>,
    id: String,
) -> Result<(), AppError> {
    if state.set_active(&id)? {
        if let Err(e) = app.emit("terminal-active", ActiveEvent { id }) {
            log::warn!("failed to emit terminal-active: {}", e);
        }
    }
    Ok(())
}

/// Drag-reorder of tabs / project groups: the frontend sends the full list in
/// its new order and every other window re-renders from the broadcast.
#[tauri::command]
pub async fn terminal_reorder(
    app: AppHandle,
    state: State<'_, TerminalManager>,
    ordered_ids: Vec<String>,
) -> Result<(), AppError> {
    state.reorder(&ordered_ids)?;
    broadcast_sessions(&app, &state);
    Ok(())
}

/// A shell reported its own title (OSC 0/2). Tabs follow it the way iTerm2's
/// do, and the broadcast keeps every window's tab list identical.
#[tauri::command]
pub async fn terminal_set_title(
    app: AppHandle,
    state: State<'_, TerminalManager>,
    id: String,
    title: String,
) -> Result<(), AppError> {
    if state.set_title(&id, &title)? {
        broadcast_sessions(&app, &state);
    }
    Ok(())
}

#[tauri::command]
pub async fn terminal_write(
    state: State<'_, TerminalManager>,
    id: String,
    data: String,
) -> Result<(), AppError> {
    state.write(&id, &data)
}

#[tauri::command]
pub async fn terminal_resize(
    state: State<'_, TerminalManager>,
    id: String,
    cols: u16,
    rows: u16,
) -> Result<(), AppError> {
    state.resize(&id, cols, rows)
}

#[tauri::command]
pub async fn terminal_close(
    app: AppHandle,
    state: State<'_, TerminalManager>,
    id: String,
) -> Result<(), AppError> {
    state.close(&id)?;
    broadcast_sessions(&app, &state);
    Ok(())
}

// Must stay synchronous: async commands are dispatched onto a tokio worker
// thread, but `dismiss_terminal_window` hands focus back to the previously
// active app via AppKit (`platform::focus_previous_app`), which requires the
// main thread and silently no-ops elsewhere. Dismissing from a worker thread
// therefore skipped the hand-off and left this app's main window in front.
#[tauri::command]
pub fn terminal_window_dismiss(app: AppHandle) -> Result<(), AppError> {
    if let Some(window) = app.get_webview_window(crate::hotkeys::TERMINAL_WINDOW_LABEL) {
        crate::hotkeys::dismiss_terminal_window(&window);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(id: &str) -> SessionMeta {
        SessionMeta {
            id: id.to_string(),
            title: "zsh".to_string(),
            cwd: String::new(),
            project_key: String::new(),
            project_title: "Terminal".to_string(),
            command: None,
            exited: false,
        }
    }

    fn fresh_clock() -> ActivityClock {
        Arc::new(AtomicU64::new(now_ms()))
    }

    #[test]
    fn unknown_session_operations_return_not_found() {
        let manager = TerminalManager::default();
        assert!(matches!(
            manager.write("missing", "ls\n"),
            Err(AppError::NotFound(_))
        ));
        assert!(matches!(
            manager.resize("missing", 80, 24),
            Err(AppError::NotFound(_))
        ));
        assert!(matches!(
            manager.close("missing"),
            Err(AppError::NotFound(_))
        ));
    }

    #[test]
    fn spawned_session_supports_write_resize_and_close() {
        let manager = TerminalManager::default();
        let (session, _reader) = TerminalSession::spawn("", 80, 24).unwrap();
        manager.insert(session, meta("t1"), fresh_clock());
        assert!(manager.list().len() == 1);

        assert!(manager.write("t1", "").is_ok());
        assert!(manager.resize("t1", 100, 30).is_ok());
        assert!(manager.close("t1").is_ok());

        assert!(manager.list().is_empty());
    }

    #[test]
    fn kill_all_reaps_every_session() {
        let manager = TerminalManager::default();
        let (a, _reader_a) = TerminalSession::spawn("", 80, 24).unwrap();
        let (b, _reader_b) = TerminalSession::spawn("", 80, 24).unwrap();
        manager.insert(a, meta("a"), fresh_clock());
        manager.insert(b, meta("b"), fresh_clock());
        manager.kill_all();
        assert!(manager.list().is_empty());
    }

    #[test]
    fn list_preserves_insertion_order() {
        let manager = TerminalManager::default();
        let (a, _reader_a) = TerminalSession::spawn("", 80, 24).unwrap();
        let (b, _reader_b) = TerminalSession::spawn("", 80, 24).unwrap();
        manager.insert(a, meta("a"), fresh_clock());
        manager.insert(b, meta("b"), fresh_clock());
        let ids: Vec<String> = manager.list().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, vec!["a".to_string(), "b".to_string()]);
    }

    /// Reorder only touches metadata, so these tests seed entries without a
    /// pty: opening one needs OS pty permissions the sandbox may not grant.
    fn manager_with(ids: &[&str]) -> TerminalManager {
        let manager = TerminalManager::default();
        {
            let mut entries = manager.entries();
            for id in ids {
                entries.push(TerminalEntry {
                    session: None,
                    meta: meta(id),
                    last_activity: fresh_clock(),
                });
            }
        }
        manager
    }

    fn ids_of(manager: &TerminalManager) -> Vec<String> {
        manager.list().into_iter().map(|m| m.id).collect()
    }

    #[test]
    fn reorder_applies_a_full_permutation() {
        let manager = manager_with(&["a", "b", "c"]);
        manager
            .reorder(&["c".to_string(), "a".to_string(), "b".to_string()])
            .unwrap();
        assert_eq!(ids_of(&manager), vec!["c", "a", "b"]);
    }

    #[test]
    fn reorder_rejects_a_partial_or_duplicated_list() {
        let manager = manager_with(&["a", "b"]);

        // A stale list from a window that has not seen the new tab yet.
        assert!(manager.reorder(&["a".to_string()]).is_err());
        // Same count, wrong ids.
        assert!(manager
            .reorder(&["a".to_string(), "a".to_string()])
            .is_err());
        // No reordering happened on either rejection.
        assert_eq!(ids_of(&manager), vec!["a", "b"]);
    }

    #[test]
    fn set_title_follows_the_shell_but_keeps_explicit_names() {
        let manager = manager_with(&["a", "b"]);

        // The shell's report is trimmed and stored.
        assert!(manager
            .set_title("a", "  ~/projects/git-switcher  ")
            .unwrap());
        assert_eq!(manager.list()[0].title, "~/projects/git-switcher");

        // Shells re-report the same title on every prompt: no churn, no
        // broadcast, and an empty report never blanks a tab.
        assert!(!manager.set_title("a", "~/projects/git-switcher").unwrap());
        assert!(!manager.set_title("a", "   ").unwrap());
        assert_eq!(manager.list()[0].title, "~/projects/git-switcher");

        // A tab opened with an explicit command keeps the name it was given.
        {
            let mut entries = manager.entries();
            entries[1].meta.command = Some("pnpm run dev".to_string());
        }
        assert!(!manager.set_title("b", "dev server").unwrap());
        assert_eq!(manager.list()[1].title, "zsh");

        // Unknown sessions are reported, not silently dropped.
        assert!(manager.set_title("gone", "x").is_err());
    }

    #[test]
    fn exited_sessions_keep_meta_until_closed() {
        let manager = TerminalManager::default();
        let (session, _reader) = TerminalSession::spawn("", 80, 24).unwrap();
        manager.insert(session, meta("t1"), fresh_clock());
        manager.mark_exited("t1");

        let list = manager.list();
        assert_eq!(list.len(), 1);
        assert!(list[0].exited);
        assert!(matches!(
            manager.write("t1", "ls\n"),
            Err(AppError::NotFound(_))
        ));
        assert!(manager.close("t1").is_ok());
        assert!(manager.list().is_empty());
    }

    #[test]
    fn active_tab_is_shared_and_validated() {
        let manager = manager_with(&["a", "b"]);
        assert_eq!(manager.active_id(), None);

        // A real switch reports "changed" so the caller broadcasts it.
        assert!(manager.set_active("b").unwrap());
        assert_eq!(manager.active_id(), Some("b".to_string()));

        // Re-selecting the tab already in front is a no-op: no rebroadcast, so
        // the windows echoing each other's selections back cannot loop.
        assert!(!manager.set_active("b").unwrap());

        // A tab that does not exist is rejected, not remembered.
        assert!(matches!(
            manager.set_active("missing"),
            Err(AppError::NotFound(_))
        ));
        assert_eq!(manager.active_id(), Some("b".to_string()));
    }

    #[test]
    fn closing_the_active_tab_clears_the_selection() {
        let manager = manager_with(&["a", "b"]);
        manager.set_active("a").unwrap();
        manager.close("a").unwrap();
        assert_eq!(manager.active_id(), None);

        // Closing a tab that is not in front leaves the selection alone.
        manager.set_active("b").unwrap();
        manager.close("a").unwrap_err();
        assert_eq!(manager.active_id(), Some("b".to_string()));
    }

    #[test]
    fn kill_all_clears_the_active_selection() {
        let manager = manager_with(&["a", "b"]);
        manager.set_active("a").unwrap();
        manager.kill_all();
        assert_eq!(manager.active_id(), None);
    }

    #[test]
    fn resolve_cwd_falls_back_to_home_for_missing_paths() {
        assert_eq!(resolve_cwd(""), dirs::home_dir().unwrap());
        assert_eq!(resolve_cwd("/does/not/exist"), dirs::home_dir().unwrap());
    }

    #[test]
    fn default_shell_name_is_never_empty() {
        assert!(!default_shell_name().is_empty());
    }

    fn settle_clock(manager: &TerminalManager, id: &str, seconds: u64) {
        let entries = manager.entries();
        let entry = entries.iter().find(|e| e.meta.id == id).unwrap();
        entry
            .last_activity
            .store(now_ms().saturating_sub(seconds * 1000), Ordering::Relaxed);
    }

    #[test]
    fn reap_idle_drops_forgotten_tombstones_but_keeps_active_and_fresh() {
        let manager = manager_with(&["active", "stale", "fresh"]);
        for id in ["active", "stale", "fresh"] {
            manager.mark_exited(id);
        }
        // Selecting a tab resets its idle clock to now; the "fresh" tab was
        // just exited, so only "stale" is old enough to reclaim.
        manager.set_active("active").unwrap();
        settle_clock(&manager, "stale", 3600);

        assert_eq!(
            manager.reap_idle(std::time::Duration::from_secs(30 * 60)),
            1
        );
        assert_eq!(ids_of(&manager), vec!["active", "fresh"]);
    }

    #[test]
    fn reap_idle_does_nothing_without_a_selection() {
        // No window has reported which tab is in front: guessing could reap
        // the tab the user is actually looking at, so the reaper stays idle.
        let manager = manager_with(&["a"]);
        manager.mark_exited("a");
        settle_clock(&manager, "a", 3600);
        assert_eq!(manager.reap_idle(std::time::Duration::from_secs(60)), 0);
        assert_eq!(ids_of(&manager), vec!["a"]);
    }

    #[test]
    fn reap_idle_never_expires_the_active_tab() {
        let manager = manager_with(&["a", "b"]);
        manager.mark_exited("a");
        manager.mark_exited("b");
        manager.set_active("a").unwrap();
        settle_clock(&manager, "a", 7200);
        settle_clock(&manager, "b", 7200);

        // The tab in front survives even when ancient; the other is reaped.
        assert_eq!(manager.reap_idle(std::time::Duration::from_secs(60)), 1);
        assert_eq!(ids_of(&manager), vec!["a"]);
    }

    #[test]
    fn has_living_descendants_is_false_for_an_unused_pid() {
        // A pid that cannot exist has no children, so a shell we cannot match
        // is treated as idle by this helper (the caller fails safe separately).
        assert!(!has_living_descendants(u32::MAX));
    }

    #[cfg(unix)]
    #[test]
    fn has_living_descendants_detects_a_running_child() {
        use std::process::{Command, Stdio};
        // A shell at its prompt has no child processes; a shell running `ssh`
        // (or any foreground job) does. Model the busy case with a real child.
        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        std::thread::sleep(std::time::Duration::from_millis(100));
        let busy = has_living_descendants(std::process::id());
        let _ = child.kill();
        let _ = child.wait();
        assert!(busy, "a process with a live child should read as busy");
    }

    #[test]
    fn usage_snapshot_reports_every_tracked_tab() {
        let manager = manager_with(&["a", "b"]);
        let rows = manager.usage_snapshot();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "a");
        assert_eq!(rows[1].id, "b");
        // Seeded tabs have no pty, so there is no pid to attribute usage to.
        assert!(rows.iter().all(|row| row.pid.is_none()));
        assert!(rows.iter().all(|row| !row.exited));
    }
}
