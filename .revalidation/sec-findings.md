# Security Revalidation — P0 Findings

**Repository:** `/Users/spire/git-switcher`  **Branch:** `main`  **HEAD:** `a1c1ebb`  **Tree:** clean
**Mode:** read-only source review; no production code or real secrets touched.
**Date:** 2026-12-05

## Verdicts at a glance

| Id | Finding | Classification | Anchor |
|----|---------|----------------|--------|
| SEC-1 | Plaintext Git credentials in SQLite | **CONFIRMED** | `src-tauri/src/db/schema.rs:307-323`, `src-tauri/src/models/settings.rs:544-556` |
| SEC-2 | Plaintext LLM API key in settings.json | **CONFIRMED** | `src-tauri/src/models/settings.rs:25-46`, `src/components/LlmSettings.tsx:101-112` |
| SEC-3 | Secrets in settings export | **CONFIRMED** (LLM key only) | `src-tauri/src/commands/projects.rs:731-768` |
| SEC-4 | SSRF via user-configurable LLM endpoint | **CONFIRMED** | `src-tauri/src/services/llm_service.rs:584-599` |
| SEC-5 | Overly broad fs scope / shell execute | **PARTIALLY_FIXED** | `src-tauri/capabilities/default.json:29-41` |
| SEC-6 | Unsafe HTML rendering (XSS) | **CONFIRMED** (HTML injection; script exec mitigated by CSP) | `src/components/RemoteManager.tsx:249`, `src/components/DiffViewer.tsx:238-242` |

**Cross-cutting chain (read this first).** SEC-2/SEC-3 mean a live plaintext LLM key sits in `settings.json` and is copied into export files. SEC-4 lets a malicious import redirect the LLM endpoint (or a redirect) to internal hosts while the app attaches that key as a Bearer token — so SEC-3+SEC-4 is a real credential-exfiltration / internal-recon path. SEC-6 gives HTML injection in the renderer; SEC-5's `$HOME/**` fs scope is the escalation primitive if script execution ever escapes the CSP. Fixing SEC-2 also shrinks SEC-3.

---

## SEC-1 — Plaintext Git credentials (username + secret/token/password) in SQLite

### Classification: CONFIRMED

### Evidence (verbatim)

`src-tauri/src/db/schema.rs:304-323` — table stores the secret directly, with an explicit acknowledgement that it should move to the OS keychain:

```rust
// Step 4e: Git credentials (per-remote, optionally scoped to one project).
// Stored locally this phase; UI discloses the risk and a later version
// should migrate secrets to the OS keychain.
conn.execute_batch(
    "CREATE TABLE IF NOT EXISTS git_credentials (
        id              TEXT PRIMARY KEY,
        project_path    TEXT NOT NULL DEFAULT '',
        remote_url      TEXT NOT NULL,
        username        TEXT NOT NULL,
        secret          TEXT NOT NULL,
        created_at      TEXT NOT NULL DEFAULT (datetime('now')),
        updated_at      TEXT NOT NULL DEFAULT (datetime('now'))
    );
    ...
```

`src-tauri/src/db/schema.rs:1316-1339` `upsert_git_credential(...)` binds the plaintext secret (no encryption):

```rust
params![id, project_path, remote_url, username, secret]
```

`src-tauri/src/db/schema.rs:1341-1372` `get_git_credentials()` `SELECT ... secret ... row.get(4)` reads it back verbatim.

`src-tauri/src/models/settings.rs:543-556` — the struct documents the gap:

```rust
pub struct GitCredential {
    pub id: String,
    pub project_path: String,
    pub remote_url: String,
    pub username: String,
    /// Token or password. Stored in the local database this phase; migrate to
    /// the OS keychain later (see .ai/reports/git-credentials.md).
    pub secret: String,
    ...
}
```

`src-tauri/src/commands/credentials.rs:7-15` — the secret is even shipped to the frontend:

```rust
/// List every stored git credential. The secret is returned so the settings UI can
/// round-trip an edit; the UI masks it before display.
#[tauri::command]
pub async fn get_git_credentials(db: State<'_, Database>) -> Result<Vec<GitCredential>, AppError> { ... }
```

No OS keychain is used for git credentials anywhere (`keyring` is only used in `commands/settings.rs` for the LLM key).

**At-rest location / permissions.** `src-tauri/src/lib.rs:34-40` builds `app_data_dir = dirs::data_dir()/join("git-switcher")`; `src-tauri/src/db/schema.rs:30-33` opens `app_data_dir/git-switcher.db` with WAL. On this host:

```
~/Library/Application Support/git-switcher/git-switcher.db        -rw-r--r-- (0644)
~/Library/Application Support/git-switcher/git-switcher.db-wal    -rw-r--r-- (0644)
~/Library/Application Support/git-switcher/settings.json          -rw-r--r-- (0644)
~/Library/Application Support/git-switcher/                        drwxr-xr-x (0755)
~/Library/Application Support/                                     drwx------ (0700)
umask = 0022
```

The DB file is world-readable (`0644`); the only thing preventing other local users from reading it is the `0700` parent directory. The app applies no `chmod`/`set_permissions` hardening to the DB or settings (the only `0o700` in the codebase is the throwaway askpass script at `src-tauri/src/services/git_service.rs:1220-1226`).

### Call chain
Frontend settings form → `upsert_git_credential` (`commands/credentials.rs:20-36`) → `Database::upsert_git_credential` (`db/schema.rs:1316`) → `INSERT ... secret` into `git_credentials`. Reads: `get_git_credentials` (`commands/credentials.rs:10`) returns rows **including `secret`** to the webview. Runtime use: `refresh_credential_cache` (`credentials.rs:52-55`) loads rows into `GitService::credential_cache()` (`services/git_service.rs:1160-1174`); `git_cmd` (`git_service.rs:1247-1253`) passes `GIT_CREDS_SECRET` in the subprocess env to the `GIT_ASKPASS` script (secret is never written to the script file — good).

### Reproduction / verification (safe, read-only — do NOT print secrets)
```bash
# Structural proof is in schema.rs above. Runtime proof without revealing the value:
sqlite3 "file:$HOME/Library/Application Support/git-switcher/git-switcher.db?mode=ro" \
  "SELECT count(*) AS rows, max(length(secret)) AS max_secret_len FROM git_credentials;"
# Expect rows >= 0; if any row exists, its `secret` is stored as plaintext text.
ls -l "$HOME/Library/Application Support/git-switcher/git-switcher.db"   # expect 0644
```
(If the table is empty on this host, the *code path* still persists plaintext the moment a user saves a credential; that is sufficient to confirm the finding.)

### Smallest correct fix
Move `secret` into the OS keychain (reuse the existing `keyring` dependency, service e.g. `git-switcher-gitcreds`, account = credential `id`). Keep `username`/`remote_url` in SQLite, replace the `secret` column value with an empty string or a keychain reference. Add a one-time migration on startup: for each row with a non-empty `secret`, `entry.set_password(secret)` then blank the column. Have `get_git_credentials` return a redacted placeholder (e.g. `"__STORED__"`) instead of the real secret; the UI overwrites only when the user types a new value. Resolve the actual secret into the in-memory `credential_cache` from the keychain, not from SQLite. Also `chmod 0600` the DB + `settings.json` on create (and set the app data dir to `0700`).

### Related paths to change together
- `src-tauri/src/db/schema.rs` — table DDL + `upsert_git_credential` / `get_git_credentials` / `delete_git_credential` + migration hook.
- `src-tauri/src/models/settings.rs:543-556` — `GitCredential` (secret may become an opaque/redacted marker; keep serde shape for the frontend).
- `src-tauri/src/commands/credentials.rs` — redact on read; upsert writes to keychain.
- `src-tauri/src/services/git_service.rs:1160-1253` — cache resolves secrets from keychain.
- Frontend credential-editing component(s) that consume `get_git_credentials`.

### Possible regressions
- Keychain access can prompt or fail on headless/CI or unsigned builds → `set_git_credentials`/lookup must degrade gracefully (fall back to "no stored credential", never crash git commands).
- The askpass path still needs the secret in the child env; that is in-memory only and acceptable, but ensure the keychain is read lazily per git invocation (or cache in memory) so revoked keys aren't stale.
- Migration ordering vs. DB open must be atomic-ish; a crash mid-migration must be idempotent.

### Regression test idea
Rust integration test: insert a credential via `upsert_git_credential`, then assert the raw `secret` column in SQLite is empty / not equal to the plaintext, assert `keyring` holds it, and assert `get_git_credentials()` does not return the plaintext. Plus a test that `git_cmd` still sets `GIT_CREDS_SECRET` from the in-memory cache.

### Dependencies
Shares the `keyring` infrastructure and migration pattern with SEC-2. Independent of SEC-4/SEC-6, but part of the same "secrets at rest" theme.

---

## SEC-2 — LLM API key can be persisted in plaintext in `settings.json`

### Classification: CONFIRMED (active UI path writes plaintext; keyring path exists but is unreachable from the UI). Live proof: this host's current `settings.json` has a non-empty plaintext key.

### Evidence (verbatim)

`src-tauri/src/models/settings.rs:25-46` — `api_key` is a plain serialized field with no `skip`, default empty, `key_in_keychain` defaults false:

```rust
pub struct LlmConfig {
    #[serde(default)] pub enabled: bool,
    #[serde(default)] pub api_key: String,
    ...
    #[serde(default)] pub key_in_keychain: bool,
}
```

`src-tauri/src/commands/settings.rs:107-112` — the store serializes the **whole** `AppSettings` (including any populated `llm.api_key`) to `settings.json`:

```rust
fn save(&self, settings: &AppSettings) -> Result<(), AppError> {
    let content = serde_json::to_string_pretty(settings) ...;
    fs::write(&self.path, content)?;
    Ok(())
}
```

`src-tauri/src/commands/settings.rs:175-188` — the keyring-aware setter exists and clears the plaintext field, **but the frontend never calls it**:

```rust
pub fn set_llm_api_key(key: String, store: State<'_, SettingsStore>) -> Result<(), AppError> {
    let entry = keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_USER) ...;
    entry.set_password(&key) ...;
    // Mark key as stored in keyring and clear plaintext from settings
    let mut settings = store.get_all()?;
    settings.llm.key_in_keychain = true;
    settings.llm.api_key = String::new();
    store.update_all(&settings)?;
    Ok(())
}
```

`src/components/LlmSettings.tsx:101-112` — **the actual save path** round-trips the raw key through `updateSettings`:

```tsx
const handleSave = useCallback(async () => {
  setSaving(true);
  try {
    const settings = await getSettings();
    const llm = { ...config, review_prompt: promptToStore(config.review_prompt) };
    await updateSettings({ ...settings, llm });   // <- api_key written verbatim to settings.json
  } ...
}, [config, onError]);
```
The `api_key` input is bound directly to `config.api_key` at `src/components/LlmSettings.tsx:177-184`.

`src/lib/tauri.ts:716-721` defines `setLlmApiKey`/`getLlmApiKey`, but a repo-wide grep shows **no component ever calls them** — the keyring path is dead code from the UI's perspective.

`get_llm_config_with_key` (`src-tauri/src/commands/settings.rs:81-94`) reads the keyring only when `key_in_keychain == true`; the backend AI-review path uses it (`src-tauri/src/commands/ai_review.rs:19,91,119`), but that doesn't change how the key is *stored*.

**Live proof on this host** (value intentionally not printed):
```
settings.json: llm.api_key length = 51 (non-empty), llm.key_in_keychain = false
```
`settings.json` mode `0644`. A 51-char token saved with `key_in_keychain=false` is plaintext on disk right now.

### Call chain
`LlmSettings.handleSave` → `updateSettings` (`commands/settings.rs:120-134`) → `SettingsStore::update_all` (`settings.rs:96-105`) → `save` (`settings.rs:107-112`) → `fs::write(settings.json, pretty JSON incl. api_key)`.

### Reproduction / verification (safe)
```bash
# Do NOT print the value:
python3 - <<'PY'
import json,os
d=json.load(open(os.path.expanduser("~/Library/Application Support/git-switcher/settings.json")))
l=d.get("llm",{})
print("api_key len:", len(l.get("api_key") or ""), "key_in_keychain:", l.get("key_in_keychain"))
PY
```
Confirmed non-empty + `key_in_keychain:false`. Source-level repro: in the built app, open Settings → LLM, type any key, Save; then inspect `settings.json` and see `"api_key": "sk-..."`.

### Smallest correct fix
Two layers (do both, they're cheap):
1. **Frontend** — `LlmSettings.handleSave`: call `await setLlmApiKey(config.api_key)` when the user typed a key, and strip `api_key` (set `""`) from the `llm` object passed to `updateSettings`; load an existing key via `getLlmApiKey` for masked display. Also make the field's on-save behavior not echo the secret back into `settings`.
2. **Backend defense-in-depth** — in `SettingsStore::save`, if `!settings.llm.key_in_keychain && !settings.llm.api_key.is_empty()` migrate to keyring (set flag, blank field) or refuse to write the plaintext; and on load, migrate any legacy plaintext `api_key` into the keychain and blank it.

### Related paths to change together
- `src/components/LlmSettings.tsx` (save + load), `src/lib/tauri.ts:716-721` (already exists).
- `src-tauri/src/commands/settings.rs` (`save`, `set_llm_api_key`, `get_llm_config_with_key`).
- `src-tauri/src/models/settings.rs:25-46` (`LlmConfig` — consider `#[serde(skip_serializing)]` on `api_key` once migrated, with a custom deserializer for legacy files).

### Possible regressions
- Displaying the key requires a `getLlmApiKey` round-trip; masked UI must handle keychain-missing without error spam.
- Legacy users who already have a plaintext key must be migrated on first load, or they silently lose their key.
- `#[serde(skip_serializing)]` alone would break existing tests/round-trips unless a migration/redaction path is added first.

### Regression test idea
Backend test: `update_settings` with a non-empty `llm.api_key` must result in `settings.json` containing `"api_key": ""` and the value present in the (mock) keychain. Frontend test: `handleSave` calls `setLlmApiKey` and never passes `api_key` inside the `updateSettings` payload.

### Dependencies
Shares keyring infra with SEC-1. Directly reduces SEC-3 (export no longer contains a key once it stops living in `settings.json`). Should be fixed together with SEC-3's redaction so an import can't reintroduce it.

---

## SEC-3 — Secrets in settings export

### Classification: CONFIRMED for the **LLM `api_key`** (it is copied into the exported JSON); Git credentials are **NOT** exported.

### Evidence (verbatim)

`src-tauri/src/commands/projects.rs:731-738` — export payload embeds the whole `AppSettings`:

```rust
pub struct ExportData {
    pub version: String,
    pub exported_at: String,
    pub settings: AppSettings,      // <- includes settings.llm.api_key
    pub projects: Vec<GitProject>,
    pub groups: Vec<Group>,
}
```

`src-tauri/src/commands/projects.rs:748-768` `export_all_settings`:

```rust
let settings = store.get_all()?;         // raw persisted settings incl. plaintext api_key
...
let json = serde_json::to_string_pretty(&data) ...;
std::fs::write(&path, json) ...;
```

`src-tauri/src/commands/projects.rs:770-787` `import_all_settings` clears the keyring flag but **does not strip `api_key`**, so an import can also write a plaintext key:

```rust
// Apply settings (skip key_in_keychain to preserve local keychain)
let mut settings = data.settings;
settings.llm.key_in_keychain = false;
store.update_all(&settings)?;            // api_key from the file is now stored (plaintext)
```

What is sensitive in `AppSettings` (`src-tauri/src/models/settings.rs:186-316`)? Only `llm.api_key`. Everything else is theme/language/refresh/`in_app_*` shortcut strings/tray/terminal flags. `GitProject` (`src-tauri/src/models/project.rs:4-19`) is `id,name,path,alias,sort_order,group_id,color,last_active_at,last_commit_hash,created_at,updated_at,description,notes` — **no secrets**, no remote URLs. The `git_credentials` table is not part of `ExportData`, so git secrets are **not** exported.

### Call chain
Export: Settings UI / menu → `export_all_settings` (`projects.rs:748`) → `store.get_all()` returns raw settings → pretty JSON written to the user-chosen path (which may be synced/committed/shared). Import: `import_all_settings` (`projects.rs:770`) → `update_all` writes the file's `api_key` back into `settings.json`.

### Reproduction / verification (safe)
Source-level: `export_all_settings` copies `store.get_all()` unchanged into `ExportData.settings`, and `LlmConfig.api_key` serializes plainly (SEC-2). Therefore a file exported while a key is stored contains `"api_key": "<secret>"`. No code redacts it. (Do not run export against real settings if it would write a file containing a live key; the source proof is conclusive.)

### Smallest correct fix
In `export_all_settings`, clone `settings`, then redact before serializing: `settings.llm.api_key = String::new(); settings.llm.key_in_keychain = false;` (or add a `to_export()` projection that omits the field). In `import_all_settings`, explicitly ignore/reset `settings.llm.api_key = String::new()` in addition to the existing `key_in_keychain = false`, so a foreign file can never inject a plaintext key. Consider a `version` bump and a visible "secrets are not exported" note.

### Related paths to change together
- `src-tauri/src/commands/projects.rs` — `ExportData`, `export_all_settings` (redact), `import_all_settings` (strip).
- `src-tauri/src/models/settings.rs` — a redacted export projection / `#[serde(skip_serializing)]` on `api_key`.
- Frontend export/import dialog (`src/components/ExportImportDialog.tsx`) if it shows a summary of what's included.

### Possible regressions
- Users who relied on export/import to move their LLM key between machines will stop carrying the key — acceptable and safer; document it (they re-enter it, or rely on the keychain per machine).
- Round-trip tests that assert `settings` equality after export→import must be updated for the redacted field.

### Regression test idea
Serialize `ExportData` with a populated `llm.api_key`, parse the JSON, assert `settings.llm.api_key == ""`. Then `import_all_settings` from a file containing `api_key:"X"`, assert the persisted settings have empty `api_key` and `key_in_keychain=false`.

### Dependencies
Downstream of SEC-2 (fixing storage removes the leak source). Overlaps SEC-4 when a crafted import file sets both a malicious `endpoint` and a `api_key` (import validation belongs in both fixes).

---

## SEC-4 — SSRF via user-configurable LLM endpoint

### Classification: CONFIRMED (no host/IP restriction; only an `http://`/`https://` prefix check).

### Evidence (verbatim)

`src-tauri/src/services/llm_service.rs:584-599` `build_models_url` — the *only* validation is the scheme prefix:

```rust
fn build_models_url(endpoint: &str) -> Result<String, AppError> {
    if !endpoint.starts_with("https://") && !endpoint.starts_with("http://") {
        return Err(AppError::Llm(
            "LLM endpoint must start with http:// or https://".to_string(),
        ));
    }
    let trimmed = endpoint.trim().trim_end_matches('/');
    ...
    Ok(format!("{}/models", base.trim_end_matches('/')))
}
```

`build_chat_url` (~`llm_service.rs:738-749`) performs the same prefix-only check. `get_client` (`llm_service.rs:633-645`) builds a default `reqwest::Client` (120 s timeout, **default redirect policy = follows up to 10 redirects**) with no SSRF guard. `list_models` (`llm_service.rs:551-577`) and `call_llm_api` (`llm_service.rs:647-691`) both send requests with the stored key as a Bearer token, and error bodies are surfaced (truncated to 500 chars via `truncate_error_body` at `llm_service.rs:629`). A grep of `llm_service.rs` finds no loopback/private/link-local/metadata/allowlist/redirect handling (only test URLs `http://localhost:11434`, `http://localhost:8080` at lines 979-984).

Because these requests are made by the **Rust backend** (reqwest), the webview CSP (`connect-src 'self' …`) does **not** constrain them.

### Call chain
Endpoint comes from settings (`llm.endpoint`, editable in `LlmSettings.tsx` and importable via SEC-3) → `list_models` / `call_llm_api` → `build_models_url`/`build_chat_url` (prefix check only) → `reqwest` GET/POST to any host, following redirects, with `Authorization: Bearer <key>`. Model discovery is triggered by the model picker in the settings UI; review uses the same path.

### Reproduction / verification (safe — no live internal service needed)
Source-level proof is conclusive: the only gate is `starts_with("http://")`. A minimal unit-level check: `build_models_url("http://169.254.169.254/latest/meta-data/")` returns `Ok("http://169.254.169.254/latest/meta-data/models")` rather than an error; likewise `http://localhost:…` and `http://10.0.0.5/…`. To demonstrate black-box without touching anything: set the endpoint (in a **temporary** profile/test), trigger "fetch models", and observe the request leaving to the chosen host (a local `nc -l` listener). Do **not** point at real metadata services.

**Severity nuance:** this is a desktop app where the endpoint is normally set by the local user (same principal), so classic "server-side SSRF" impact is reduced. The real, still-valid exposures are: (a) a **crafted import file** (SEC-3) silently repointing `endpoint` to an internal host and the app then attaching the stored LLM key as a Bearer token → credential exfil + internal recon; (b) **redirects** letting an ostensibly benign HTTPS endpoint bounce to `http://169.254.169.254` / private ranges; (c) localhost LLM is a *legitimate* feature (Ollama), so a blanket localhost block would break users.

### Smallest correct fix
- Disable cross-origin redirects: `reqwest::Client::builder().redirect(reqwest::redirect::Policy::none())` (or a custom policy that rejects scheme/host changes), in `get_client` at `llm_service.rs:633`.
- Validate the resolved host before each request: reject link-local / cloud-metadata (`169.254.0.0/16`, `fe80::/10`) and unspecified/multicast ranges; make loopback/private-range blocking **opt-in** (config flag) so local Ollama keeps working, but **never** silently allow metadata IPs.
- Validate `endpoint` on **import** (SEC-3): either refuse to import an `endpoint` from a foreign file, or warn/require confirmation.
- Optionally resolve DNS first and reject if any address is in a blocked range (guards DNS-rebinding to metadata).

### Related paths to change together
- `src-tauri/src/services/llm_service.rs` — `build_models_url`, `build_chat_url`, `get_client`, `list_models`, `call_llm_api`.
- `src-tauri/src/commands/projects.rs` — import validation of `llm.endpoint` (with SEC-3).
- `src/components/LlmSettings.tsx` — UI hint/validation for the endpoint.

### Possible regressions
- Blocking redirects/private ranges can break legitimate self-hosted / LAN LLM gateways and Ollama — hence the opt-in for private ranges and an explicit allow for loopback.
- Rejecting metadata IPs must still allow `http://localhost` and RFC-1918 addresses when the user opts in.

### Regression test idea
Unit tests: `build_models_url`/`build_chat_url` reject non-http(s); a request through a client configured with `Policy::none()` does not follow a `302 → http://169.254.169.254`; an endpoint resolving to `169.254.169.254`/`fe80::1` is rejected, while `http://127.0.0.1:11434` is accepted only when loopback is enabled.

### Dependencies
Tightly coupled to SEC-3 (import is the realistic attack vector for changing `endpoint`). Independent of the storage findings otherwise.

---

## SEC-5 — Overly broad filesystem scope; `shell:allow-execute` (assessment corrected)

### Classification: PARTIALLY_FIXED — **fs scope is CONFIRMED overly broad (`$HOME/**`)**; the claim that **shell execute is unrestricted is NOT true** (the empty execute scope denies all programs).

### Evidence (verbatim)

`src-tauri/capabilities/default.json:5-42` — fs read/write text + a scope that includes the entire home directory, plus shell permissions:

```json
"permissions": [
  ...
  "fs:default",
  "fs:allow-read-text-file",
  "fs:allow-write-text-file",
  {
    "identifier": "fs:scope",
    "allow": [
      { "path": "$DESKTOP/**" },
      { "path": "$DOCUMENT/**" },
      { "path": "$DOWNLOAD/**" },
      { "path": "$HOME/**" },       // <-- whole home directory, read+write
      { "path": "$APPDATA/**" }
    ]
  },
  "shell:default",
  "shell:allow-open",
  "shell:allow-execute"
]
```

`$HOME/**` combined with `fs:allow-read-text-file` / `fs:allow-write-text-file` lets the renderer read and overwrite any file under the user's home (e.g. `~/.ssh/*`, `~/.zshrc`, `~/.aws/credentials`). The fs plugin **is** reachable from the renderer: `src/components/ConflictResolver.tsx:3,175-197` (`readTextFile`/`writeTextFile`), `src/components/ExportImportDialog.tsx:7,57,105`, `src/lib/terminalDiag.ts:2,40-41`.

**Shell execute — corrected finding.** `shell:allow-execute`'s own definition says *"Enables the execute command without any pre-configured scope."* (`~/.cargo/.../tauri-plugin-shell-2.3.5/permissions/autogenerated/commands/execute.toml`). The plugin's `ShellScope::_prepare` (`.../tauri-plugin-shell-2.3.5/src/scope.rs:258-262`) does:

```rust
let command = match self.scopes.iter().find(|s| s.name == command_name) {
    Some(command) => command,
    None => return Err(Error::NotFound(command_name.into())),
};
```

`prepare_cmd` (`.../src/commands.rs:138-146`) maps that error to `Error::ProgramNotAllowed`. With **no scope entries** configured (`tauri.conf.json` has no `plugins.shell.scope`; the capability grants only the bare permission), `self.scopes` is empty, so **every** `Command` execution from JS is rejected. The frontend only uses `open` from `@tauri-apps/plugin-shell` (`src/components/ProjectList.tsx:98`, `src/components/ProjectCard.tsx:172`) and never `.execute(` / `new Command` anywhere (grep). So `shell:allow-execute` is unnecessary permission surface but **not** currently an arbitrary-execution hole.

`tauri.conf.json` security block (full file read): `app.security.csp = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self' ipc: http://ipc.localhost; img-src 'self' data:; font-src 'self'"`. No `plugins.fs.scope`, no `plugins.shell.scope`.

### Call chain
Renderer → `@tauri-apps/plugin-fs` `readTextFile`/`writeTextFile` → Tauri fs scope check against `$HOME/**` → allowed for any home path. The `$HOME/**` entry is what makes this broad; the feature only needs a handful of folders.

### Reproduction / verification (safe)
From the webview devtools, `await import('@tauri-apps/plugin-shell')` then `new Command('id')` → promise rejects with `ProgramNotAllowed` (empty scope). Conversely, `@tauri-apps/plugin-fs` `writeTextFile('$HOME/probe.txt', 'x')` (or read a file under home via an allowed path) succeeds — demonstrating the broad fs scope. (Do this in a throwaway profile; don't overwrite real files.)

### Smallest correct fix
- Remove `{ "path": "$HOME/**" }` from `fs:scope`; keep only the specific folders actually used (`$APPDATA/**`, and dialog-chosen `$DOWNLOAD/**`/`$DOCUMENT/**`/`$DESKTOP/**`). Better: scope fs to `$APPDATA/**` only and route user-chosen export/import paths through the dialog plugin, which returns a scoped path.
- Drop `shell:allow-execute` (and, if `shell:default` includes anything beyond `open`, keep only `shell:allow-open` with a restrictive regex scope). The frontend never executes commands.
- Tighten CSP if possible (it's already decent: `script-src 'self'` with no `unsafe-inline` is the main defense for SEC-6).

### Related paths to change together
- `src-tauri/capabilities/default.json` — permissions + fs scope.
- `src/components/ConflictResolver.tsx`, `src/components/ExportImportDialog.tsx`, `src/lib/terminalDiag.ts` — confirm they only need the narrowed dirs.
- `src-tauri/tauri.conf.json` — add explicit `plugins.fs.scope` / rely on capability; CSP review.

### Possible regressions
- Narrowing fs scope could break terminal-diagnostic logging (`terminalDiag.ts` writes to `AppData` then falls back to `Home`) — it must keep a writable location (`$APPDATA/**`) or fall back gracefully.
- Removing `$HOME/**` may break export/import if the dialog-returned path isn't implicitly allowed; verify Tauri's dialog→fs scoping behavior for the target versions (`tauri 2.12.0`, `tauri-plugin-fs 2.5.1`, `tauri-plugin-shell 2.3.5`).

### Regression test idea
Capability test: invoking `writeTextFile` to a path under `$HOME` outside the allowed dirs is denied; `Command` execution is denied; a legitimate `$APPDATA` write still succeeds.

### Dependencies
SEC-6 is the injection that makes a broad fs scope dangerous (HTML injection → if script ever runs → arbitrary file write / RCE). SEC-5's `shell:allow-execute` is only a latent risk because its scope is empty; keep it that way or remove it.

---

## SEC-6 — Unsafe HTML rendering (XSS / HTML injection)

### Classification: CONFIRMED (unescaped HTML injection at two sinks). Note: `script-src 'self'` CSP blocks inline `<script>`, inline event handlers (`onerror=`), and `javascript:` URLs, so *script execution* is constrained; HTML/CSS/phishing injection is still possible, and CSP should not be relied on as the sole defense.

### Evidence (verbatim)

Production `dangerouslySetInnerHTML` sinks (others are only in `*.test.ts`):
- `src/components/DiffViewer.tsx:191` (`UnifiedRow`), `:202` (`UnifiedVirtualRow`) — both render `rowHtml(...)`.
- `src/components/DiffViewer.tsx:242` (`SplitRow`) — renders `html`.
- `src/components/RemoteManager.tsx:249` — renders the translated confirm message.

**DiffViewer content rows are safe, header rows are NOT.**
- `src/lib/syntaxHighlight.ts:6-13` `escapeHtml` escapes `& < > " '`, and `highlightLine` escapes **first** (line ~215 `let result = escapeHtml(line);`) before wrapping tokens in spans → `highlightLine` output is safe.
- `src/components/DiffViewer.tsx:167-176` `rowHtml` = `prefix + highlightLine(content, language)` then optional `highlightSearchMatchesWithCurrent(...)`. The search-highlight helper (`DiffViewer.tsx:17-102`) only wraps matches in `<mark>` and re-emits slices of already-escaped HTML; it does **not** insert the raw query text → content rows (`:191`, `:202`) are **safe**.
- `src/components/DiffViewer.tsx:235-242` `SplitRow`:

```tsx
const marker = isOld ? "-" : "+";
const stripped = sideLine.content.startsWith(marker) ? sideLine.content.slice(1) : sideLine.content;
const prefix = sideLine.content.startsWith(marker) ? `${marker} ` : "  ";
const html = row.type === "header" ? stripped : rowHtml(stripped, prefix, language, searchQuery, currentOccurrence);
...
<div className="whitespace-pre px-2" dangerouslySetInnerHTML={{ __html: html }} />
```

For `row.type === "header"`, `html` is `stripped` **raw, unescaped**. Header rows are created by `src/components/diffUtils.ts:192-205`, which stores every line starting with `@@`, `diff`, `index`, `---`, or `+++` as `{ line: null, content: line }`. Git hunk headers (`@@ -a,b +c,d @@ <function context>`) embed arbitrary source text after the second `@@`, and `diff --git a/<file> b/<file>` / `+++ b/<file>` embed filenames — both attacker-controlled when opening a malicious repository. So a file whose name or hunk-context line contains `<img src=x onerror=...>` gets injected unescaped in **split view** → HTML injection sink at `DiffViewer.tsx:242`.

**RemoteManager is a sink (unescaped translation interpolation).**
`src/components/RemoteManager.tsx:248-249`:

```tsx
title={t("remote.removeTitle")}
message={<span dangerouslySetInnerHTML={{ __html: t("remote.removeMessage", { name: confirmDelete.name, url: confirmDelete.url }) }} />}
```

- `src/lib/i18n.ts:153`: `interpolation: { escapeValue: false }` → interpolation does **not** HTML-escape `name`/`url`.
- `locales/en.json:1831`: `"removeMessage": "Remove remote \"<strong>{{name}}</strong>\" ({{url}})?"` and `locales/zh-CN.json:1831` the equivalent with `<strong>` — the `<strong>` is intentional HTML, so the string is rendered as HTML and the interpolated `{{name}}`/`{{url}}` land unescaped.
- Data source: `RemoteManager.tsx:44` `api.gitListRemotes(path)` → `git_list_remotes` (`src-tauri/src/commands/git.rs:1209`) → git remote name/url from `git config`; `RemoteInfo { name; url; push_url }` (`src/lib/types.ts:302-306`). A clone of a malicious repo (or `git remote add` with a crafted URL) puts attacker HTML into the confirm dialog.

**MarkdownViewer is safe.** `src/components/MarkdownViewer.tsx` renders via React elements only (`renderInline` returns JSX text/`<strong>`/`<code>`, no `dangerouslySetInnerHTML`).

### Call chain
- DiffViewer: `git diff` (file contents + filenames) → `parseDiffSideBySide` (`diffUtils.ts:192-205`, header lines stored raw in both `old`/`new` with `line:null`) → `buildSplitLines` (`DiffViewer.tsx:131-148`; `const isHeader = o.line === null && n.line === null && o.content === n.content;` → `type: "header"`) → `SplitRow` (`DiffViewer.tsx:235-242`, header branch injects `stripped` raw) → `dangerouslySetInnerHTML`.
- RemoteManager: repo remote config → `git_list_remotes` → `RemoteManager` state → `t("remote.removeMessage", { name, url })` with `escapeValue:false` → `dangerouslySetInnerHTML`.

### Reproduction / verification (safe, local reasoning / unit-level)
- **DiffViewer (split view):** craft a *text* diff hunk header containing HTML, e.g. a source line `function f() { // <img src=x onerror=alert(document.domain)> }` produces the hunk header `@@ -1,3 +1,3 @@ function f() { // <img src=x onerror=...> }`; render split view and observe the `<img>` in the DOM (with CSP active the handler is blocked, but the element/injection is present). Similarly a file named `<img src=x onerror=alert(1)>.txt` appears in the `diff --git`/`+++` header. No real repo needed — feed a fixture diff string to the parser/renderer in a test.
- **RemoteManager:** set a remote URL/name containing `"><img src=x onerror=alert(1)>` and open the delete-confirm dialog; inspect the DOM for the injected element. (CSP blocks inline script; the injection itself is observable.)
- **Escaping proof (negative controls):** `highlightLine("<img>")` returns `&lt;img&gt;` (safe); `t("remote.removeMessage",{name:"<x>"})` with `escapeValue:false` returns the literal `<x>` (unsafe by design).

### Smallest correct fix
- **RemoteManager:** stop building HTML from the translated string. Render with JSX: `message={<>Remove remote <strong>{confirmDelete.name}</strong> ({confirmDelete.url})?</>}` (or sanitize the interpolated values / set `escapeValue:true` for this key and drop the `<strong>`-in-string pattern). Keeping `dangerouslySetInnerHTML` with `escapeValue:false` is the bug.
- **DiffViewer:** escape header rows before injecting — `import { escapeHtml }` (export it from `syntaxHighlight.ts`) and use `const html = row.type === "header" ? escapeHtml(stripped) : rowHtml(...)`, or render header rows as React text (no `dangerouslySetInnerHTML`). Content rows already escape via `highlightLine`.

### Related paths to change together
- `src/components/RemoteManager.tsx:248-249`, `locales/en.json:1831`, `locales/zh-CN.json:1831`, `src/lib/i18n.ts:153` (escapeValue).
- `src/components/DiffViewer.tsx:235-242`, `src/components/diffUtils.ts:192-205`, `src/lib/syntaxHighlight.ts` (export `escapeHtml`).
- `src/components/DiffViewer.tsx:191,202` (content rows) — leave as-is (already safe) but keep the escaping invariant tested.

### Possible regressions
- Flipping `i18n` `escapeValue` to `true` globally double-escapes any string that is *intentionally* rendered as HTML elsewhere (the `<strong>` in `removeMessage`). So prefer fixing the component (JSX) rather than a global interpolation flip, or at least audit all `dangerouslySetInnerHTML` + translation sites.
- Escaping header rows: header styling (bold via `bg`/`font-semibold`) is preserved; there is no syntax highlighting/code-span parsing for header rows, so escaping them loses nothing visually.

### Regression test idea
React Testing Library: render `RemoteManager`'s confirm dialog with `name = '"><img src=x onerror="x">'` and assert the rendered DOM contains no `img` element and the literal text is visible. Render a `SplitRow` with `row.type === "header"` and `content = '@@ -1 +1 @@ <img src=x onerror=x>'` and assert no `img` element. Also a unit test that `escapeHtml` from `syntaxHighlight.ts` neutralizes `< > & " '`.

### Dependencies
- SEC-5: broad fs scope is the escalation if HTML injection ever becomes script execution (CSP bypass). Remove `$HOME/**` and `shell:allow-execute` to shrink blast radius.
- Otherwise independent; fix RemoteManager and DiffViewer in one change since both are the same class of defect.
