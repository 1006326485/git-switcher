use std::collections::{HashMap, HashSet};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde::Serialize;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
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
    /// P0-5: the label of the window that currently holds this session's PTY
    /// write capability, or `None` once the session has been released.
    ///
    /// Recorded at creation from the framework-injected window label — never
    /// from a renderer argument — and changed only through the explicit
    /// release/claim protocol. A session id by itself is not a capability: the
    /// IPC layer refuses `write`/`resize`/`close` from any window whose label
    /// does not match this value.
    pub owner: Option<String>,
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

/// POSIX signal primitives for the terminal cleanup path, with a no-op
/// fallback for non-Unix builds.
///
/// `libc` is linked by `std` but is not a direct dependency of this crate, so
/// the handful of calls we need are declared here instead of widening
/// `Cargo.toml`. The signal numbers are fixed by POSIX and identical on every
/// Unix we ship to (macOS, Linux, the BSDs).
mod signals {
    #[cfg(unix)]
    pub use unix::*;

    #[cfg(unix)]
    mod unix {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
            fn killpg(pgrp: i32, sig: i32) -> i32;
            fn getpgid(pid: i32) -> i32;
            #[cfg(test)]
            fn setsid() -> i32;
        }

        pub const SIGKILL: i32 = 9;
        pub const SIGTERM: i32 = 15;

        pub fn kill_pid(pid: u32, sig: i32) -> i32 {
            // SAFETY: plain syscall wrapper, no memory is touched.
            unsafe { kill(pid as i32, sig) }
        }

        pub fn kill_group(pgid: i32, sig: i32) -> i32 {
            // SAFETY: plain syscall wrapper, no memory is touched.
            unsafe { killpg(pgid, sig) }
        }

        pub fn group_of(pid: u32) -> i32 {
            // SAFETY: plain syscall wrapper, no memory is touched.
            unsafe { getpgid(pid as i32) }
        }

        /// `setsid()` — used only by the tests, to build a decoy that leads its
        /// own process group so a stale `killpg` would really reach it.
        #[cfg(test)]
        pub fn new_session() -> bool {
            // SAFETY: plain syscall wrapper, no memory is touched.
            unsafe { setsid() == 0 }
        }
    }

    #[cfg(not(unix))]
    mod unix {
        pub const SIGKILL: i32 = 0;
        pub const SIGTERM: i32 = 0;

        /// Windows has no process-group signal primitive; the direct child is
        /// still killed through its `Child` handle, which is enough to avoid
        /// leaking the shell itself.
        pub fn kill_pid(_pid: u32, _sig: i32) -> i32 {
            -1
        }

        pub fn kill_group(_pgid: i32, _sig: i32) -> i32 {
            -1
        }

        pub fn group_of(_pid: u32) -> i32 {
            -1
        }
    }
}

/// How long a process group gets between SIGTERM and SIGKILL.
const TERMINATE_GRACE: Duration = Duration::from_millis(400);
/// Upper bound on how long *any* cleanup path waits for a child to be reaped.
/// There is no unbounded `wait()` anywhere in this module: a cleanup pass must
/// never be able to hang app exit (TERM-C3).
const REAP_BUDGET: Duration = Duration::from_millis(1500);
const TERMINATE_POLL: Duration = Duration::from_millis(20);
/// Environment variable stamped on every shell we spawn. Descendants inherit
/// it, which lets cleanup prove a process group is still *ours* even after the
/// shell itself is gone and its pid has been recycled (TERM-C1).
const SESSION_MARKER_ENV: &str = "GIT_SWITCHER_TERMINAL_SESSION";
/// Longest command label a renderer may attach to a terminal tab.
const MAX_COMMAND_LABEL: usize = 200;

// Signals this module actually delivered, per thread. Tests assert on it to
// prove that a cleanup pass which refuses to touch a recycled pid really sent
// nothing; a thread-local ledger keeps those assertions exact even though the
// suite runs its terminal tests in parallel.
thread_local! {
    static SIGNALS_SENT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    // Signals that were *withheld* because the target no longer looked like the
    // process we spawned. Non-zero after a pid reuse means the guard worked.
    static STALE_SIGNALS_SKIPPED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn note_signal_sent() {
    SIGNALS_SENT.with(|count| count.set(count.get() + 1));
}

fn note_stale_signal_skipped() {
    STALE_SIGNALS_SKIPPED.with(|count| count.set(count.get() + 1));
}

/// Every shell process group this app currently owns. Read by the panic hook
/// when the process is about to die without reaching `RunEvent::Exit`.
static TRACKED_SESSIONS: Mutex<Vec<ProcessIdentity>> = Mutex::new(Vec::new());

fn track_session(identity: ProcessIdentity) {
    let mut tracked = TRACKED_SESSIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    tracked.retain(|known| known.pid != identity.pid);
    tracked.push(identity);
}

fn untrack_session(identity: &ProcessIdentity) {
    let mut tracked = TRACKED_SESSIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    tracked.retain(|known| known.pid != identity.pid);
}

/// Identity of the shell a session owns, captured once at spawn.
///
/// Every signal aimed at a process group or at a descendant is gated on this:
/// pids and pgids are recycled by the OS (macOS wraps them in a long-lived
/// app), so a bare pid is not evidence that the process we started is still
/// the one behind that number (TERM-C1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessIdentity {
    pid: u32,
    /// `sysinfo::Process::start_time()` of the shell, in epoch seconds.
    start_time: u64,
    /// Process group id. portable-pty spawns the shell through `setsid()`, so
    /// the shell leads its own session *and* group: pgid == sid == pid.
    pgid: i32,
}

impl ProcessIdentity {
    fn group_pid(&self) -> Pid {
        Pid::from_u32(self.pgid.max(0) as u32)
    }

    fn leader_pid(&self) -> Pid {
        Pid::from_u32(self.pid)
    }
}

/// Reads the process table once. `with_environ` is only needed by the identity
/// check; the cheap snapshot is enough for tree walks.
fn snapshot_system(with_environ: bool) -> Option<System> {
    let mut system = match System::new() {
        Ok(system) => system,
        Err(e) => {
            log::warn!("terminal cleanup: cannot enumerate processes: {}", e);
            return None;
        }
    };
    let kind = if with_environ {
        // `refresh_processes` hard-codes a kind without `environ`, so the
        // inherited session marker is only visible through the specifics call.
        ProcessRefreshKind::nothing().with_environ(UpdateKind::Always)
    } else {
        ProcessRefreshKind::nothing()
    };
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
    Some(system)
}

/// Captures the identity of a freshly spawned shell. Returns `None` when the
/// process cannot be found or has no group; the session still works, it simply
/// falls back to killing only its own (unreaped, therefore unambiguous) child.
fn capture_identity(pid: u32) -> Option<ProcessIdentity> {
    let system = snapshot_system(false)?;
    let process = system.process(Pid::from_u32(pid))?;
    // portable-pty spawns the shell through `setsid()`, so the shell always ends
    // up as its own process-group leader. `fork()` returns before the child has
    // run `pre_exec`, though, so reading the group immediately can record the
    // *parent's* group — which would make every later group signal fail
    // validation and silently leak descendants. Poll briefly for the real group.
    let deadline = Instant::now() + Duration::from_millis(500);
    let pgid = loop {
        let pgid = signals::group_of(pid);
        if pgid == pid as i32 || Instant::now() >= deadline {
            break pgid;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    if pgid <= 0 {
        return None;
    }
    Some(ProcessIdentity {
        pid,
        start_time: process.start_time(),
        pgid,
    })
}

/// Whether the process group behind `identity` is still the one this session
/// created.
///
/// Two independent proofs, in order of strength:
/// 1. the leader pid still exists with the *same start time* and still leads
///    the session, so the group cannot be a recycled pid; or
/// 2. the shell is gone but some process still sits in that session, started no
///    earlier than the session did, and carries the marker we stamped on the
///    shell's environment (inherited by every descendant).
///
/// Anything else is refused and counted as a stale-signal skip.
fn group_is_ours(system: &System, identity: &ProcessIdentity, marker: Option<&str>) -> bool {
    if let Some(process) = system.process(identity.leader_pid()) {
        if process.start_time() == identity.start_time
            && process.session_id() == Some(identity.group_pid())
        {
            return true;
        }
    }
    let expected = marker.map(|marker| format!("{}={}", SESSION_MARKER_ENV, marker));
    let group = identity.group_pid();
    system.processes().values().any(|process| {
        if process.session_id() != Some(group) || process.start_time() < identity.start_time {
            return false;
        }
        match expected.as_deref() {
            Some(expected) => process
                .environ()
                .iter()
                .any(|entry| entry.to_string_lossy() == expected),
            // Emergency path: no marker available. The (session, start time)
            // pair is weaker evidence, and is the best an untrusted crash path
            // can do without allocating.
            None => true,
        }
    })
}

/// Every process still in the session our shell leads, as `(pid, start_time)`.
///
/// This is the primitive a parent/child walk is missing: portable-pty spawns
/// the shell through `setsid()`, and an interactive shell puts each job in its
/// *own* process group, so `killpg(shell_pgid)` misses them — and once such a
/// job is re-parented to init (`nohup`, `ssh -f`, `brew services`) a tree walk
/// misses it too. Session membership survives both (TERM-C3).
///
/// What it still cannot reach is a process that called `setsid()` itself (a
/// `tmux` server, `setsid nohup …`): it has left our session entirely.
fn session_members_of(system: &System, identity: &ProcessIdentity) -> Vec<(Pid, u64)> {
    let group = identity.group_pid();
    system
        .processes()
        .values()
        .filter(|process| {
            process.pid() != identity.leader_pid() && process.session_id() == Some(group)
        })
        .map(|process| (process.pid(), process.start_time()))
        .collect()
}

/// Signals every descendant and session member of `identity`, re-validating
/// each pid against the snapshot immediately before the signal is sent.
fn signal_session_targets(system: &System, identity: &ProcessIdentity, sig: i32) {
    let mut targets = descendants_of(system, identity.leader_pid());
    for member in session_members_of(system, identity) {
        if !targets.iter().any(|(pid, _)| *pid == member.0) {
            targets.push(member);
        }
    }
    for (pid, start_time) in targets {
        // Re-validate: the pid may have died and been recycled between the
        // snapshot and this signal.
        match system.process(pid) {
            Some(process) if process.start_time() == start_time => {
                if signals::kill_pid(pid.as_u32(), sig) == 0 {
                    note_signal_sent();
                }
            }
            _ => {
                note_stale_signal_skipped();
            }
        }
    }
}

pub struct TerminalSession {
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    /// The shell process handle. `None` once it has been reaped — from that
    /// moment on no code path may signal or wait on it again.
    child: Mutex<Option<Box<dyn Child + Send + Sync>>>,
    /// Identity of the shell, captured at spawn. Every group/descendant signal
    /// is gated on it (TERM-C1).
    identity: Option<ProcessIdentity>,
    /// Per-session environment marker inherited by every descendant.
    marker: String,
}

impl TerminalSession {
    /// Spawns the system default shell in a new pty rooted at `dir`; the
    /// returned reader streams its output.
    fn spawn(dir: &Path, cols: u16, rows: u16) -> Result<(Self, Box<dyn Read + Send>), AppError> {
        let pair = native_pty_system()
            .openpty(pty_size(cols, rows))
            .map_err(|e| AppError::Other(format!("failed to open pty: {}", e)))?;
        let marker = Uuid::new_v4().to_string();
        let mut cmd = CommandBuilder::new_default_prog();
        cmd.cwd(dir);
        cmd.env(SESSION_MARKER_ENV, &marker);
        if std::env::var_os("TERM").is_none() {
            cmd.env("TERM", "xterm-256color");
        }
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| AppError::Other(format!("failed to spawn shell: {}", e)))?;
        drop(pair.slave);
        let identity = child.process_id().and_then(capture_identity);
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| AppError::Other(format!("failed to open pty reader: {}", e)))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| AppError::Other(format!("failed to open pty writer: {}", e)))?;
        if let Some(identity) = identity {
            track_session(identity);
        }
        let session = Self {
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            child: Mutex::new(Some(child)),
            identity,
            marker,
        };
        Ok((session, reader))
    }

    /// The shell pid, or `None` when identity could not be captured.
    fn pid(&self) -> Option<u32> {
        self.identity.map(|identity| identity.pid)
    }

    /// `true` once the child has been waited on. Nothing may be signalled after
    /// this point: the pid is no longer reserved for us.
    fn is_reaped(&self) -> bool {
        self.child
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none()
    }

    /// One non-blocking reap attempt. `true` means the child is gone (reaped
    /// now, or already reaped earlier).
    ///
    /// A `try_wait` error is *not* success: the child stays owned and the
    /// caller retries, so a transient failure can never leave a zombie behind
    /// (TERM-C2).
    fn reap_once(&self) -> bool {
        let mut guard = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(child) = guard.as_mut() else {
            return true;
        };
        match child.try_wait() {
            Ok(Some(_)) => {
                *guard = None;
                drop(guard);
                if let Some(identity) = self.identity {
                    untrack_session(&identity);
                }
                true
            }
            Ok(None) => false,
            Err(e) => {
                log::warn!("failed to reap terminal child: {}", e);
                false
            }
        }
    }

    /// Signals the shell itself.
    ///
    /// Safe without an identity check: it is only reachable while the `Child`
    /// handle is still owned and unreaped, and a pid cannot be recycled before
    /// its parent waits on it.
    fn signal_direct_child(&self, sig: i32) {
        let guard = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(child) = guard.as_ref() {
            if let Some(pid) = child.process_id() {
                if signals::kill_pid(pid, sig) == 0 {
                    note_signal_sent();
                }
            }
        }
    }

    /// SIGKILL through the portable-pty handle (same ownership argument as
    /// `signal_direct_child`).
    fn kill_direct_child(&self) {
        let mut guard = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(child) = guard.as_mut() {
            if let Err(e) = child.kill() {
                log::warn!("failed to kill terminal child: {}", e);
            }
        }
    }

    /// Signals the session's process group, every descendant, and every process
    /// still in the session this shell leads, each re-validated against the
    /// snapshot immediately before the signal is sent.
    ///
    /// The tree walk alone loses descendants re-parented to init (`nohup`,
    /// `ssh -f`, `brew services`), and `killpg` alone loses the job-control
    /// process groups an interactive shell creates for each background job —
    /// only the session scan reaches both (TERM-C3). `killpg` is still issued
    /// for the group itself, which is the one primitive that cannot be defeated
    /// by a fork between the snapshot and the signal.
    fn signal_group_and_descendants(&self, system: &System, sig: i32) {
        let Some(identity) = self.identity else {
            return;
        };
        if !group_is_ours(system, &identity, Some(&self.marker)) {
            note_stale_signal_skipped();
            log::warn!(
                "refusing to signal terminal process group {} — it no longer matches the shell we spawned",
                identity.pgid
            );
            return;
        }
        signal_session_targets(system, &identity, sig);
        if signals::kill_group(identity.pgid, sig) == 0 {
            note_signal_sent();
        }
    }
}

/// Terminates a batch of sessions: graceful SIGTERM, a bounded grace period,
/// forced SIGKILL against a *fresh* snapshot (so anything forked during the
/// grace is caught), then a bounded reap wait.
///
/// Returns the sessions that could not be reaped inside the budget. Ownership
/// of those is handed back to the caller, which parks them — dropping the last
/// `Child` owner is what used to leave permanent zombies (TERM-C2).
fn terminate_sessions(sessions: &[Arc<TerminalSession>]) -> Vec<Arc<TerminalSession>> {
    if sessions.is_empty() {
        return Vec::new();
    }
    // Phase 1 — graceful termination of the validated group and descendants.
    if let Some(system) = snapshot_system(true) {
        for session in sessions {
            session.signal_group_and_descendants(&system, signals::SIGTERM);
        }
    }
    for session in sessions {
        session.signal_direct_child(signals::SIGTERM);
    }
    // Phase 2 — bounded grace, reaping as we go.
    let deadline = Instant::now() + TERMINATE_GRACE;
    loop {
        if sessions.iter().all(|session| session.reap_once()) {
            return Vec::new();
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(TERMINATE_POLL);
    }
    // Phase 3 — forced kill against a fresh snapshot.
    let remaining: Vec<&Arc<TerminalSession>> = sessions
        .iter()
        .filter(|session| !session.is_reaped())
        .collect();
    if !remaining.is_empty() {
        if let Some(system) = snapshot_system(true) {
            for session in &remaining {
                session.signal_group_and_descendants(&system, signals::SIGKILL);
            }
        }
        for session in &remaining {
            session.kill_direct_child();
        }
    }
    // Phase 4 — bounded reap.
    let deadline = Instant::now() + REAP_BUDGET;
    loop {
        if sessions.iter().all(|session| session.reap_once()) {
            return Vec::new();
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(TERMINATE_POLL);
    }
    sessions
        .iter()
        .filter(|session| !session.is_reaped())
        .cloned()
        .collect()
}

/// Best-effort termination of every tracked session from a crash path.
///
/// Deliberately *not* installed as a signal handler: a handler cannot validate
/// process identity without allocating, and an unvalidated `killpg` is exactly
/// the recycled-pid hazard this module exists to remove. Documented limitation:
/// SIGKILL, SIGSEGV, `abort` and machine crashes cannot be covered in-process
/// at all, so a hard crash can still orphan a shell.
pub fn emergency_terminate_tracked() {
    let tracked: Vec<ProcessIdentity> = TRACKED_SESSIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if tracked.is_empty() {
        return;
    }
    let Some(system) = snapshot_system(true) else {
        return;
    };
    for identity in tracked {
        if group_is_ours(&system, &identity, None) {
            if signals::kill_group(identity.pgid, signals::SIGKILL) == 0 {
                note_signal_sent();
            }
        } else {
            note_stale_signal_skipped();
        }
    }
}

/// Installs the panic hook that stops tracked terminal process groups when the
/// app is about to die without reaching `RunEvent::Exit`. Chains the previous
/// hook so the normal panic output is preserved.
pub fn install_emergency_cleanup() {
    static INSTALLED: AtomicU64 = AtomicU64::new(0);
    if INSTALLED.swap(1, Ordering::SeqCst) != 0 {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        emergency_terminate_tracked();
        previous(info);
    }));
}

/// One tracked terminal. The pty is dropped when the shell exits but the
/// metadata stays as a tombstone until the session is explicitly closed,
/// so open tabs survive in every window.
struct TerminalEntry {
    /// TERM-2: an `Arc` so `write`/`resize` can clone the session out of the
    /// entry list and release the global lock *before* blocking on PTY I/O.
    session: Option<Arc<TerminalSession>>,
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
    /// Sessions whose pty is gone but whose child could not be reaped inside
    /// the bounded budget. Ownership is retained here so `close`, `kill_all`,
    /// the idle reaper and app exit can still wait on (and, if needed, kill)
    /// them. Dropping the last `Child` owner is what used to leave a permanent
    /// zombie (TERM-C2).
    pending: Mutex<Vec<(String, Arc<TerminalSession>)>>,
}

impl TerminalManager {
    fn entries(&self) -> MutexGuard<'_, Vec<TerminalEntry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn active_guard(&self) -> MutexGuard<'_, Option<String>> {
        self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn pending_guard(&self) -> MutexGuard<'_, Vec<(String, Arc<TerminalSession>)>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes every parked session for `id` out of the pending set.
    fn take_pending(&self, id: &str) -> Vec<Arc<TerminalSession>> {
        let mut pending = self.pending_guard();
        let mut taken = Vec::new();
        pending.retain(|(key, session)| {
            if key == id {
                taken.push(session.clone());
                false
            } else {
                true
            }
        });
        taken
    }

    /// Retains ownership of sessions we could not reap in time, keeping the id
    /// each session was collected under so a later `close(id)` can find it again.
    fn park_unreaped(
        &self,
        all: &[(String, Arc<TerminalSession>)],
        unreaped: Vec<Arc<TerminalSession>>,
    ) {
        if unreaped.is_empty() {
            return;
        }
        let mut pending = self.pending_guard();
        for session in unreaped {
            let key = all
                .iter()
                .find(|(_, known)| Arc::ptr_eq(known, &session))
                .map(|(id, _)| id.clone())
                .unwrap_or_else(|| "__orphaned__".to_string());
            pending.push((key, session));
        }
    }

    /// Retries every parked child once and forgets the ones that are gone.
    fn drain_pending(&self) {
        let mut pending = self.pending_guard();
        pending.retain(|(_, session)| !session.reap_once());
    }

    pub fn insert(
        &self,
        session: TerminalSession,
        meta: SessionMeta,
        last_activity: ActivityClock,
    ) {
        self.entries().push(TerminalEntry {
            session: Some(Arc::new(session)),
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
        // TERM-2: clone the Arc handle and activity clock out of the entry list,
        // then release the global lock before blocking on PTY I/O.
        let (session, activity) = {
            let entries = self.entries();
            let entry = Self::get(&entries, id)?;
            (Self::live_arc(entry)?, entry.last_activity.clone())
        };
        let mut writer = session
            .writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        writer.write_all(data.as_bytes()).map_err(AppError::Io)?;
        writer.flush().map_err(AppError::Io)?;
        drop(writer);
        activity.store(now_ms(), Ordering::Relaxed);
        Ok(())
    }

    pub fn resize(&self, id: &str, cols: u16, rows: u16) -> Result<(), AppError> {
        // TERM-2: same discipline as `write` — never hold the entries lock while
        // resizing the PTY.
        let (session, activity) = {
            let entries = self.entries();
            let entry = Self::get(&entries, id)?;
            (Self::live_arc(entry)?, entry.last_activity.clone())
        };
        let master = session
            .master
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        master
            .resize(pty_size(cols, rows))
            .map_err(|e| AppError::Other(format!("failed to resize terminal: {}", e)))?;
        drop(master);
        activity.store(now_ms(), Ordering::Relaxed);
        Ok(())
    }

    pub fn kill_all(&self) {
        // TERM-C4: collect every session under the locks, then release them
        // before doing any process-table work or waiting.
        let mut all: Vec<(String, Arc<TerminalSession>)> = {
            let mut entries = self.entries();
            let all: Vec<(String, Arc<TerminalSession>)> = entries
                .iter_mut()
                .filter_map(|entry| {
                    entry
                        .session
                        .take()
                        .map(|session| (entry.meta.id.clone(), session))
                })
                .collect();
            entries.clear();
            all
        };
        all.extend(self.pending_guard().drain(..));
        *self.active_guard() = None;
        let sessions: Vec<Arc<TerminalSession>> = all.iter().map(|(_, s)| s.clone()).collect();
        let unreaped = terminate_sessions(&sessions);
        self.park_unreaped(&all, unreaped);
    }

    /// Removes the session (live or exited) for good.
    pub fn close(&self, id: &str) -> Result<(), AppError> {
        let session = {
            let mut entries = self.entries();
            let index = entries
                .iter()
                .position(|e| e.meta.id == id)
                .ok_or_else(|| AppError::NotFound(format!("terminal session {}", id)))?;
            entries.remove(index).session
        };
        // A parked session for this id is the same tab caught mid-reap earlier;
        // terminate and drain it together with the live one.
        let mut all: Vec<(String, Arc<TerminalSession>)> = self
            .take_pending(id)
            .into_iter()
            .map(|session| (id.to_string(), session))
            .collect();
        if let Some(session) = session {
            all.push((id.to_string(), session));
        }
        let sessions: Vec<Arc<TerminalSession>> = all.iter().map(|(_, s)| s.clone()).collect();
        let unreaped = terminate_sessions(&sessions);
        self.park_unreaped(&all, unreaped);
        // Closing the tab that was in front leaves no selection behind; the
        // closing window immediately reports the sibling it falls back to.
        let mut active = self.active_guard();
        if active.as_deref() == Some(id) {
            *active = None;
        }
        Ok(())
    }

    /// Shell exited (pty EOF or a hard read error): the terminal is over, so
    /// stop whatever is still running in its process group and reap the child.
    /// The tab metadata stays as a tombstone.
    pub fn mark_exited(&self, id: &str) {
        let session = {
            let mut entries = self.entries();
            match entries.iter_mut().find(|e| e.meta.id == id) {
                Some(entry) => {
                    entry.meta.exited = true;
                    // Start the tombstone's idle clock now, so a finished tab
                    // lingers for a full timeout before the reaper closes it.
                    entry.last_activity.store(now_ms(), Ordering::Relaxed);
                    entry.session.take()
                }
                None => None,
            }
        };
        if let Some(session) = session {
            // TERM-C2: we keep ownership of the child until it has been waited
            // on. If the bounded budget expires the session is parked, so a
            // later close / kill_all / reaper tick can still finish the job.
            let all = vec![(id.to_string(), session)];
            let sessions: Vec<Arc<TerminalSession>> = all.iter().map(|(_, s)| s.clone()).collect();
            let unreaped = terminate_sessions(&sessions);
            self.park_unreaped(&all, unreaped);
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
        // TERM-C4: collect the candidates under the entry lock, then release it.
        // The process-table refresh and the termination below must never run
        // while the global lock is held.
        let candidates: Vec<(String, Arc<TerminalSession>)> = {
            let entries = self.entries();
            entries
                .iter()
                .filter(|entry| entry.meta.id != active)
                .filter(|entry| {
                    now.saturating_sub(entry.last_activity.load(Ordering::Relaxed)) >= timeout_ms
                })
                .filter_map(|entry| {
                    entry
                        .session
                        .clone()
                        .map(|session| (entry.meta.id.clone(), session))
                })
                .collect()
        };
        let mut reclaimed = 0usize;
        if !candidates.is_empty() {
            let system = snapshot_system(false);
            // Never stop a shell that is still running something (ssh, an
            // editor, a dev server…). "Quiet" only means reclaimable when the
            // shell is back at an idle prompt with no child processes. Without
            // an identity or a process table we fail safe and leave it alone.
            let idle: Vec<&(String, Arc<TerminalSession>)> = candidates
                .iter()
                .filter(|(_, session)| match (session.identity, system.as_ref()) {
                    (Some(identity), Some(system)) => {
                        !has_living_descendants_in(system, identity.pid)
                    }
                    _ => false,
                })
                .collect();
            if !idle.is_empty() {
                let all: Vec<(String, Arc<TerminalSession>)> =
                    idle.iter().map(|(id, s)| (id.clone(), s.clone())).collect();
                let sessions: Vec<Arc<TerminalSession>> =
                    all.iter().map(|(_, s)| s.clone()).collect();
                let unreaped = terminate_sessions(&sessions);
                self.park_unreaped(&all, unreaped);
                // Invalidate the reclaimed sessions immediately: a later pass
                // must never find a stale pid behind them (TERM-C1).
                let ids: Vec<&str> = all.iter().map(|(id, _)| id.as_str()).collect();
                let mut entries = self.entries();
                for entry in entries
                    .iter_mut()
                    .filter(|entry| ids.contains(&entry.meta.id.as_str()))
                {
                    entry.session = None;
                    entry.meta.exited = true;
                    entry.last_activity.store(now_ms(), Ordering::Relaxed);
                }
                drop(entries);
                reclaimed += ids.len();
            }
        }
        self.drain_pending();
        let mut entries = self.entries();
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
                pid: entry.session.as_ref().and_then(|session| session.pid()),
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

    fn live_arc(entry: &TerminalEntry) -> Result<Arc<TerminalSession>, AppError> {
        entry
            .session
            .as_ref()
            .cloned()
            .ok_or_else(|| AppError::NotFound(format!("terminal session {}", entry.meta.id)))
    }

    // ---- P0-5: per-session window ownership --------------------------------
    //
    // A session id is not a capability. The PTY may only be driven by the
    // window that owns the session; `owner` is that window's label, captured at
    // creation. Every PTY-mutating operation routes through `ensure_owner`, so
    // ownership is enforced on *every* write/resize/close, not merely at open.
    //
    // Both windows (the main panel and the global-hotkey popup) legitimately
    // host the terminal UI, so ownership can move between them — but only
    // explicitly: the current owner `release`s, and another window `claim`s
    // while the session is unowned. Neither side ever names a caller label; each
    // command derives the caller from the framework-injected window.

    fn require_owner(entries: &[TerminalEntry], caller: &str, id: &str) -> Result<(), AppError> {
        let entry = Self::get(entries, id)?;
        match entry.meta.owner.as_deref() {
            Some(owner) if owner == caller => Ok(()),
            Some(owner) => Err(AppError::Other(format!(
                "terminal session {} is owned by window '{}'; window '{}' may not drive it",
                id, owner, caller
            ))),
            None => Err(AppError::Other(format!(
                "terminal session {} is released; window '{}' must claim it before writing",
                id, caller
            ))),
        }
    }

    fn ensure_owner(&self, caller: &str, id: &str) -> Result<(), AppError> {
        let entries = self.entries();
        Self::require_owner(&entries, caller, id)
    }

    /// Owner-checked write. The raw `write` remains the primitive used by the
    /// tray quick-launch path and the tests; every IPC call goes through here.
    pub fn write_authorized(&self, caller: &str, id: &str, data: &str) -> Result<(), AppError> {
        assert_trusted_caller(caller)?;
        self.ensure_owner(caller, id)?;
        self.write(id, data)
    }

    pub fn resize_authorized(
        &self,
        caller: &str,
        id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<(), AppError> {
        assert_trusted_caller(caller)?;
        self.ensure_owner(caller, id)?;
        self.resize(id, cols, rows)
    }

    pub fn close_authorized(&self, caller: &str, id: &str) -> Result<(), AppError> {
        assert_trusted_caller(caller)?;
        self.ensure_owner(caller, id)?;
        self.close(id)
    }

    /// Releases session `id` if (and only if) `caller` currently owns it, setting
    /// the owner to unowned so another trusted window may claim it. Idempotent:
    /// releasing an already-unowned session is a no-op returning `false`.
    pub fn release(&self, caller: &str, id: &str) -> Result<bool, AppError> {
        assert_trusted_caller(caller)?;
        let mut entries = self.entries();
        let entry = entries
            .iter_mut()
            .find(|e| e.meta.id == id)
            .ok_or_else(|| AppError::NotFound(format!("terminal session {}", id)))?;
        match entry.meta.owner.as_deref() {
            Some(owner) if owner == caller => {
                entry.meta.owner = None;
                Ok(true)
            }
            Some(owner) => Err(AppError::Other(format!(
                "terminal session {} is owned by window '{}'; window '{}' may not release it",
                id, owner, caller
            ))),
            None => Ok(false),
        }
    }

    /// Claims session `id` for `caller` when it is unowned (or already owned by
    /// `caller`). A claim against a session another window still owns is
    /// refused — the owner must release first.
    pub fn claim(&self, caller: &str, id: &str) -> Result<bool, AppError> {
        assert_trusted_caller(caller)?;
        let mut entries = self.entries();
        let entry = entries
            .iter_mut()
            .find(|e| e.meta.id == id)
            .ok_or_else(|| AppError::NotFound(format!("terminal session {}", id)))?;
        match entry.meta.owner.as_deref() {
            Some(owner) if owner == caller => Ok(false),
            Some(owner) => Err(AppError::Other(format!(
                "terminal session {} is owned by window '{}'; window '{}' may not claim it",
                id, owner, caller
            ))),
            None => {
                entry.meta.owner = Some(caller.to_string());
                Ok(true)
            }
        }
    }

    /// Releases every session `caller` owns (a window going to the background).
    /// Returns how many changed. Sessions owned by another window are never
    /// touched.
    pub fn release_all(&self, caller: &str) -> Result<usize, AppError> {
        assert_trusted_caller(caller)?;
        let mut entries = self.entries();
        let mut changed = 0;
        for entry in entries.iter_mut() {
            if entry.meta.owner.as_deref() == Some(caller) {
                entry.meta.owner = None;
                changed += 1;
            }
        }
        Ok(changed)
    }

    /// Claims every currently-unowned session for `caller` (a window coming to
    /// the foreground). Returns how many changed. Sessions still owned by
    /// another window are skipped, never stolen.
    pub fn claim_all(&self, caller: &str) -> Result<usize, AppError> {
        assert_trusted_caller(caller)?;
        let mut entries = self.entries();
        let mut changed = 0;
        for entry in entries.iter_mut() {
            if entry.meta.owner.is_none() {
                entry.meta.owner = Some(caller.to_string());
                changed += 1;
            }
        }
        Ok(changed)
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

/// D3: resolves the directory a renderer-supplied `cwd` is allowed to open a
/// shell in.
///
/// The renderer may only start a shell inside a directory the backend already
/// recognises: an empty request means the user's home, anything else must
/// canonicalize (so `..` traversal and symlink escapes collapse) into a
/// registered project path or a directory beneath one. Everything else is
/// refused — without this, a renderer that can call `terminal_open` gets a
/// shell anywhere on disk.
fn authorize_cwd(requested: &str, allowed_roots: &[String]) -> Result<PathBuf, AppError> {
    if requested.trim().is_empty() {
        // D-4: an empty request used to fall through to `dirs::home_dir()` deep
        // in the spawn path with no authorization step at all. Authorize it
        // *explicitly* instead: the backend — not the renderer — chooses the
        // user's home, canonicalizes it and requires a real directory. Home is
        // granted on its own here and does NOT widen the project roots: the
        // renderer cannot influence which directory this branch resolves, so it
        // can never use it to reach any path it could not already spell out.
        let home = dirs::home_dir()
            .ok_or_else(|| AppError::Other("no home directory available".to_string()))?;
        let canonical = std::fs::canonicalize(&home).map_err(|e| {
            AppError::Other(format!(
                "terminal working directory (home) '{}' is not usable: {}",
                home.display(),
                e
            ))
        })?;
        if !canonical.is_dir() {
            return Err(AppError::Other(
                "terminal working directory (home) is not a directory".to_string(),
            ));
        }
        return Ok(canonical);
    }
    let canonical = std::fs::canonicalize(requested).map_err(|e| {
        AppError::Other(format!(
            "terminal working directory '{}' is not usable: {}",
            requested, e
        ))
    })?;
    if !canonical.is_dir() {
        return Err(AppError::Other(format!(
            "terminal working directory '{}' is not a directory",
            requested
        )));
    }
    for root in allowed_roots {
        let Ok(root) = std::fs::canonicalize(root) else {
            continue;
        };
        // `Path::starts_with` compares whole components, so `/a/bc` is not
        // treated as being inside `/a/b`.
        if canonical == root || canonical.starts_with(&root) {
            return Ok(canonical);
        }
    }
    Err(AppError::Other(format!(
        "terminal working directory '{}' is not inside a registered project",
        requested
    )))
}

/// D3: the `command` a renderer attaches to a terminal tab is a *label*, never
/// something the backend executes.
///
/// The backend never types it into the pty (`open_and_run`, the tray path, is
/// not reachable from the renderer); the frontend types it into its own already
/// authorized terminal, exactly as a user would. It is still bounded here so a
/// hostile renderer cannot stuff megabytes or control bytes into the tab list.
///
/// This is *not* a shell-command allowlist and must not be read as one: the
/// terminal's threat model is that whoever can write to an authorized pty can
/// run anything the user can. See the D3 notes in the module report.
fn sanitize_command_label(command: Option<&str>) -> Result<Option<String>, AppError> {
    let Some(command) = command else {
        return Ok(None);
    };
    // Checked before trimming: a trailing newline is exactly the byte a hostile
    // renderer would use to smuggle a second line into a label.
    if command.chars().any(char::is_control) {
        return Err(AppError::Other(
            "terminal command label must not contain control characters".to_string(),
        ));
    }
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_COMMAND_LABEL {
        return Err(AppError::Other(format!(
            "terminal command label is longer than {} characters",
            MAX_COMMAND_LABEL
        )));
    }
    Ok(Some(trimmed.to_string()))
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

/// Whether `pid` has at least one living descendant process, using a snapshot
/// the caller already holds.
fn has_living_descendants_in(system: &System, pid: u32) -> bool {
    let root = Pid::from_u32(pid);
    // Any descendant implies at least one direct child, so checking for a
    // child of `pid` is enough to know the shell is running a foreground job.
    system
        .processes()
        .values()
        .any(|process| process.parent() == Some(root))
}

/// Whether `pid` has at least one living descendant process.
///
/// A shell resting at its prompt has none, so it is safe to reclaim once it has
/// been quiet long enough. A shell that is running `ssh`, `vim`, a test runner
/// or a long-lived server has at least the foreground job (and everything it
/// spawned), so it is "busy" even if no bytes have crossed the pty recently —
/// tearing it down would kill the remote session or the running task. When we
/// cannot resolve the pid we report busy, to fail safe.
///
/// Production code reuses a snapshot it already holds (`reap_idle`), so this
/// convenience wrapper exists for the tests.
#[cfg(test)]
fn has_living_descendants(pid: u32) -> bool {
    let Some(system) = snapshot_system(false) else {
        // Can't enumerate processes → assume busy so we never kill blindly.
        return true;
    };
    has_living_descendants_in(&system, pid)
}

/// Collect every living descendant of `root` (children, grandchildren, …) as
/// `(pid, start_time)` pairs.
///
/// The start time travels with the pid so the caller can re-validate it
/// immediately before signalling: between the snapshot and the signal the pid
/// may have died and been recycled (TERM-C1).
fn descendants_of(system: &System, root: Pid) -> Vec<(Pid, u64)> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    let mut seen = HashSet::new();
    while let Some(current) = stack.pop() {
        for (pid, process) in system.processes() {
            if process.parent() == Some(current) && seen.insert(*pid) {
                out.push((*pid, process.start_time()));
                stack.push(*pid);
            }
        }
    }
    out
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
                // EOF: every descriptor to the pty slave is closed.
                Ok(0) => break,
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
                // TERM-C2: a signal interrupting the read is not the end of the
                // session. Retrying here is what keeps a live shell from being
                // torn down (and made unreapable) by a transient EINTR.
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(e) => {
                    log::warn!("terminal {} pty reader failed: {}", id, e);
                    break;
                }
            }
        }
        let state = app.state::<TerminalManager>();
        state.mark_exited(&id);
        broadcast_sessions(&app, &state);
    });
}

// The parameter list mirrors the tauri command surface one-to-one; folding it
// into a struct would only move the same fields somewhere less obvious.
#[allow(clippy::too_many_arguments)]
fn spawn_registered_session(
    app: &AppHandle,
    spawn_dir: &Path,
    cwd_label: &str,
    cols: u16,
    rows: u16,
    title: Option<String>,
    project_title: Option<String>,
    command: Option<String>,
    owner: Option<String>,
) -> Result<SessionMeta, AppError> {
    let (session, reader) = TerminalSession::spawn(spawn_dir, cols, rows)?;
    let state = app.state::<TerminalManager>();
    let id = Uuid::new_v4().to_string();
    let meta = SessionMeta {
        id: id.clone(),
        title: title.unwrap_or_else(default_shell_name),
        project_key: cwd_label.to_string(),
        project_title: project_title.unwrap_or_else(|| "Terminal".to_string()),
        cwd: cwd_label.to_string(),
        command,
        exited: false,
        owner,
    };
    let activity: ActivityClock = Arc::new(AtomicU64::new(now_ms()));
    state.insert(session, meta.clone(), activity.clone());
    spawn_reader_thread(app.clone(), id, reader, activity);
    broadcast_sessions(app, &state);
    Ok(meta)
}

/// Tray quick-launch: opens a session and types `command` into it, without
/// any window open. Every window picks the new tab up via `terminal-sessions`.
///
/// Backend-only: this is *not* reachable from the renderer, which is why it may
/// still type a command into the pty (the tray menu is the user's own click).
pub fn open_and_run(
    app: &AppHandle,
    cwd: &str,
    project_title: &str,
    title: &str,
    command: Option<&str>,
) -> Result<SessionMeta, AppError> {
    let meta = spawn_registered_session(
        app,
        &resolve_cwd(cwd),
        cwd,
        80,
        24,
        Some(title.to_string()),
        Some(project_title.to_string()),
        command.map(|c| c.to_string()),
        None,
    )?;
    if let Some(cmd) = command {
        let state = app.state::<TerminalManager>();
        state.write(&meta.id, &format!("{}\r", cmd))?;
    }
    Ok(meta)
}

/// Maps a panicked blocking task onto an `AppError` instead of poisoning the
/// command with a join error.
fn join_error(e: tauri::Error) -> AppError {
    AppError::Panic(format!("terminal task failed: {}", e))
}

/// D3: terminal IPC may only be driven from the two windows this app creates
/// itself. Any other webview — a future devtools window, a plugin webview, a
/// window whose label an attacker managed to influence — is refused before the
/// command does any work at all.
///
/// This is defence in depth, not a boundary on its own: both allowed windows
/// run the same renderer bundle, so a compromised renderer inside either of
/// them still reaches these commands. Scoping the *capability* to those two
/// windows is what keeps a foreign webview out, and that lives in
/// `capabilities/default.json`.
fn terminal_window_label_is_trusted(label: &str) -> bool {
    label == crate::hotkeys::MAIN_WINDOW_LABEL || label == crate::hotkeys::TERMINAL_WINDOW_LABEL
}

/// P0-5: refuses a caller label that is not one of the app's own windows.
///
/// Kept separate from the window-based helper so the manager-level ownership API
/// (and its tests) can exercise the exact same check without a live
/// `WebviewWindow`. The command layer always feeds it `window.label()`, never a
/// renderer argument.
fn assert_trusted_caller(caller: &str) -> Result<(), AppError> {
    if terminal_window_label_is_trusted(caller) {
        return Ok(());
    }
    Err(AppError::Other(format!(
        "terminal commands are not available to window '{}'",
        caller
    )))
}

fn assert_trusted_terminal_window(window: &tauri::WebviewWindow) -> Result<(), AppError> {
    assert_trusted_caller(window.label())
}

/// D3: opens a shell for the renderer.
///
/// Three things are enforced here, all of which used to be absent:
/// * the caller must be one of the app's own windows,
/// * the working directory is authorized against the registered projects before
///   a shell is spawned, and
/// * `command` is reduced to a bounded, control-character-free *label* — the
///   backend never executes it.
///
/// The remaining risk is inherent to a terminal: whoever can reach
/// `terminal_write` for an authorized session can run anything the user can in
/// that directory. A confirmation dialog cannot close that hole, because the
/// renderer keeps write access to the already-authorized pty afterwards. The
/// real boundary is the capability file — see the report for the exact
/// `capabilities/default.json` change needed to scope these commands to the
/// trusted terminal window.
#[tauri::command]
// The parameter list mirrors the invoke() payload plus the two injected
// handles; folding it into a struct would not make the surface any smaller.
#[allow(clippy::too_many_arguments)]
pub async fn terminal_open(
    window: tauri::WebviewWindow,
    app: AppHandle,
    cwd: String,
    cols: u16,
    rows: u16,
    title: Option<String>,
    project_title: Option<String>,
    command: Option<String>,
) -> Result<SessionMeta, AppError> {
    assert_trusted_terminal_window(&window)?;
    // P0-5: record ownership from the framework-injected window label, never
    // from a renderer argument. The newly created session is owned by whichever
    // window opened it.
    let owner = window.label().to_string();
    tauri::async_runtime::spawn_blocking(move || {
        let roots: Vec<String> = app
            .state::<crate::db::Database>()
            .get_all_projects()?
            .into_iter()
            .map(|project| project.path)
            .collect();
        let spawn_dir = authorize_cwd(&cwd, &roots)?;
        let label = sanitize_command_label(command.as_deref())?;
        spawn_registered_session(
            &app,
            &spawn_dir,
            &cwd,
            cols,
            rows,
            title,
            project_title,
            label,
            Some(owner),
        )
    })
    .await
    .map_err(join_error)?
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

/// TERM-C4: `write_all` on a pty blocks until the shell drains the buffer.
/// An `async` command body runs on a tokio worker, so a single stalled tab used
/// to pin one worker — and N stalled tabs froze the runtime, including
/// `terminal_open`, `terminal_list` and the idle reaper. The blocking work is
/// moved to the blocking pool; the per-session writer lock still serialises
/// writes to the same pty.
#[tauri::command]
pub async fn terminal_write(
    window: tauri::WebviewWindow,
    app: AppHandle,
    id: String,
    data: String,
) -> Result<(), AppError> {
    let caller = window.label().to_string();
    assert_trusted_caller(&caller)?;
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<TerminalManager>()
            .write_authorized(&caller, &id, &data)
    })
    .await
    .map_err(join_error)?
}

#[tauri::command]
pub async fn terminal_resize(
    window: tauri::WebviewWindow,
    app: AppHandle,
    id: String,
    cols: u16,
    rows: u16,
) -> Result<(), AppError> {
    let caller = window.label().to_string();
    assert_trusted_caller(&caller)?;
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<TerminalManager>()
            .resize_authorized(&caller, &id, cols, rows)
    })
    .await
    .map_err(join_error)?
}

/// Closing a tab terminates a process group and waits (bounded) for the child:
/// blocking work that must not run on a tokio worker (TERM-C4).
#[tauri::command]
pub async fn terminal_close(
    window: tauri::WebviewWindow,
    app: AppHandle,
    id: String,
) -> Result<(), AppError> {
    let caller = window.label().to_string();
    assert_trusted_caller(&caller)?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<TerminalManager>();
        state.close_authorized(&caller, &id)?;
        broadcast_sessions(&app, &state);
        Ok(())
    })
    .await
    .map_err(join_error)?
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

// ---- P0-5: explicit, owner-authorized ownership transfer --------------------
//
// The popup and the main panel share the same session list, so a session whose
// PTY was opened by one window must become drivable by the other when focus
// moves. Rather than let any trusted window write any session, the two windows
// trade ownership explicitly: the window going to the background releases the
// sessions it owns, and the window coming to the foreground claims the unowned
// ones. The caller label is always taken from the invoking window, never from a
// renderer argument, so a renderer cannot forge "I am the other window".
//
// A per-session transfer is authorized precisely because the *current owner*
// released it: `claim` refuses while another window's owner is still attached,
// and `release` refuses for anyone but the owner. The bulk forms are the same
// protocol applied to every session the caller owns / every unowned session.

/// Claims one unowned session for the calling window. Returns `true` if the
/// owner changed, `false` if this window already owned it.
#[tauri::command]
pub fn terminal_claim_session(
    window: tauri::WebviewWindow,
    app: AppHandle,
    state: State<'_, TerminalManager>,
    id: String,
) -> Result<bool, AppError> {
    let caller = window.label().to_string();
    if state.claim(&caller, &id)? {
        broadcast_sessions(&app, &state);
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Releases one session the calling window owns, making it unowned so the other
/// window may claim it. Returns `true` if the owner changed.
#[tauri::command]
pub fn terminal_release_session(
    window: tauri::WebviewWindow,
    app: AppHandle,
    state: State<'_, TerminalManager>,
    id: String,
) -> Result<bool, AppError> {
    let caller = window.label().to_string();
    if state.release(&caller, &id)? {
        broadcast_sessions(&app, &state);
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Claims every unowned session for the calling window (window gaining focus).
/// Sessions still owned by another window are left alone. Returns the count.
#[tauri::command]
pub fn terminal_claim_sessions(
    window: tauri::WebviewWindow,
    app: AppHandle,
    state: State<'_, TerminalManager>,
) -> Result<usize, AppError> {
    let caller = window.label().to_string();
    let changed = state.claim_all(&caller)?;
    if changed > 0 {
        broadcast_sessions(&app, &state);
    }
    Ok(changed)
}

/// Releases every session the calling window owns (window losing focus /
/// hiding). Returns the count.
#[tauri::command]
pub fn terminal_release_sessions(
    window: tauri::WebviewWindow,
    app: AppHandle,
    state: State<'_, TerminalManager>,
) -> Result<usize, AppError> {
    let caller = window.label().to_string();
    let changed = state.release_all(&caller)?;
    if changed > 0 {
        broadcast_sessions(&app, &state);
    }
    Ok(changed)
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
            owner: None,
        }
    }

    /// Session metadata with an explicit ownership label (P0-5).
    fn owned_meta(id: &str, owner: Option<&str>) -> SessionMeta {
        let mut m = meta(id);
        m.owner = owner.map(|o| o.to_string());
        m
    }

    fn fresh_clock() -> ActivityClock {
        Arc::new(AtomicU64::new(now_ms()))
    }

    /// A real pty session rooted at the user's home directory.
    ///
    /// Deliberately panics instead of skipping when the pty cannot be opened: a
    /// test that silently returns reports "ok" while proving nothing about the
    /// cleanup paths it exists to cover.
    fn spawn_session() -> (TerminalSession, Box<dyn Read + Send>) {
        TerminalSession::spawn(&resolve_cwd(""), 80, 24)
            .expect("a pty is required to exercise the terminal cleanup paths")
    }

    /// The `Arc` a manager entry holds for `id`, so a test can observe the
    /// session after the manager has taken it out of the entry list.
    #[cfg(unix)]
    fn session_arc(manager: &TerminalManager, id: &str) -> Arc<TerminalSession> {
        manager
            .entries()
            .iter()
            .find(|entry| entry.meta.id == id)
            .and_then(|entry| entry.session.clone())
            .expect("session should still be attached to the entry")
    }

    /// `true` while `pid` is still present in the process table (a zombie counts
    /// as present, which is exactly what the reaping tests must catch).
    #[cfg(unix)]
    fn process_present(pid: u32) -> bool {
        snapshot_system(false)
            .map(|system| system.process(Pid::from_u32(pid)).is_some())
            .unwrap_or(false)
    }

    #[cfg(unix)]
    fn wait_until(what: &str, budget: Duration, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + budget;
        while Instant::now() < deadline {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(done(), "timed out waiting for {what}");
    }

    /// Drains a pty reader on a background thread until EOF.
    ///
    /// Without this the shell blocks writing its start-up output into a full pty
    /// buffer and never gets round to reading the command a test types.
    #[cfg(unix)]
    fn drain_reader(reader: Box<dyn Read + Send>) -> std::sync::mpsc::Receiver<()> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = reader;
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    // macOS reports EIO on the master once every slave
                    // descriptor is gone; that is EOF, not a read failure.
                    Err(_) => break,
                }
            }
            let _ = tx.send(());
        });
        rx
    }

    /// Types `line` into `id` until `done` reports the command took effect.
    ///
    /// A shell discards input typed before its own start-up has finished, so a
    /// single write right after spawn can be silently dropped.
    #[cfg(unix)]
    fn type_until(
        manager: &TerminalManager,
        id: &str,
        line: &str,
        what: &str,
        budget: Duration,
        mut done: impl FnMut() -> bool,
    ) {
        let deadline = Instant::now() + budget;
        let mut next_write = Instant::now();
        while Instant::now() < deadline {
            if done() {
                return;
            }
            if Instant::now() >= next_write {
                let _ = manager.write(id, line);
                next_write = Instant::now() + Duration::from_millis(250);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(done(), "timed out waiting for {what}");
    }

    /// A detached `sleep` that no terminal session owns, used as the victim a
    /// stale pid record must never be allowed to signal.
    ///
    /// It leads its *own* process group (`setsid`) so that a stale `killpg`
    /// really would reach it — otherwise the test would pass for the wrong
    /// reason, because `killpg` on a group that does not exist just fails.
    #[cfg(unix)]
    fn spawn_decoy() -> std::process::Child {
        use std::os::unix::process::CommandExt;
        let mut command = std::process::Command::new("sleep");
        command
            .arg("120")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // SAFETY: `setsid` touches no memory and cannot fail in a way that
        // leaves the child in a broken state; ignoring the result is fine.
        unsafe {
            command.pre_exec(|| {
                signals::new_session();
                Ok(())
            });
        }
        command.spawn().expect("spawn decoy sleep")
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
        let (session, _reader) = spawn_session();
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
        let (a, _reader_a) = spawn_session();
        let (b, _reader_b) = spawn_session();
        manager.insert(a, meta("a"), fresh_clock());
        manager.insert(b, meta("b"), fresh_clock());
        manager.kill_all();
        assert!(manager.list().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn kill_all_terminates_and_reaps_the_shell_process() {
        // TERM-1/TERM-3: the shell process must actually die (and be reaped) on
        // kill_all, not linger as a zombie. This used to return early and report
        // success when the pty could not be opened; it now fails loudly instead,
        // because a skipped cleanup test verifies nothing.
        let manager = TerminalManager::default();
        let (session, _reader) = spawn_session();
        let pid = session.pid().expect("spawned shell should have a pid");
        manager.insert(session, meta("s"), fresh_clock());
        manager.kill_all();

        wait_until("the shell to disappear", Duration::from_secs(4), || {
            !process_present(pid)
        });
    }

    #[test]
    fn list_preserves_insertion_order() {
        let manager = TerminalManager::default();
        let (a, _reader_a) = spawn_session();
        let (b, _reader_b) = spawn_session();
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

    /// Like `manager_with` but seeds each entry with an explicit owner label.
    fn manager_with_owned(entries_spec: &[(&str, Option<&str>)]) -> TerminalManager {
        let manager = TerminalManager::default();
        {
            let mut entries = manager.entries();
            for (id, owner) in entries_spec {
                entries.push(TerminalEntry {
                    session: None,
                    meta: owned_meta(id, *owner),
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
        let (session, _reader) = spawn_session();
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

    // ---- signal ledger (thread-local, so parallel tests cannot interfere) ----

    #[cfg(unix)]
    fn signals_sent() -> u64 {
        SIGNALS_SENT.with(std::cell::Cell::get)
    }

    #[cfg(unix)]
    fn stale_signals_skipped() -> u64 {
        STALE_SIGNALS_SKIPPED.with(std::cell::Cell::get)
    }

    // ---- TERM-C1: a stale pid must never be signalled -----------------------

    #[cfg(unix)]
    #[test]
    fn idle_cleanup_cannot_kill_an_unrelated_process_after_pid_reuse() {
        // Acceptance #9. The session record still carries the pid of a shell that
        // is gone and the OS has handed that number to an unrelated process.
        // Every cleanup path — repeated idle reaping, close, kill_all — must
        // refuse to touch it.
        let mut decoy = spawn_decoy();
        let decoy_pid = decoy.id();
        let decoy_start = snapshot_system(false)
            .and_then(|system| {
                system
                    .process(Pid::from_u32(decoy_pid))
                    .map(|process| process.start_time())
            })
            .expect("the decoy must be visible in the process table");

        let manager = TerminalManager::default();
        let (mut session, _reader) = spawn_session();
        let real_pid = session.pid().expect("spawned shell should have a pid");
        // Point the record at the decoy's pid with a start time that cannot
        // match it: that is exactly what a recycled pid looks like.
        session.identity = Some(ProcessIdentity {
            pid: decoy_pid,
            start_time: decoy_start.wrapping_sub(60),
            pgid: decoy_pid as i32,
        });
        manager.insert(session, meta("stale"), fresh_clock());
        let (active, _active_reader) = spawn_session();
        manager.insert(active, meta("active"), fresh_clock());
        manager.set_active("active").unwrap();
        settle_clock(&manager, "stale", 3600);

        let skipped_before = stale_signals_skipped();
        for _ in 0..3 {
            manager.reap_idle(Duration::from_secs(60));
        }
        manager.close("stale").expect("close the reclaimed tab");
        manager.kill_all();

        assert!(
            process_present(decoy_pid),
            "an unrelated process was signalled through a recycled pid"
        );
        assert!(
            stale_signals_skipped() > skipped_before,
            "the identity guard never refused the stale pid"
        );
        assert!(
            !process_present(real_pid),
            "the shell this session really owns was not cleaned up"
        );

        let _ = decoy.kill();
        let _ = decoy.wait();
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_never_signals_a_session_whose_child_was_already_reaped() {
        // TERM-C1/C2: once the child has been waited on, its pid is no longer
        // reserved for us and nothing may signal it again. The old code kept
        // `session: Some(..)` with a stale pid and re-ran an unvalidated tree
        // kill on every later pass.
        let (session, _reader) = spawn_session();
        let session = Arc::new(session);
        let pid = session.pid().expect("spawned shell should have a pid");
        session.kill_direct_child();
        wait_until("the shell to be reaped", Duration::from_secs(4), || {
            session.reap_once()
        });
        assert!(session.is_reaped(), "the child must have been waited on");
        assert!(!process_present(pid), "the killed shell must be gone");

        let sent_before = signals_sent();
        for _ in 0..5 {
            assert!(
                terminate_sessions(std::slice::from_ref(&session)).is_empty(),
                "a reaped session must never come back as unreaped"
            );
        }
        assert_eq!(
            signals_sent(),
            sent_before,
            "a reaped session must never be signalled again"
        );
    }

    // ---- TERM-C2: natural exit must be reaped, not left as a zombie ---------

    #[cfg(unix)]
    #[test]
    fn natural_exit_is_reaped_instead_of_leaving_a_zombie() {
        // Acceptance #10. The shell exits on its own, the pty reader sees EOF and
        // reports it, and the child must be waited on. The old code dropped its
        // `Child` handle after a bounded retry loop, after which nothing could
        // ever wait on it again: a permanent zombie.
        let manager = Arc::new(TerminalManager::default());
        let (session, reader) = spawn_session();
        let pid = session.pid().expect("spawned shell should have a pid");
        manager.insert(session, meta("natural"), fresh_clock());
        let session = session_arc(&manager, "natural");

        // Stand in for the production reader thread (tests have no AppHandle).
        let eof = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader_thread = {
            let manager = manager.clone();
            let eof = eof.clone();
            std::thread::spawn(move || {
                let mut reader = reader;
                let mut buf = [0u8; 4096];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(_) => continue,
                        Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                        // macOS reports EIO on the master once every slave
                        // descriptor is gone; that is EOF, not a read failure.
                        Err(_) => break,
                    }
                }
                manager.mark_exited("natural");
                eof.store(true, Ordering::SeqCst);
            })
        };

        type_until(
            &manager,
            "natural",
            "exit\r",
            "the pty to reach EOF",
            Duration::from_secs(30),
            || eof.load(Ordering::SeqCst),
        );
        reader_thread
            .join()
            .expect("the pty reader must reach EOF and mark the session exited");

        wait_until("the child to be reaped", Duration::from_secs(6), || {
            session.is_reaped()
        });
        assert!(
            session.is_reaped(),
            "the child must have been waited on, not left as a zombie"
        );
        assert!(!process_present(pid), "the exited shell must be gone");
        assert!(manager.list()[0].exited);
    }

    #[cfg(unix)]
    #[test]
    fn a_child_that_closed_its_pty_descriptors_is_still_reaped() {
        // Acceptance #10, the audit's own repro: `exec sleep 300 </dev/null
        // >/dev/null 2>&1` drops the pty descriptors while staying alive, so the
        // session ends with the child still running. Ownership of that child must
        // survive the end of the session, otherwise nothing can ever wait on it
        // again and it sits in the process table as a zombie forever.
        let manager = TerminalManager::default();
        let (session, reader) = spawn_session();
        let pid = session.pid().expect("spawned shell should have a pid");
        manager.insert(session, meta("detached"), fresh_clock());
        let session = session_arc(&manager, "detached");
        let _eof = drain_reader(reader);

        type_until(
            &manager,
            "detached",
            "exec sleep 300 </dev/null >/dev/null 2>&1\r",
            "the shell to be replaced by sleep",
            Duration::from_secs(30),
            || {
                snapshot_system(false)
                    .and_then(|system| {
                        system
                            .process(Pid::from_u32(pid))
                            .map(|process| process.name().to_string_lossy().contains("sleep"))
                    })
                    .unwrap_or(false)
            },
        );

        // Exactly what the reader thread does when it reaches EOF.
        manager.mark_exited("detached");

        wait_until(
            "the surviving child to be reaped",
            Duration::from_secs(3),
            || session.is_reaped(),
        );
        assert!(
            session.is_reaped(),
            "the surviving child must be waited on, not abandoned as a zombie"
        );
        assert!(!process_present(pid), "the exec'd sleep must be gone");
        assert!(manager.list()[0].exited);
    }

    // ---- TERM-C3: descendants, including reparented survivors ---------------

    #[cfg(unix)]
    #[test]
    fn descendants_including_a_reparented_survivor_are_terminated() {
        // Acceptance #11. Real descendants, not just the direct shell: a
        // job-control background job (its own process group) and a `nohup`
        // survivor that drops the pty. Neither is reachable by `killpg` on the
        // shell's group alone, and a reparented one is not reachable by a
        // parent/child walk at all — only the session scan finds both.
        let manager = TerminalManager::default();
        let (session, reader) = spawn_session();
        let identity = session.identity.expect("a spawned shell has an identity");
        manager.insert(session, meta("tree"), fresh_clock());
        let _eof = drain_reader(reader);

        // Only count real `sleep` survivors: a shell forks transient subshells
        // while it runs a job, and those would make a raw member count flaky.
        let sleep_members = || -> Vec<u32> {
            let Some(system) = snapshot_system(false) else {
                return Vec::new();
            };
            session_members_of(&system, &identity)
                .into_iter()
                .filter(|(pid, _)| {
                    system
                        .process(*pid)
                        .map(|process| process.name().to_string_lossy().contains("sleep"))
                        .unwrap_or(false)
                })
                .map(|(pid, _)| pid.as_u32())
                .collect()
        };
        let reparented = |pid: u32| {
            snapshot_system(false)
                .and_then(|system| {
                    system
                        .process(Pid::from_u32(pid))
                        .map(|process| process.parent() != Some(identity.leader_pid()))
                })
                .unwrap_or(false)
        };
        type_until(
            &manager,
            "tree",
            "sleep 300 &\r",
            "the first background job to start",
            Duration::from_secs(30),
            || !sleep_members().is_empty(),
        );
        // A subshell that exits immediately leaves its child re-parented to
        // launchd while the shell is still alive, and `nohup` drops the pty
        // descriptors: no parent/child walk can see it, only the session scan.
        type_until(
            &manager,
            "tree",
            "(nohup sleep 300 </dev/null >/dev/null 2>&1 &)\r",
            "a re-parented orphan to appear",
            Duration::from_secs(30),
            || sleep_members().iter().any(|pid| reparented(*pid)),
        );
        let survivors = sleep_members();
        assert!(
            survivors.len() >= 2,
            "expected real descendants in the session, got {survivors:?}"
        );
        assert!(
            survivors.iter().any(|pid| reparented(*pid)),
            "the test must include a descendant the shell no longer parents"
        );

        manager.close("tree").expect("close the tab");

        for pid in &survivors {
            wait_until("a descendant to disappear", Duration::from_secs(6), || {
                !process_present(*pid)
            });
        }
        assert!(
            !process_present(identity.pid),
            "the shell itself must be gone too"
        );
    }

    #[cfg(unix)]
    #[test]
    fn close_terminates_and_reaps_the_shell() {
        let manager = TerminalManager::default();
        let (session, _reader) = spawn_session();
        let pid = session.pid().expect("spawned shell should have a pid");
        manager.insert(session, meta("c"), fresh_clock());
        let session = session_arc(&manager, "c");

        manager.close("c").expect("close the tab");

        assert!(session.is_reaped(), "close must reap the child");
        assert!(!process_present(pid), "the shell must be gone after close");
        assert!(manager.list().is_empty());
    }

    // ---- TERM-C1/C4: the idle reaper ----------------------------------------

    #[cfg(unix)]
    #[test]
    fn reap_idle_reclaims_a_quiet_shell_and_invalidates_its_session() {
        let manager = TerminalManager::default();
        let (idle, idle_reader) = spawn_session();
        let (active, active_reader) = spawn_session();
        // Production always runs `spawn_reader_thread`, so the pty master is
        // drained for the whole life of the session. Without a drain, a shell
        // killed while its output sits unread in the tty buffer stalls in the
        // kernel's exit path (`ps` stat `E`, `getpgid` ESRCH, `waitpid` 0) and
        // can never be reaped — which is a property of the harness, not of the
        // cleanup code. Draining here is what makes this test exercise the shape
        // the app actually runs.
        let _idle_eof = drain_reader(idle_reader);
        let _active_eof = drain_reader(active_reader);
        let idle_pid = idle.pid().expect("spawned shell should have a pid");
        manager.insert(idle, meta("idle"), fresh_clock());
        manager.insert(active, meta("active"), fresh_clock());
        manager.set_active("active").unwrap();
        settle_clock(&manager, "idle", 3600);
        let session = session_arc(&manager, "idle");
        assert!(
            session.identity.is_some(),
            "a spawned shell must have a recorded identity or it can never be reclaimed"
        );
        // The reaper only reclaims a shell resting at its prompt; a shell still
        // running its start-up is busy and must be left alone. Poll until it is
        // genuinely quiet — a transient gap between two start-up children must
        // not turn this into a coin flip — and then require the reaper to act.
        let mut reclaimed = 0usize;
        wait_until(
            "the idle shell to be reclaimed",
            Duration::from_secs(30),
            || {
                if has_living_descendants(idle_pid) {
                    return false;
                }
                reclaimed = manager.reap_idle(Duration::from_secs(60));
                reclaimed == 1
            },
        );

        assert_eq!(reclaimed, 1, "a quiet shell must be reclaimed exactly once");

        if !session.is_reaped() {
            // Diagnose rather than guess: an unreaped child after the budget is
            // either a real leak or the macOS "undrained pty" exit stall, and
            // those need opposite responses.
            let probe = session
                .child
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_mut()
                .map(|child| format!("{:?}", child.try_wait()));
            eprintln!(
                "DIAG idle_pid={} kill0={} pending={} try_wait={:?} group_of={}",
                idle_pid,
                signals::kill_pid(idle_pid, 0),
                manager.pending_guard().len(),
                probe,
                signals::group_of(idle_pid),
            );
        }
        assert!(session.is_reaped(), "the reclaimed shell must be reaped");
        assert!(!process_present(idle_pid));
        let list = manager.list();
        assert_eq!(list.len(), 2);
        assert!(list[0].exited, "a reclaimed tab must be marked exited");
        // The entry must no longer hold a session, so no later pass can act on
        // that pid again.
        assert!(manager.write("idle", "ls\r").is_err());
        assert_eq!(manager.usage_snapshot()[0].pid, None);
        manager.kill_all();
    }

    #[cfg(unix)]
    #[test]
    fn a_termination_in_flight_does_not_block_the_tab_list() {
        // TERM-C4: close() must not hold the global entry lock while it refreshes
        // the process table and waits for the child. A shell that ignores SIGTERM
        // guarantees the bounded grace period is actually in flight while we
        // measure.
        let manager = Arc::new(TerminalManager::default());
        let (session, _reader) = spawn_session();
        manager.insert(session, meta("slow"), fresh_clock());
        manager
            .write("slow", "trap '' TERM\r")
            .expect("arm the SIGTERM trap");

        let closing = {
            let manager = manager.clone();
            std::thread::spawn(move || manager.close("slow"))
        };
        std::thread::sleep(Duration::from_millis(60));
        let started = Instant::now();
        let listed = manager.list();
        let elapsed = started.elapsed();
        assert!(listed.len() <= 1);
        assert!(
            elapsed < Duration::from_millis(300),
            "listing tabs blocked for {elapsed:?} behind an in-flight termination"
        );
        closing
            .join()
            .expect("closer must not panic")
            .expect("close must succeed");
    }

    #[cfg(unix)]
    #[test]
    fn writes_racing_a_close_neither_deadlock_nor_leak_the_shell() {
        let manager = Arc::new(TerminalManager::default());
        let (session, reader) = spawn_session();
        manager.insert(session, meta("race"), fresh_clock());
        // Without a reader the pty output buffer fills, the shell blocks, and a
        // writer blocks forever on a full input buffer — a test artefact, not a
        // property of the code under test.
        let _eof = drain_reader(reader);
        let pid = session_arc(&manager, "race")
            .pid()
            .expect("spawned shell should have a pid");

        let writers: Vec<_> = (0..4)
            .map(|_| {
                let manager = manager.clone();
                std::thread::spawn(move || {
                    for _ in 0..200 {
                        // Either the write lands or the session is already gone;
                        // both are fine. A deadlock or a panic is not.
                        let _ = manager.write("race", "echo x\r");
                    }
                })
            })
            .collect();
        let closer = {
            let manager = manager.clone();
            std::thread::spawn(move || manager.close("race"))
        };
        for writer in writers {
            writer.join().expect("a writer thread must not panic");
        }
        closer
            .join()
            .expect("the closer must not panic")
            .expect("close must succeed");

        assert!(manager.list().is_empty());
        wait_until("the shell to disappear", Duration::from_secs(6), || {
            !process_present(pid)
        });
    }

    // ---- D3: the renderer may only open a shell where it is authorized ------

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("git-switcher-{}-{}", tag, Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create the test directory");
        dir
    }

    #[test]
    fn authorize_cwd_accepts_a_registered_project_and_its_subdirectories() {
        let root = temp_dir("root");
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        let roots = vec![root.to_string_lossy().to_string()];
        let canonical_root = std::fs::canonicalize(&root).unwrap();

        assert_eq!(
            authorize_cwd(&root.to_string_lossy(), &roots).unwrap(),
            canonical_root
        );
        assert_eq!(
            authorize_cwd(&nested.to_string_lossy(), &roots).unwrap(),
            canonical_root.join("nested")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn authorize_cwd_falls_back_to_home_for_an_empty_request() {
        // D-4: an empty request is *explicitly* authorized to the user's home
        // (canonicalized) rather than silently resolved deep in the spawn path.
        let home = std::fs::canonicalize(dirs::home_dir().expect("a home directory"))
            .expect("home should canonicalize");
        assert_eq!(authorize_cwd("", &[]).unwrap(), home);
        assert_eq!(authorize_cwd("   ", &[]).unwrap(), home);
    }

    #[test]
    fn authorize_cwd_rejects_everything_outside_the_registered_projects() {
        let root = temp_dir("root");
        let outside = temp_dir("outside");
        let file = root.join("file.txt");
        std::fs::write(&file, b"x").unwrap();
        let roots = vec![root.to_string_lossy().to_string()];

        // A plain path outside every registered project.
        assert!(authorize_cwd(&outside.to_string_lossy(), &roots).is_err());
        // Traversal that looks like it stays inside the project.
        let traversal = root.join("..").join(outside.file_name().unwrap());
        assert!(authorize_cwd(&traversal.to_string_lossy(), &roots).is_err());
        // A file is not a working directory.
        assert!(authorize_cwd(&file.to_string_lossy(), &roots).is_err());
        // A path that does not exist at all.
        assert!(authorize_cwd("/definitely/not/here", &roots).is_err());
        // No registered projects at all means nothing is authorized.
        assert!(authorize_cwd(&root.to_string_lossy(), &[]).is_err());

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[cfg(unix)]
    #[test]
    fn authorize_cwd_rejects_a_symlink_that_escapes_the_project() {
        use std::os::unix::fs::symlink;
        let root = temp_dir("root");
        let outside = temp_dir("outside");
        symlink(&outside, root.join("escape")).unwrap();
        let roots = vec![root.to_string_lossy().to_string()];

        assert!(
            authorize_cwd(&root.join("escape").to_string_lossy(), &roots).is_err(),
            "a symlink inside the project must not authorize a directory outside it"
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn sanitize_command_label_bounds_the_label_it_never_executes() {
        assert_eq!(sanitize_command_label(None).unwrap(), None);
        assert_eq!(sanitize_command_label(Some("   ")).unwrap(), None);
        assert_eq!(
            sanitize_command_label(Some("  pnpm run dev ")).unwrap(),
            Some("pnpm run dev".to_string())
        );
        assert!(sanitize_command_label(Some(&"x".repeat(MAX_COMMAND_LABEL + 1))).is_err());
        assert!(sanitize_command_label(Some("rm -rf /\n")).is_err());
        assert!(sanitize_command_label(Some("a\u{0}b")).is_err());
    }

    #[test]
    fn terminal_ipc_is_refused_for_every_window_the_app_did_not_create() {
        // D3: the guard is deliberately an exact label match — a prefix or
        // case-insensitive comparison would let "terminal2" or "main-evil"
        // through.
        assert!(terminal_window_label_is_trusted(
            crate::hotkeys::MAIN_WINDOW_LABEL
        ));
        assert!(terminal_window_label_is_trusted(
            crate::hotkeys::TERMINAL_WINDOW_LABEL
        ));
        for label in [
            "",
            "devtools",
            "terminal2",
            "Terminal",
            "main ",
            "main-evil",
            "../main",
        ] {
            assert!(
                !terminal_window_label_is_trusted(label),
                "window label {:?} must not reach terminal IPC",
                label
            );
        }
    }

    // ---- P0-5: per-session window ownership --------------------------------

    #[cfg(unix)]
    #[test]
    fn owner_window_can_write_but_another_trusted_window_cannot() {
        let manager = TerminalManager::default();
        let (session, reader) = spawn_session();
        let _rx = drain_reader(reader);
        manager.insert(session, owned_meta("s", Some("main")), fresh_clock());

        // The owner drives the PTY.
        assert!(manager.write_authorized("main", "s", "").is_ok());
        assert!(manager.resize_authorized("main", "s", 100, 30).is_ok());

        // A different, otherwise-trusted window is refused on every PTY
        // mutation, with a distinct ownership error rather than a generic one.
        for result in [
            manager.write_authorized("terminal", "s", "echo pwned\n"),
            manager.resize_authorized("terminal", "s", 120, 40),
            manager.close_authorized("terminal", "s"),
        ] {
            match result {
                Err(AppError::Other(msg)) => {
                    assert!(msg.contains("owned by window"), "unexpected: {msg}")
                }
                other => panic!("expected an ownership error, got {other:?}"),
            }
        }
        // None of the denied calls touched the session.
        assert_eq!(manager.list().len(), 1);

        // The owner may still close it.
        assert!(manager.close_authorized("main", "s").is_ok());
        assert!(manager.list().is_empty());
    }

    #[test]
    fn forged_session_id_and_untrusted_caller_are_rejected() {
        let manager = manager_with_owned(&[("s", Some("main"))]);

        // A made-up session id is "not found", never silently allowed.
        for result in [
            manager.write_authorized("main", "ghost", "x"),
            manager.resize_authorized("main", "ghost", 80, 24),
            manager.close_authorized("main", "ghost"),
        ] {
            assert!(
                matches!(result, Err(AppError::NotFound(_))),
                "a forged session id must be not-found, got {result:?}"
            );
        }
        assert!(matches!(
            manager.claim("main", "ghost"),
            Err(AppError::NotFound(_))
        ));
        assert!(matches!(
            manager.release("main", "ghost"),
            Err(AppError::NotFound(_))
        ));

        // A forged/untrusted caller label is refused before any session is
        // touched, even for an otherwise-valid id.
        for bad in [
            "",
            "devtools",
            "terminal2",
            "Terminal",
            "main ",
            "main-evil",
            "../main",
        ] {
            assert!(
                manager.write_authorized(bad, "s", "x").is_err(),
                "caller {bad:?} must be refused"
            );
            assert!(
                manager.claim(bad, "s").is_err(),
                "caller {bad:?} must be refused"
            );
            assert!(
                manager.release(bad, "s").is_err(),
                "caller {bad:?} must be refused"
            );
            assert!(manager.release_all(bad).is_err());
            assert!(manager.claim_all(bad).is_err());
        }
    }

    #[test]
    fn claim_is_denied_until_the_owner_releases() {
        let manager = manager_with_owned(&[("s", Some("main"))]);

        // Another window cannot steal an attached session, nor release it.
        assert!(manager.claim("terminal", "s").is_err());
        assert!(manager.release("terminal", "s").is_err());

        // Only the owner may release, which sets the session unowned.
        assert!(manager.release("main", "s").unwrap());

        // Now the other window may claim it; claiming again is a no-op.
        assert!(manager.claim("terminal", "s").unwrap());
        assert!(!manager.claim("terminal", "s").unwrap());

        // The previous owner can no longer claim while the new owner holds it.
        assert!(manager.claim("main", "s").is_err());

        // Bulk release by the non-owner is a no-op; the owner's release frees
        // the session for the other window to claim back.
        assert_eq!(manager.release_all("main").unwrap(), 0);
        assert_eq!(manager.release_all("terminal").unwrap(), 1);
        assert_eq!(manager.claim_all("main").unwrap(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn ownership_transfers_between_windows_and_keeps_the_pty_usable() {
        let manager = TerminalManager::default();
        let (session, reader) = spawn_session();
        let _rx = drain_reader(reader);
        manager.insert(session, owned_meta("s", Some("main")), fresh_clock());
        assert!(manager.write_authorized("main", "s", "").is_ok());

        // Simulate the popup being summoned: the main panel releases, the popup
        // claims, and it can now drive the same PTY while main is refused.
        assert!(manager.release("main", "s").unwrap());
        assert!(manager.claim("terminal", "s").unwrap());
        assert!(manager.write_authorized("terminal", "s", "").is_ok());
        assert!(manager.resize_authorized("terminal", "s", 90, 30).is_ok());
        assert!(manager.write_authorized("main", "s", "").is_err());
        assert!(manager.close_authorized("terminal", "s").is_ok());
    }
}
