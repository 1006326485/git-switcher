use git2::{Delta, DiffOptions, Patch, Repository};
use tauri::{AppHandle, Emitter};

use crate::models::{
    BranchDiff, DiffFile, DiffStats, FindingCategory, FindingSeverity, LlmConfig, ReviewFinding,
    ReviewResult,
};
use crate::AppError;
use chrono::Utc;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

pub struct LlmService;

// ── SEC-4: SSRF / DNS-rebinding controls ────────────────────────────────

/// Upper bound on the blocking `getaddrinfo` behind endpoint validation.
/// `to_socket_addrs` has no timeout of its own.
const DNS_RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);

/// Total timeout of one outbound LLM request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// Attacker-controlled response bodies are echoed into `AppError` and shown
/// in the UI, so they are hard-capped on the way in.
const MAX_ERROR_BODY_BYTES: usize = 500;

/// Reachability class of an address. See [`LlmService::classify_ip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IpClass {
    /// Routable on the public internet.
    Public,
    /// The user's own network — the class `allow_local_network` opts into.
    Local,
    /// Not routable anywhere (documentation, benchmarking, transition
    /// mechanisms, multicast, …).
    Reserved,
}

/// Name resolution behind endpoint validation.
///
/// Injectable so the rebinding shape (a name that answers differently on
/// every lookup) can be exercised in tests; production uses
/// [`SystemResolver`].
pub trait EndpointResolver: Send + Sync + 'static {
    /// Blocking resolution of `host`. Must return **every** address the name
    /// maps to — the caller pins the connection to exactly this set.
    fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, String>;
}

/// Production resolver: the system `getaddrinfo`.
pub struct SystemResolver;

impl EndpointResolver for SystemResolver {
    fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
        (host, port)
            .to_socket_addrs()
            .map(|addrs| addrs.collect())
            .map_err(|e| e.to_string())
    }
}

/// The destination of one outbound request, after validation.
#[derive(Debug, Clone)]
struct ValidatedEndpoint {
    scheme: String,
    /// The host exactly as it appears in the URL. Never rewritten to an
    /// address: TLS certificate hostname validation and SNI depend on it.
    host: String,
    port: u16,
    /// Exactly the addresses that passed validation; the connection is pinned
    /// to this set so reqwest never resolves the name a second time.
    addrs: Vec<SocketAddr>,
}

// ── Helpers ──────────────────────────────────────────────────────────────

/// UTF-8 safe truncation — panics no more on multi-byte boundaries.
fn truncate_str(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let end = s.floor_char_boundary(max_bytes);
    &s[..end]
}

/// Truncate a staged diff to `max_bytes` for the prompt.
/// Uses `truncate_str` so a multi-byte (e.g. Chinese) character boundary
/// never panics like `String::truncate` would.
fn truncate_diff_text(diff_text: &str, max_bytes: usize) -> String {
    if diff_text.len() > max_bytes {
        format!("{}\n... (truncated)", truncate_str(diff_text, max_bytes))
    } else {
        diff_text.to_string()
    }
}

/// Paths that should never be sent to the LLM.
fn is_excluded_path(path: &str) -> bool {
    static EXCLUDED: &[&str] = &[
        "package-lock.json",
        "Cargo.lock",
        "pnpm-lock.yaml",
        "yarn.lock",
        "bun.lockb",
    ];
    static EXCLUDED_PREFIXES: &[&str] = &["node_modules/", "dist/", "target/", ".git/"];
    static EXCLUDED_EXTENSIONS: &[&str] = &[
        ".min.js", ".min.css", ".map", ".png", ".jpg", ".jpeg", ".gif", ".ico", ".icns", ".svg",
        ".woff", ".woff2", ".ttf", ".eot", ".wasm", ".lock",
    ];

    let basename = path.rsplit('/').next().unwrap_or(path);
    if EXCLUDED.contains(&basename) {
        return true;
    }
    if EXCLUDED_PREFIXES.iter().any(|&p| path.starts_with(p)) {
        return true;
    }
    let lower = path.to_lowercase();
    EXCLUDED_EXTENSIONS.iter().any(|&ext| lower.ends_with(ext))
}

// ── Diff Extraction ──────────────────────────────────────────────────────

const MAX_RAW_PATCH_BYTES: usize = 5000;

impl LlmService {
    pub fn get_branch_diff(
        path: &str,
        base_branch: &str,
        head_branch: &str,
    ) -> Result<BranchDiff, AppError> {
        let repo = Repository::open(path)
            .map_err(|e| AppError::Git(format!("Failed to open repo: {}", e)))?;

        let base_ref = repo
            .resolve_reference_from_short_name(base_branch)
            .map_err(|e| {
                AppError::Git(format!("Base branch '{}' not found: {}", base_branch, e))
            })?;
        let head_ref = repo
            .resolve_reference_from_short_name(head_branch)
            .map_err(|e| {
                AppError::Git(format!("Head branch '{}' not found: {}", head_branch, e))
            })?;

        let base_commit = base_ref
            .peel_to_commit()
            .map_err(|e| AppError::Git(format!("Failed to get base commit: {}", e)))?;
        let head_commit = head_ref
            .peel_to_commit()
            .map_err(|e| AppError::Git(format!("Failed to get head commit: {}", e)))?;

        let base_tree = base_commit
            .tree()
            .map_err(|e| AppError::Git(format!("Failed to get base tree: {}", e)))?;
        let head_tree = head_commit
            .tree()
            .map_err(|e| AppError::Git(format!("Failed to get head tree: {}", e)))?;

        let mut diff_opts = DiffOptions::new();
        diff_opts.context_lines(3);
        // Skip files larger than 1MB — they're noise for code review
        diff_opts.max_size(1024 * 1024);

        let diff = repo
            .diff_tree_to_tree(Some(&base_tree), Some(&head_tree), Some(&mut diff_opts))
            .map_err(|e| AppError::Git(format!("Failed to compute diff: {}", e)))?;

        let mut files = Vec::new();
        let mut total_additions = 0u32;
        let mut total_deletions = 0u32;

        let deltas: Vec<_> = diff.deltas().collect();
        for (i, delta) in deltas.iter().enumerate() {
            // Skip binary files
            if delta.flags().contains(git2::DiffFlags::BINARY) {
                continue;
            }

            let old_file = delta.old_file();
            let new_file = delta.new_file();
            let file_path = new_file
                .path()
                .or(old_file.path())
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();

            // Skip excluded paths (lock files, build artifacts, images, etc.)
            if is_excluded_path(&file_path) {
                continue;
            }

            let status = match delta.status() {
                Delta::Added => "added",
                Delta::Deleted => "deleted",
                Delta::Modified => "modified",
                Delta::Renamed => "renamed",
                _ => "modified",
            };

            // Get patch — cap at MAX_RAW_PATCH_BYTES during collection
            let (patch, additions, deletions) = match Patch::from_diff(&diff, i) {
                Ok(Some(mut p)) => {
                    let mut buf = Vec::new();
                    let mut truncated = false;
                    if let Err(e) = p.print(&mut |_delta, _hunk, line| {
                        if buf.len() < MAX_RAW_PATCH_BYTES {
                            buf.extend_from_slice(line.content());
                        } else {
                            truncated = true;
                        }
                        true
                    }) {
                        log::warn!("patch print failed: {}", e);
                    }
                    let mut patch_text = String::from_utf8_lossy(&buf).into_owned();
                    if truncated {
                        patch_text.push_str("\n... (truncated)");
                    }
                    let (a, d, _) = p.line_stats().unwrap_or((0, 0, 0));
                    (patch_text, a as u32, d as u32)
                }
                _ => (String::new(), 0u32, 0u32),
            };

            total_additions += additions;
            total_deletions += deletions;

            files.push(DiffFile {
                path: file_path,
                status: status.to_string(),
                additions,
                deletions,
                patch,
            });
        }

        let files_changed = files.len() as u32;

        Ok(BranchDiff {
            base_branch: base_branch.to_string(),
            head_branch: head_branch.to_string(),
            stats: DiffStats {
                files_changed,
                total_additions,
                total_deletions,
            },
            files,
        })
    }

    // ── LLM Review ─────────────────────────────────────────────────────

    pub async fn review_diff(
        diff: &BranchDiff,
        config: &LlmConfig,
    ) -> Result<ReviewResult, AppError> {
        if config.api_key.is_empty() {
            return Err(AppError::Llm(
                "API key is not configured. Go to Settings to set up LLM.".to_string(),
            ));
        }

        let diff_text = Self::format_diff_for_llm(diff);
        let prompt = Self::build_review_prompt(&config.review_prompt, &diff_text);

        let response = Self::call_llm_api(config, &prompt).await?;
        if response.trim().is_empty() {
            return Err(AppError::Llm(crate::i18n::tl(
                "backend.ai.emptyResponse",
                &[],
            )));
        }
        let findings = Self::parse_findings(&response);

        Ok(ReviewResult {
            id: Uuid::new_v4().to_string(),
            base_branch: diff.base_branch.clone(),
            head_branch: diff.head_branch.clone(),
            summary: response,
            findings,
            stats: diff.stats,
            model: config.model.clone(),
            created_at: Utc::now().to_rfc3339(),
        })
    }

    fn parse_findings(markdown: &str) -> Vec<ReviewFinding> {
        let mut findings = Vec::new();
        let mut in_findings_section = false;

        for line in markdown.lines() {
            let trimmed = line.trim();

            // Detect the Findings section
            if trimmed.eq_ignore_ascii_case("## Findings") {
                in_findings_section = true;
                continue;
            }
            // Stop at next top-level section
            if in_findings_section
                && trimmed.starts_with("## ")
                && !trimmed.eq_ignore_ascii_case("## Findings")
            {
                break;
            }

            if !in_findings_section {
                continue;
            }

            // Parse finding headings like: ### 🔴 [Critical] Title
            if let Some(heading) = trimmed.strip_prefix("### ") {
                let (severity, title) = Self::parse_finding_heading(heading);
                findings.push(ReviewFinding {
                    severity,
                    category: FindingCategory::Quality,
                    file_path: None,
                    line_hint: None,
                    title,
                    description: String::new(),
                    suggestion: None,
                });
                continue;
            }

            // Parse metadata lines for the current finding
            if let Some(finding) = findings.last_mut() {
                if let Some(rest) = trimmed.strip_prefix("- **File:**") {
                    let file_info = rest.trim();
                    // Extract path from backtick: `path/to/file` (line 42)
                    if let Some(start) = file_info.find('`') {
                        if let Some(end) = file_info[start + 1..].find('`') {
                            finding.file_path =
                                Some(file_info[start + 1..start + 1 + end].to_string());
                            // Extract line hint if present
                            let after = &file_info[start + 1 + end + 1..];
                            if let Some(paren_start) = after.find('(') {
                                if let Some(paren_end) = after.find(')') {
                                    finding.line_hint =
                                        Some(after[paren_start + 1..paren_end].to_string());
                                }
                            }
                        }
                    }
                } else if let Some(rest) = trimmed.strip_prefix("- **Category:**") {
                    finding.category = Self::parse_category(rest.trim());
                } else if let Some(rest) = trimmed.strip_prefix("- **Description:**") {
                    finding.description = rest.trim().to_string();
                } else if let Some(rest) = trimmed.strip_prefix("- **Suggestion:**") {
                    finding.suggestion = Some(rest.trim().to_string());
                }
            }
        }

        findings
    }

    fn parse_finding_heading(heading: &str) -> (FindingSeverity, String) {
        // Patterns: "🔴 [Critical] Title", "[Critical] Title", "Critical: Title"
        let (sev_str, title) = if let Some(rest) = heading.strip_prefix("🔴") {
            Self::split_severity(rest.trim())
        } else if let Some(rest) = heading.strip_prefix("🟡") {
            (Some("warning".to_string()), rest.trim().to_string())
        } else if let Some(rest) = heading.strip_prefix("ℹ️") {
            (Some("info".to_string()), rest.trim().to_string())
        } else if let Some(rest) = heading.strip_prefix("💡") {
            (Some("suggestion".to_string()), rest.trim().to_string())
        } else {
            Self::split_severity(heading)
        };

        let severity = match sev_str.as_deref() {
            Some("critical") => FindingSeverity::Critical,
            Some("warning") => FindingSeverity::Warning,
            Some("info") => FindingSeverity::Info,
            Some("suggestion") => FindingSeverity::Suggestion,
            _ => FindingSeverity::Info,
        };

        (severity, title)
    }

    fn split_severity(text: &str) -> (Option<String>, String) {
        // Try "[Critical] Title"
        if let Some(rest) = text.strip_prefix('[') {
            if let Some(end) = rest.find(']') {
                let sev = &rest[..end];
                let title = rest[end + 1..].trim().to_string();
                let sev_lower = sev.to_lowercase();
                return (Some(sev_lower), title);
            }
        }
        // Try "Critical: Title"
        if let Some(pos) = text.find(':') {
            let sev = text[..pos].trim().to_lowercase();
            let title = text[pos + 1..].trim().to_string();
            return (Some(sev), title);
        }
        (None, text.to_string())
    }

    fn parse_category(text: &str) -> FindingCategory {
        let lower = text.to_lowercase();
        if lower.contains("security") {
            FindingCategory::Security
        } else if lower.contains("performance") {
            FindingCategory::Performance
        } else if lower.contains("bug") {
            FindingCategory::Bug
        } else if lower.contains("best practice") || lower.contains("best-practice") {
            FindingCategory::BestPractice
        } else {
            FindingCategory::Quality
        }
    }

    // ── Commit Message Generation ───────────────────────────────────────

    pub async fn generate_commit_message(
        path: &str,
        config: &LlmConfig,
    ) -> Result<String, AppError> {
        if config.api_key.is_empty() {
            return Err(AppError::Llm(
                "API key is not configured. Go to Settings to set up LLM.".to_string(),
            ));
        }

        // Gather the staged diff on the blocking pool: `git diff` is a
        // synchronous child process and must not stall a tokio worker thread.
        let path = path.to_string();
        let (diff_stat, diff_text) = tokio::task::spawn_blocking(move || {
            // Staged change summary via git diff --cached --stat
            let diff_output = std::process::Command::new("git")
                .args(["diff", "--cached", "--stat"])
                .current_dir(&path)
                .output()?;

            let diff_stat = String::from_utf8_lossy(&diff_output.stdout).into_owned();
            if diff_stat.trim().is_empty() {
                return Err(AppError::Other(
                    "No staged changes found. Stage files first.".to_string(),
                ));
            }

            // Full staged diff
            let full_diff_output = std::process::Command::new("git")
                .args(["diff", "--cached"])
                .current_dir(&path)
                .output()?;

            let diff_text = String::from_utf8_lossy(&full_diff_output.stdout).into_owned();
            Ok((diff_stat, diff_text))
        })
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))??;

        let diff_text = truncate_diff_text(&diff_text, 4000);

        let prompt = format!(
            r#"You are an expert developer. Generate a concise, conventional commit message for the following staged changes.

## Rules
- Use conventional commit format: `type(scope): description`
- Types: feat, fix, refactor, docs, style, test, chore, perf, ci, build
- Keep the first line under 72 characters
- Add a blank line then a brief body if needed (wrap at 72 chars)
- Do NOT include any explanation, just the commit message text
- Do NOT wrap in code blocks or quotes

## Staged Changes (stat)
{diff_stat}

## Full Diff
```diff
{diff_text}
```"#
        );

        let response = Self::call_llm_api(config, &prompt).await?;

        // Clean up: remove markdown code fences if the LLM wrapped them
        let cleaned = response
            .trim()
            .trim_start_matches("```")
            .trim_end_matches("```")
            .trim()
            .trim_start_matches("commit")
            .trim()
            .to_string();

        Ok(cleaned)
    }

    fn format_diff_for_llm(diff: &BranchDiff) -> String {
        let mut parts = Vec::new();

        parts.push(format!(
            "## Diff: {} → {}\n",
            diff.base_branch, diff.head_branch
        ));
        parts.push(format!(
            "**{} files changed, +{} -{}**\n",
            diff.stats.files_changed, diff.stats.total_additions, diff.stats.total_deletions
        ));

        for file in &diff.files {
            parts.push(format!(
                "### {} ({}) [+{} -{}]\n",
                file.path, file.status, file.additions, file.deletions
            ));
            if file.patch.len() > 2000 {
                parts.push(format!(
                    "```diff\n{}\n... (truncated, {} bytes total)\n```\n",
                    truncate_str(&file.patch, 2000),
                    file.patch.len()
                ));
            } else {
                parts.push(format!("```diff\n{}\n```\n", file.patch));
            }
        }

        parts.join("\n")
    }

    /// The instructions a review uses when the user has not written their own.
    /// The Settings editor shows and resets to this exact text, so the result
    /// of "reset to default" and "never touched" is identical.
    pub const DEFAULT_REVIEW_PROMPT: &'static str = r#"You are an expert code reviewer. Analyze the following git diff and provide a code review in clean, readable Markdown.

## Output Format

Respond in this EXACT Markdown structure:

```markdown
## Summary

One paragraph overall assessment of this diff.

## Findings

### 🔴 [Critical] Title of finding
- **File:** `path/to/file.ext` (line 42)
- **Category:** Security
- **Description:** Detailed explanation of the issue.
- **Suggestion:** How to fix it.

### 🟡 [Warning] Title of finding
- **File:** `path/to/file.ext`
- **Category:** Performance
- **Description:** Explanation.
- **Suggestion:** Fix approach.

### ℹ️ [Info] Title
...

### 💡 [Suggestion] Title
...
```

## Guidelines

- Use severity levels: 🔴 Critical, 🟡 Warning, ℹ️ Info, 💡 Suggestion
- Categories: Bug, Security, Performance, Code Quality, Best Practice
- Always include File and Description for each finding
- Suggestion is optional but recommended
- If the code looks good, still provide the Summary section and note that no issues were found
- Only include findings actually present in the diff
- Keep descriptions concise and actionable"#;

    /// Marker that places the diff at the point the instructions ask for it.
    const DIFF_PLACEHOLDER: &'static str = "{{diff}}";

    /// Builds the prompt a review sends: the reviewer instructions (the
    /// configured one, or [`Self::DEFAULT_REVIEW_PROMPT`] when empty) followed
    /// by the diff.
    ///
    /// The diff is appended both for the default prompt and for a custom one
    /// that has no placeholder, because a prompt without the diff would ask
    /// the model to review nothing. The result must keep the `## Findings`
    /// section and the `### [Severity] Title` lines: those are what
    /// `parse_findings` turns into the structured findings list, so a custom
    /// prompt that drops them still gets a readable markdown summary, just
    /// without parsed findings.
    fn build_review_prompt(instructions: &str, diff_text: &str) -> String {
        let instructions = instructions.trim();
        let instructions = if instructions.is_empty() {
            Self::DEFAULT_REVIEW_PROMPT
        } else {
            instructions
        };
        if instructions.contains(Self::DIFF_PLACEHOLDER) {
            instructions.replace(Self::DIFF_PLACEHOLDER, diff_text)
        } else {
            format!("{instructions}\n\n## Diff to Review\n\n{diff_text}")
        }
    }

    // ── Model Discovery ────────────────────────────────────────────────

    /// Lists the model ids the configured OpenAI-compatible endpoint offers.
    ///
    /// Most compatible servers implement `GET {base}/models` (`{"data":[{"id":…}]}`),
    /// which is why the base URL is derived from the endpoint: the chat
    /// endpoint ends in `/chat/completions` (or `/completions`, or a versioned
    /// base like a proxy's `/v1`), and the models list lives on that same
    /// base. The API key is sent as a bearer token because gateways such as
    /// OpenRouter publish their catalogue only to authenticated callers; a
    /// server that does not need it ignores the header.
    pub async fn list_models(config: &LlmConfig) -> Result<Vec<String>, AppError> {
        let (client, endpoint) = Self::validated_client(config).await?;
        let url = Self::build_models_url(&config.endpoint)?;
        Self::assert_same_origin(&url, &endpoint)?;

        let mut request = client.get(&url);
        if !config.api_key.is_empty() {
            request = request.header("Authorization", format!("Bearer {}", config.api_key));
        }
        let response = request.send().await.map_err(Self::map_reqwest_error)?;

        if !response.status().is_success() {
            let status = response.status();
            let body = Self::read_error_body(response).await;
            return Err(AppError::Llm(format!(
                "LLM model list error ({}): {}",
                status,
                Self::truncate_error_body(&body)
            )));
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::Llm(format!("Failed to parse LLM model list: {}", e)))?;

        Ok(Self::parse_model_ids(&json))
    }

    /// Derives the models-list URL from a chat endpoint.
    ///
    /// - `https://host/v1/chat/completions` → `https://host/v1/models`
    /// - `https://host/v1` (a base-URL style endpoint) → `https://host/v1/models`
    /// - `https://host/v1/models` → unchanged (already the list URL)
    fn build_models_url(endpoint: &str) -> Result<String, AppError> {
        if !endpoint.starts_with("https://") && !endpoint.starts_with("http://") {
            return Err(AppError::Llm(
                "LLM endpoint must start with http:// or https://".to_string(),
            ));
        }
        let trimmed = endpoint.trim().trim_end_matches('/');
        if trimmed.ends_with("/models") {
            return Ok(trimmed.to_string());
        }
        let base = ["/chat/completions", "/completions"]
            .iter()
            .find_map(|suffix| trimmed.strip_suffix(suffix))
            .unwrap_or(trimmed);
        Ok(format!("{}/models", base.trim_end_matches('/')))
    }

    /// Model ids out of an OpenAI-compatible `{"data":[{"id":"…"}]}` payload,
    /// or Ollama's native `{"models":[{"name"/"model":"…"}]}` payload.
    /// Duplicates are dropped and the list is sorted so the picker is stable.
    fn parse_model_ids(json: &serde_json::Value) -> Vec<String> {
        let Some(items) = json["data"]
            .as_array()
            .or_else(|| json["models"].as_array())
        else {
            return Vec::new();
        };
        let mut ids: Vec<String> = items
            .iter()
            .filter_map(|item| {
                item["id"]
                    .as_str()
                    .or_else(|| item["name"].as_str())
                    .or_else(|| item["model"].as_str())
            })
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .collect();
        ids.sort_by_key(|id| id.to_lowercase());
        ids.dedup();
        ids
    }

    /// Error bodies can be an HTML page from a proxy; keep the message short.
    /// The body is attacker-controlled (a rebound internal service answers with
    /// whatever it likes), so it is hard-capped before it reaches `AppError`
    /// and from there the UI.
    fn truncate_error_body(body: &str) -> String {
        truncate_str(body.trim(), MAX_ERROR_BODY_BYTES).to_string()
    }

    /// Read at most [`MAX_ERROR_BODY_BYTES`] of an error response.
    ///
    /// `Response::text()` would buffer an arbitrarily large body before the
    /// truncation above could run, so the stream is cut off instead.
    async fn read_error_body(response: reqwest::Response) -> String {
        use futures_util::StreamExt;
        let mut stream = response.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = stream.next().await {
            let Ok(chunk) = chunk else { break };
            buf.extend_from_slice(&chunk);
            if buf.len() >= MAX_ERROR_BODY_BYTES {
                break;
            }
        }
        buf.truncate(MAX_ERROR_BODY_BYTES);
        String::from_utf8_lossy(&buf).into_owned()
    }

    // ── SEC-4: SSRF / DNS-rebinding controls ────────────────────────────

    /// SEC-4: an address that must not be reachable from a user-supplied
    /// endpoint unless the user explicitly opted into local-network access.
    fn is_blocked_ip(ip: IpAddr) -> bool {
        Self::classify_ip(ip) != IpClass::Public
    }

    /// An address on the user's own network — the class `allow_local_network`
    /// opts into, and the only class a cleartext `http://` endpoint may use.
    fn is_local_ip(ip: IpAddr) -> bool {
        Self::classify_ip(ip) == IpClass::Local
    }

    /// Classifies an address. `Local` is the user's own network (loopback,
    /// RFC1918, link-local/metadata, ULA, CGNAT); `Reserved` is everything
    /// that is not routable on the public internet but is not "local" either
    /// (documentation, benchmarking, 240/4, 6to4/Teredo/NAT64, multicast…).
    /// Both are refused unless the user opted in; only `Local` may be reached
    /// over cleartext HTTP.
    fn classify_ip(ip: IpAddr) -> IpClass {
        match ip {
            IpAddr::V4(v4) => {
                let o = v4.octets();
                if v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local() // 169.254.0.0/16 (incl. cloud metadata)
                    || v4.is_unspecified()
                    // 100.64.0.0/10 carrier-grade NAT
                    || (o[0] == 100 && (o[1] & 0xc0) == 64)
                    // 0.0.0.0/8 "this network"
                    || o[0] == 0
                {
                    return IpClass::Local;
                }
                if v4.is_broadcast()
                    || v4.is_multicast()
                    // 192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24
                    || v4.is_documentation()
                    // 240.0.0.0/4 reserved (includes the broadcast address)
                    || o[0] >= 240
                    // 192.0.0.0/24 IETF protocol assignments
                    || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                    // 192.88.99.0/24 6to4 relay anycast
                    || (o[0] == 192 && o[1] == 88 && o[2] == 99)
                    // 198.18.0.0/15 benchmarking
                    || (o[0] == 198 && (o[1] & 0xfe) == 18)
                {
                    return IpClass::Reserved;
                }
                IpClass::Public
            }
            IpAddr::V6(v6) => {
                let s = v6.segments();
                // IPv4-mapped ::ffff:a.b.c.d (`to_ipv4_mapped` covers only
                // ::ffff:0:0/96) and IPv4-compatible ::a.b.c.d, whose v4 part
                // sits in the last four bytes. Both inherit the v4 class.
                let embedded_v4 = v6.to_ipv4_mapped().or_else(|| {
                    (s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0)
                        .then(|| {
                            Ipv4Addr::new(
                                (s[6] >> 8) as u8,
                                (s[6] & 0xff) as u8,
                                (s[7] >> 8) as u8,
                                (s[7] & 0xff) as u8,
                            )
                        })
                });
                if let Some(v4) = embedded_v4 {
                    return Self::classify_ip(IpAddr::V4(v4));
                }
                if v6.is_loopback()
                    || v6.is_unspecified()
                    // unique-local fc00::/7
                    || (s[0] & 0xfe00) == 0xfc00
                    // link-local fe80::/10
                    || (s[0] & 0xffc0) == 0xfe80
                    // site-local fec0::/10 (deprecated, still used inside sites)
                    || (s[0] & 0xffc0) == 0xfec0
                {
                    return IpClass::Local;
                }
                if v6.is_multicast()
                    // NAT64 64:ff9b::/96
                    || (s[0] == 0x0064
                        && s[1] == 0xff9b
                        && s[2] == 0
                        && s[3] == 0
                        && s[4] == 0
                        && s[5] == 0)
                    // 6to4 2002::/16
                    || s[0] == 0x2002
                    // Teredo 2001::/32
                    || (s[0] == 0x2001 && s[1] == 0x0000)
                {
                    return IpClass::Reserved;
                }
                IpClass::Public
            }
        }
    }

    /// SEC-4: reject non-public destinations unless the user opted in.
    fn check_ip(ip: IpAddr, allow_local: bool) -> Result<(), AppError> {
        if !allow_local && Self::is_blocked_ip(ip) {
            return Err(AppError::Llm(format!(
                "Refusing to connect to non-public address {}. Enable \"Allow local network\" in Settings to use a local LLM endpoint.",
                ip
            )));
        }
        Ok(())
    }

    /// Resolve `host` off the async runtime, under a timeout.
    ///
    /// `to_socket_addrs` is a blocking `getaddrinfo` with no timeout of its
    /// own; a hostile resolver could otherwise stall a tokio worker thread
    /// indefinitely.
    async fn resolve_bounded(
        host: String,
        port: u16,
        resolver: Arc<dyn EndpointResolver>,
        timeout: Duration,
    ) -> Result<Vec<SocketAddr>, AppError> {
        let for_message = host.clone();
        let task = tokio::task::spawn_blocking(move || resolver.resolve(&host, port));
        match tokio::time::timeout(timeout, task).await {
            Ok(Ok(Ok(addrs))) => Ok(addrs),
            Ok(Ok(Err(e))) => Err(AppError::Llm(format!(
                "Cannot resolve LLM endpoint host '{}': {}",
                for_message, e
            ))),
            Ok(Err(join)) => Err(AppError::Llm(format!(
                "Cannot resolve LLM endpoint host '{}': {}",
                for_message, join
            ))),
            Err(_) => Err(AppError::Llm(format!(
                "Timed out after {}s resolving LLM endpoint host '{}'",
                timeout.as_secs(),
                for_message
            ))),
        }
    }

    /// SEC-4: validate scheme, host and **every** resolved address, and return
    /// the exact address set the connection must use.
    ///
    /// The returned set is what the client is pinned to, which closes the
    /// TOCTOU window: reqwest never performs its own second lookup, so a
    /// TTL-0 name that answers with a public address now and a loopback
    /// address at connection time cannot move the request.
    ///
    /// Policy when a name resolves to several addresses: **fail closed** — a
    /// single blocked address rejects the whole endpoint. Pinning a subset
    /// would let an attacker win by racing the connect order.
    async fn validate_endpoint(
        config: &LlmConfig,
        resolver: Arc<dyn EndpointResolver>,
        dns_timeout: Duration,
    ) -> Result<ValidatedEndpoint, AppError> {
        let parsed = reqwest::Url::parse(&config.endpoint)
            .map_err(|e| AppError::Llm(format!("Invalid LLM endpoint URL: {}", e)))?;
        let scheme = parsed.scheme().to_ascii_lowercase();
        match scheme.as_str() {
            "http" | "https" => {}
            other => {
                return Err(AppError::Llm(format!(
                    "Unsupported LLM endpoint scheme '{}'; use http:// or https://",
                    other
                )));
            }
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| AppError::Llm("LLM endpoint has no host".to_string()))?
            .to_string();
        let port = parsed
            .port_or_known_default()
            .unwrap_or(if scheme == "https" { 443 } else { 80 });

        // A literal IP needs no resolution, but it is still validated and
        // still pinned. Note the URL host is never rewritten to the address:
        // TLS certificate hostname validation and SNI depend on it.
        let literal = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host.as_str())
            .parse::<IpAddr>()
            .ok();
        let addrs = match literal {
            Some(ip) => vec![SocketAddr::new(ip, port)],
            None => Self::resolve_bounded(host.clone(), port, resolver, dns_timeout).await?,
        };
        if addrs.is_empty() {
            return Err(AppError::Llm(format!(
                "LLM endpoint host '{}' did not resolve to any address",
                host
            )));
        }
        for addr in &addrs {
            Self::check_ip(addr.ip(), config.allow_local_network)?;
        }

        // Cleartext HTTP puts the bearer token and the diff on the wire. It
        // stays available for a local LLM service the user explicitly opted
        // into, and only when every address really is local.
        if scheme == "http"
            && !(config.allow_local_network && addrs.iter().all(|a| Self::is_local_ip(a.ip())))
        {
            return Err(AppError::Llm(
                "Refusing to send the API key over plain HTTP to a non-local endpoint. Use https://, or enable \"Allow local network\" for a local LLM service.".to_string(),
            ));
        }

        Ok(ValidatedEndpoint {
            scheme,
            host,
            port,
            addrs,
        })
    }

    /// Verdict-only entry point, kept for tests. Production request paths use
    /// [`Self::validated_client`] instead, which also pins the connection.
    #[cfg(test)]
    async fn ensure_endpoint_allowed(config: &LlmConfig) -> Result<(), AppError> {
        Self::validate_endpoint(config, Arc::new(SystemResolver), DNS_RESOLVE_TIMEOUT)
            .await
            .map(|_| ())
    }

    /// GATE D1: production verdict-only entry point, used by the settings-save
    /// and settings-import paths. Refuses a configuration that would be refused
    /// at request time — unsupported scheme, a blocked address, or cleartext HTTP
    /// to a non-local endpoint — so the user sees the error when they save
    /// instead of on their next AI review.
    ///
    /// This does not replace per-request revalidation: every outbound path still
    /// calls [`Self::validated_client`], because a name can start answering
    /// differently after the configuration was stored.
    pub async fn validate_config(config: &LlmConfig) -> Result<(), AppError> {
        Self::validate_endpoint(config, Arc::new(SystemResolver), DNS_RESOLVE_TIMEOUT)
            .await
            .map(|_| ())
    }

    /// A client that can only reach `endpoint`.
    ///
    /// - `.resolve_to_addrs` pins DNS to the addresses that were validated, so
    ///   the URL host is preserved (SNI + certificate hostname validation stay
    ///   intact) while the connection cannot be moved by a second lookup.
    /// - `.no_proxy()` drops inherited `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`:
    ///   a proxy resolves the hostname itself, which bypasses the address
    ///   checks entirely, and it would receive the absolute URI and the bearer
    ///   token in cleartext.
    /// - redirects stay disabled.
    fn build_pinned_client(
        endpoint: &ValidatedEndpoint,
        timeout: Duration,
    ) -> Result<reqwest::Client, AppError> {
        let host = endpoint.host.to_ascii_lowercase();
        let mut builder = reqwest::Client::builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .resolve_to_addrs(&host, &endpoint.addrs);
        // `Url::host_str` keeps the brackets on an IPv6 literal; register the
        // bare form too so the override matches whichever the connector asks
        // for.
        if let Some(bare) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
            builder = builder.resolve_to_addrs(bare, &endpoint.addrs);
        }
        builder
            .build()
            .map_err(|e| AppError::Llm(format!("Failed to build HTTP client: {}", e)))
    }

    /// Validate `config`, then build a client pinned to what was validated.
    /// Revalidation happens on every outbound request, not only at save time.
    async fn pinned_client(
        config: &LlmConfig,
        resolver: Arc<dyn EndpointResolver>,
        dns_timeout: Duration,
        timeout: Duration,
    ) -> Result<(reqwest::Client, ValidatedEndpoint), AppError> {
        let endpoint = Self::validate_endpoint(config, resolver, dns_timeout).await?;
        let client = Self::build_pinned_client(&endpoint, timeout)?;
        Ok((client, endpoint))
    }

    async fn validated_client(
        config: &LlmConfig,
    ) -> Result<(reqwest::Client, ValidatedEndpoint), AppError> {
        Self::pinned_client(
            config,
            Arc::new(SystemResolver),
            DNS_RESOLVE_TIMEOUT,
            REQUEST_TIMEOUT,
        )
        .await
    }

    /// The request URL is derived from the endpoint by string surgery; make
    /// sure that did not move the request to another origin.
    fn assert_same_origin(url: &str, endpoint: &ValidatedEndpoint) -> Result<(), AppError> {
        let parsed = reqwest::Url::parse(url)
            .map_err(|e| AppError::Llm(format!("Invalid LLM request URL: {}", e)))?;
        let same_host = parsed
            .host_str()
            .map(|h| h.eq_ignore_ascii_case(&endpoint.host))
            .unwrap_or(false);
        if !same_host
            || !parsed.scheme().eq_ignore_ascii_case(&endpoint.scheme)
            || parsed.port_or_known_default() != Some(endpoint.port)
        {
            return Err(AppError::Llm(
                "Refusing to send the LLM request to an origin other than the validated endpoint"
                    .to_string(),
            ));
        }
        Ok(())
    }

    async fn call_llm_api(config: &LlmConfig, prompt: &str) -> Result<String, AppError> {
        Self::call_llm_api_with(
            config,
            prompt,
            Arc::new(SystemResolver),
            DNS_RESOLVE_TIMEOUT,
            REQUEST_TIMEOUT,
        )
        .await
    }

    async fn call_llm_api_with(
        config: &LlmConfig,
        prompt: &str,
        resolver: Arc<dyn EndpointResolver>,
        dns_timeout: Duration,
        timeout: Duration,
    ) -> Result<String, AppError> {
        let (client, endpoint) =
            Self::pinned_client(config, resolver, dns_timeout, timeout).await?;
        let url = Self::build_chat_url(&config.endpoint)?;
        Self::assert_same_origin(&url, &endpoint)?;

        let request_body = serde_json::json!({
            "model": config.model,
            "temperature": config.temperature,
            "max_tokens": config.max_tokens,
            "messages": [
                {
                    "role": "user",
                    "content": prompt
                }
            ]
        });

        let response = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", config.api_key))
            .header("Content-Type", "application/json")
            .json(&request_body)
            .send()
            .await
            .map_err(Self::map_reqwest_error)?;

        if !response.status().is_success() {
            let status = response.status();
            let body = Self::read_error_body(response).await;
            return Err(AppError::Llm(format!(
                "LLM API error ({}): {}",
                status,
                Self::truncate_error_body(&body)
            )));
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::Llm(format!("Failed to parse LLM response: {}", e)))?;

        let content = json["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| AppError::Llm("No content in LLM response".to_string()))?;

        Ok(content.to_string())
    }

    // ── LLM Streaming ─────────────────────────────────────────────────

    pub async fn review_diff_streaming(
        diff: &BranchDiff,
        config: &LlmConfig,
        app: &AppHandle,
    ) -> Result<ReviewResult, AppError> {
        if config.api_key.is_empty() {
            return Err(AppError::Llm(
                "API key is not configured. Go to Settings to set up LLM.".to_string(),
            ));
        }

        let diff_text = Self::format_diff_for_llm(diff);
        let prompt = Self::build_review_prompt(&config.review_prompt, &diff_text);

        // Send the configured budget as-is: the settings field offers up to
        // 32768, and clamping here silently truncated reviews mid-sentence.
        // Endpoint validation and DNS pinning happen inside the request path,
        // on every call.
        let response =
            Self::call_llm_api_streaming(config, &prompt, app, config.max_tokens).await?;
        // A stream that resolves with no text means the endpoint sent only
        // metadata we could not read. Fail loudly instead of saving and
        // showing a blank review.
        if response.trim().is_empty() {
            return Err(AppError::Llm(crate::i18n::tl(
                "backend.ai.emptyResponse",
                &[],
            )));
        }
        let findings = Self::parse_findings(&response);

        Ok(ReviewResult {
            id: Uuid::new_v4().to_string(),
            base_branch: diff.base_branch.clone(),
            head_branch: diff.head_branch.clone(),
            summary: response,
            findings,
            stats: diff.stats,
            model: config.model.clone(),
            created_at: Utc::now().to_rfc3339(),
        })
    }

    /// Build the chat/completions URL from a config endpoint.
    /// Accepts both HTTPS (cloud APIs) and HTTP (local models like Ollama).
    fn build_chat_url(endpoint: &str) -> Result<String, AppError> {
        if !endpoint.starts_with("https://") && !endpoint.starts_with("http://") {
            return Err(AppError::Llm(
                "LLM endpoint must start with http:// or https://".to_string(),
            ));
        }
        Ok(if endpoint.ends_with("/chat/completions") {
            endpoint.to_string()
        } else {
            format!("{}/chat/completions", endpoint.trim_end_matches('/'))
        })
    }

    /// Map a reqwest error to an AppError with a user-friendly message.
    fn map_reqwest_error(e: reqwest::Error) -> AppError {
        if e.is_timeout() {
            AppError::Llm("LLM API request timed out after 120s".to_string())
        } else if e.is_connect() {
            AppError::Llm(format!("Cannot connect to LLM endpoint: {}", e))
        } else {
            AppError::Llm(format!("LLM API request failed: {}", e))
        }
    }

    /// Extract text from an SSE `data:` line. Returns `Some(text)` when the
    /// delta carries `content`, falling back to `reasoning_content` so that a
    /// reasoning model (DeepSeek, o-series, Gemini thinking) streams its
    /// thinking while `content` stays empty. Without the fallback the stream
    /// reads as zero characters and the review is saved blank. Returns `None`
    /// for `[DONE]`, role-only and other non-text deltas.
    fn extract_sse_content(line: &str) -> Option<String> {
        // Trimmed by the caller, but tolerate a `data:` line without the space.
        let data = line
            .strip_prefix("data: ")
            .or_else(|| line.strip_prefix("data:"))?;
        if data.trim() == "[DONE]" {
            return None;
        }
        let json: serde_json::Value = serde_json::from_str(data.trim()).ok()?;
        let delta = &json["choices"][0]["delta"];
        let text = delta["content"]
            .as_str()
            .filter(|c| !c.is_empty())
            .or_else(|| {
                delta["reasoning_content"]
                    .as_str()
                    .filter(|c| !c.is_empty())
            })?;
        Some(text.to_string())
    }

    async fn call_llm_api_streaming(
        config: &LlmConfig,
        prompt: &str,
        app: &AppHandle,
        max_tokens: u32,
    ) -> Result<String, AppError> {
        let mut on_chunk = |chunk: &str| {
            let _ = app.emit("ai-review-chunk", chunk);
        };
        Self::stream_llm_response_with(
            config,
            prompt,
            max_tokens,
            &mut on_chunk,
            Arc::new(SystemResolver),
            DNS_RESOLVE_TIMEOUT,
            REQUEST_TIMEOUT,
        )
        .await
    }

    /// SEC-4: the streaming path validates and pins exactly like the
    /// non-streaming one — it used to send with no validation of its own.
    async fn stream_llm_response_with(
        config: &LlmConfig,
        prompt: &str,
        max_tokens: u32,
        on_chunk: &mut (dyn FnMut(&str) + Send),
        resolver: Arc<dyn EndpointResolver>,
        dns_timeout: Duration,
        timeout: Duration,
    ) -> Result<String, AppError> {
        let (client, endpoint) =
            Self::pinned_client(config, resolver, dns_timeout, timeout).await?;
        let url = Self::build_chat_url(&config.endpoint)?;
        Self::assert_same_origin(&url, &endpoint)?;

        let request_body = serde_json::json!({
            "model": config.model,
            "temperature": config.temperature,
            "max_tokens": max_tokens,
            "stream": true,
            // Reasoning models otherwise spend the budget on invisible
            // `reasoning_content` before writing the review. Providers that do
            // not know the flag ignore it; those that know it answer directly.
            "reasoning_effort": "none",
            "messages": [
                {
                    "role": "user",
                    "content": prompt
                }
            ]
        });

        let response = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", config.api_key))
            .header("Content-Type", "application/json")
            .json(&request_body)
            .send()
            .await
            .map_err(Self::map_reqwest_error)?;

        if !response.status().is_success() {
            let status = response.status();
            let body = Self::read_error_body(response).await;
            return Err(AppError::Llm(format!(
                "LLM API error ({}): {}",
                status,
                Self::truncate_error_body(&body)
            )));
        }

        use futures_util::StreamExt;
        let mut stream = response.bytes_stream();
        let mut full_text = String::new();
        let mut buffer = String::new();

        while let Some(chunk_result) = stream.next().await {
            let chunk =
                chunk_result.map_err(|e| AppError::Llm(format!("Stream read error: {}", e)))?;

            buffer.push_str(&String::from_utf8_lossy(&chunk));

            // Process complete SSE lines
            while let Some(line_end) = buffer.find('\n') {
                let line = buffer[..line_end].trim().to_string();
                buffer = buffer[line_end + 1..].to_string();

                if let Some(content) = Self::extract_sse_content(&line) {
                    full_text.push_str(&content);
                    on_chunk(&content);
                }
            }
        }

        // Process any remaining data in the buffer
        let remaining = buffer.trim().to_string();
        if let Some(content) = Self::extract_sse_content(&remaining) {
            full_text.push_str(&content);
            on_chunk(&content);
        }

        Ok(full_text)
    }
}

#[cfg(test)]
mod tests {
    use super::{truncate_diff_text, truncate_str, LlmService};

    const DIFF: &str = "```diff\n+let x = 1;\n```";

    #[test]
    fn empty_prompt_sends_the_built_in_prompt_with_the_diff() {
        for stored in ["", "   \n\t "] {
            let prompt = LlmService::build_review_prompt(stored, DIFF);
            assert!(prompt.starts_with(LlmService::DEFAULT_REVIEW_PROMPT));
            assert!(prompt.contains("## Diff to Review"));
            assert!(prompt.ends_with(DIFF));
        }
    }

    #[test]
    fn custom_prompt_replaces_the_instructions_and_still_gets_the_diff() {
        let prompt = LlmService::build_review_prompt("Review only for security bugs.", DIFF);
        assert!(prompt.starts_with("Review only for security bugs."));
        assert!(!prompt.contains("You are an expert code reviewer."));
        assert!(prompt.ends_with(&format!("## Diff to Review\n\n{DIFF}")));
    }

    #[test]
    fn diff_placeholder_marks_where_the_diff_goes() {
        let prompt = LlmService::build_review_prompt(
            "Header\n\n## Diff to Review\n\n{{diff}}\n\nFooter",
            DIFF,
        );
        assert_eq!(
            prompt,
            format!("Header\n\n## Diff to Review\n\n{DIFF}\n\nFooter")
        );
        // Used once: the diff is not appended a second time.
        assert_eq!(prompt.matches("let x = 1;").count(), 1);
    }

    #[test]
    fn built_in_prompt_keeps_the_findings_format_the_parser_reads() {
        // parse_findings only fills the structured list from this shape; the
        // editable default must not drift away from it.
        assert!(LlmService::DEFAULT_REVIEW_PROMPT.contains("\n## Findings\n"));
        assert!(LlmService::DEFAULT_REVIEW_PROMPT.contains("### 🔴 [Critical]"));
        assert!(LlmService::DEFAULT_REVIEW_PROMPT.contains("- **File:**"));
    }

    /// Regression: a reasoning model (DeepSeek, o-series, Gemini thinking)
    /// streams its thinking in `reasoning_content` while `content` stays empty.
    /// Reading only `content` produced a zero-character stream, so the review
    /// was saved blank and the dialog had nothing to show.
    #[test]
    fn sse_delta_with_only_reasoning_content_still_yields_text() {
        let reasoning =
            r#"data: {"choices":[{"delta":{"reasoning_content":"Looking at the diff..."}}]}"#;
        assert_eq!(
            LlmService::extract_sse_content(reasoning).as_deref(),
            Some("Looking at the diff...")
        );

        // Visible content wins once the model gets to the answer.
        let content = r#"data: {"choices":[{"delta":{"content":"Review text"}}]}"#;
        assert_eq!(
            LlmService::extract_sse_content(content).as_deref(),
            Some("Review text")
        );
    }

    #[test]
    fn sse_done_role_and_blank_deltas_yield_no_text() {
        assert_eq!(LlmService::extract_sse_content("data: [DONE]"), None);
        assert_eq!(
            LlmService::extract_sse_content(
                r#"data: {"choices":[{"delta":{"role":"assistant"}}]}"#
            ),
            None
        );
        assert_eq!(
            LlmService::extract_sse_content(
                r#"data: {"choices":[{"delta":{"content":"","reasoning_content":""}}]}"#
            ),
            None
        );
        // A `data:` line without the conventional space is legal SSE.
        assert_eq!(
            LlmService::extract_sse_content(r#"data:{"choices":[{"delta":{"content":"ok"}}]}"#)
                .as_deref(),
            Some("ok")
        );
        assert_eq!(LlmService::extract_sse_content("event: ping"), None);
    }

    #[test]
    fn models_url_is_derived_from_the_chat_endpoint() {
        let url = |endpoint: &str| LlmService::build_models_url(endpoint).unwrap();
        assert_eq!(
            url("https://api.openai.com/v1/chat/completions"),
            "https://api.openai.com/v1/models"
        );
        assert_eq!(
            url("https://api.openai.com/v1/chat/completions/"),
            "https://api.openai.com/v1/models"
        );
        assert_eq!(
            url("https://api.openai.com/v1"),
            "https://api.openai.com/v1/models"
        );
        assert_eq!(
            url("https://openrouter.ai/api/v1"),
            "https://openrouter.ai/api/v1/models"
        );
        assert_eq!(
            url("http://localhost:11434/v1/chat/completions"),
            "http://localhost:11434/v1/models"
        );
        assert_eq!(
            url("http://localhost:8080/v1/models"),
            "http://localhost:8080/v1/models"
        );
        assert!(LlmService::build_models_url("api.openai.com/v1").is_err());
    }

    #[test]
    fn model_ids_are_read_from_openai_and_ollama_payloads() {
        let openai = serde_json::json!({
            "object": "list",
            "data": [
                { "id": "gpt-4o-mini", "object": "model" },
                { "id": "gpt-4o" },
                { "id": "gpt-4o-mini" },
                { "id": "  " },
                { "object": "model" }
            ]
        });
        // Sorted, de-duplicated, blanks dropped.
        assert_eq!(
            LlmService::parse_model_ids(&openai),
            vec!["gpt-4o".to_string(), "gpt-4o-mini".to_string()]
        );

        let claude = serde_json::json!({ "data": [{ "id": "claude-3-5-sonnet-latest" }] });
        assert_eq!(
            LlmService::parse_model_ids(&claude),
            vec!["claude-3-5-sonnet-latest"]
        );

        let ollama = serde_json::json!({
            "models": [{ "name": "llama3:latest" }, { "model": "qwen2.5:7b" }]
        });
        assert_eq!(
            LlmService::parse_model_ids(&ollama),
            vec!["llama3:latest".to_string(), "qwen2.5:7b".to_string()]
        );

        assert!(LlmService::parse_model_ids(&serde_json::json!({ "error": "nope" })).is_empty());
    }

    /// Regression: `String::truncate(4000)` panicked on a non UTF-8 boundary;
    /// Chinese diffs hit this easily. The truncation path must stay UTF-8 safe.
    #[test]
    fn truncate_diff_text_is_utf8_safe_on_multibyte_content() {
        // Each Chinese character is 3 bytes, so byte 4000 lands mid-character.
        let diff = "中文多字节内容变更".repeat(1000);
        assert!(diff.len() > 4000);

        let truncated = truncate_diff_text(&diff, 4000);
        assert!(truncated.len() < diff.len());
        assert!(diff.starts_with(truncated.trim_end_matches("\n... (truncated)")));
        // The cut landed on a character boundary: content is valid UTF-8 by type,
        // and its length must be a multiple of the 3-byte char width here.
        let body = truncated.strip_suffix("\n... (truncated)").unwrap();
        assert_eq!(body.len() % 3, 0);
        assert!(body.len() <= 4000);
    }

    #[test]
    fn truncate_str_rounds_down_to_char_boundary() {
        assert_eq!(truncate_str("中文", 1), "");
        assert_eq!(truncate_str("中文", 3), "中");
        assert_eq!(truncate_str("中文", 4), "中");
        assert_eq!(truncate_str("abc", 3), "abc");
        assert_eq!(truncate_str("abc", 5), "abc");
    }

    #[test]
    fn truncate_diff_text_keeps_short_diffs_unchanged() {
        assert_eq!(truncate_diff_text("小改动", 4000), "小改动");
    }
}

#[cfg(test)]
mod ssrf_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    fn cfg(endpoint: &str, allow_local: bool) -> LlmConfig {
        LlmConfig {
            endpoint: endpoint.to_string(),
            api_key: "sk-secret-do-not-leak".to_string(),
            allow_local_network: allow_local,
            ..LlmConfig::default()
        }
    }

    // ── A tiny HTTP origin server ───────────────────────────────────────

    /// Serves every connection with `handler(request_head)`, and counts the
    /// connections so a test can prove a host was *not* contacted.
    struct TestServer {
        addr: SocketAddr,
        hits: Arc<AtomicUsize>,
        heads: Arc<Mutex<Vec<String>>>,
    }

    impl TestServer {
        fn start(handler: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let hits = Arc::new(AtomicUsize::new(0));
            let heads = Arc::new(Mutex::new(Vec::new()));
            let handler = Arc::new(handler);
            let (h, hits_bg, heads_bg) = (handler.clone(), hits.clone(), heads.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    hits_bg.fetch_add(1, Ordering::SeqCst);
                    let head = read_request_head(&mut stream);
                    heads_bg.lock().unwrap().push(head.clone());
                    let _ = stream.write_all(&h(&head));
                    let _ = stream.flush();
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
            });
            TestServer { addr, hits, heads }
        }

        fn hits(&self) -> usize {
            self.hits.load(Ordering::SeqCst)
        }

        fn port(&self) -> u16 {
            self.addr.port()
        }
    }

    fn read_request_head(stream: &mut TcpStream) -> String {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut head = String::new();
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    head.push_str(&line);
                    if line == "\r\n" {
                        break;
                    }
                }
            }
        }
        // Drain the body so the client does not see a connection reset.
        let len = head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())?
        });
        if let Some(len) = len {
            let mut body = vec![0u8; len];
            let _ = reader.read_exact(&mut body);
        }
        head
    }

    fn http_response(status: &str, content_type: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    fn chat_reply(content: &str) -> Vec<u8> {
        http_response(
            "200 OK",
            "application/json",
            &serde_json::json!({"choices":[{"message":{"content":content}}]}).to_string(),
        )
    }

    fn sse_reply(content: &str) -> Vec<u8> {
        http_response(
            "200 OK",
            "text/event-stream",
            &format!(
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{content}\"}}}}]}}\n\ndata: [DONE]\n\n"
            ),
        )
    }

    // ── Injectable resolvers ────────────────────────────────────────────

    /// Answers with `answers[call_index]`, falling back to the last entry —
    /// the TTL-0 rebinding shape.
    struct RebindResolver {
        answers: Vec<Vec<SocketAddr>>,
        calls: Arc<AtomicUsize>,
    }

    impl RebindResolver {
        fn new(answers: Vec<Vec<SocketAddr>>) -> (Arc<Self>, Arc<AtomicUsize>) {
            let calls = Arc::new(AtomicUsize::new(0));
            (
                Arc::new(Self {
                    answers,
                    calls: calls.clone(),
                }),
                calls,
            )
        }
    }

    impl EndpointResolver for RebindResolver {
        fn resolve(&self, _host: &str, _port: u16) -> Result<Vec<SocketAddr>, String> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(self
                .answers
                .get(n)
                .cloned()
                .unwrap_or_else(|| self.answers.last().cloned().unwrap_or_default()))
        }
    }

    /// Always answers with the same set.
    struct FixedResolver(Vec<SocketAddr>);

    impl EndpointResolver for FixedResolver {
        fn resolve(&self, _host: &str, _port: u16) -> Result<Vec<SocketAddr>, String> {
            Ok(self.0.clone())
        }
    }

    /// Blocks far longer than any caller is willing to wait.
    struct SlowResolver;

    impl EndpointResolver for SlowResolver {
        fn resolve(&self, _host: &str, _port: u16) -> Result<Vec<SocketAddr>, String> {
            std::thread::sleep(Duration::from_secs(2));
            Ok(vec![SocketAddr::new("93.184.216.34".parse().unwrap(), 443)])
        }
    }

    /// A resolver that must never be consulted.
    struct ExplodingResolver;

    impl EndpointResolver for ExplodingResolver {
        fn resolve(&self, host: &str, _port: u16) -> Result<Vec<SocketAddr>, String> {
            panic!("DNS must not be consulted for the literal host {host}");
        }
    }

    fn public_addr(port: u16) -> SocketAddr {
        SocketAddr::new("93.184.216.34".parse::<IpAddr>().unwrap(), port)
    }

    // ── Classifier ──────────────────────────────────────────────────────

    #[test]
    fn blocks_loopback_private_link_local_and_metadata() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.5.5",
            "192.168.0.1",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
        ] {
            assert!(
                LlmService::is_blocked_ip(ip.parse::<IpAddr>().unwrap()),
                "{ip} should be blocked"
            );
        }
        for ip in ["::1", "fe80::1", "fc00::1"] {
            assert!(LlmService::is_blocked_ip(ip.parse::<IpAddr>().unwrap()));
        }
        for ip in ["8.8.8.8", "1.1.1.1", "93.184.216.34"] {
            assert!(
                !LlmService::is_blocked_ip(ip.parse::<IpAddr>().unwrap()),
                "{ip} should be allowed"
            );
        }
    }

    /// The gaps the audit found in the previous classifier.
    #[test]
    fn classifier_covers_reserved_and_transition_ranges() {
        for ip in [
            // IPv4
            "240.0.0.1",
            "255.255.255.255",
            "192.0.0.1",
            "192.88.99.1",
            "198.18.0.1",
            "198.19.255.255",
            "192.0.2.1",
            "203.0.113.9",
            "224.0.0.1",
            // IPv6
            "64:ff9b::7f00:1",  // NAT64 wrapping 127.0.0.1
            "2002:7f00:1::",    // 6to4 wrapping 127.0.0.1
            "2001::1",          // Teredo
            "::7f00:1",         // IPv4-compatible 127.0.0.1
            "fec0::1",          // site-local
            "ff02::1",          // multicast
            "::ffff:127.0.0.1", // IPv4-mapped loopback
            "::ffff:169.254.169.254",
        ] {
            assert!(
                LlmService::is_blocked_ip(ip.parse::<IpAddr>().unwrap()),
                "{ip} should be blocked"
            );
        }
        // Genuinely public v6 stays allowed.
        for ip in ["2606:4700:4700::1111", "2a00:1450:4001:82f::200e"] {
            assert!(
                !LlmService::is_blocked_ip(ip.parse::<IpAddr>().unwrap()),
                "{ip} should be allowed"
            );
        }
    }

    #[test]
    fn only_the_local_class_is_reachable_over_cleartext_http() {
        for ip in ["127.0.0.1", "10.1.2.3", "192.168.0.1", "::1", "fc00::1"] {
            assert!(
                LlmService::is_local_ip(ip.parse::<IpAddr>().unwrap()),
                "{ip}"
            );
        }
        for ip in [
            "93.184.216.34",
            "192.0.2.1",
            "240.0.0.1",
            "2002::1",
            "64:ff9b::1",
        ] {
            assert!(
                !LlmService::is_local_ip(ip.parse::<IpAddr>().unwrap()),
                "{ip} is not local"
            );
        }
    }

    // ── Endpoint validation ─────────────────────────────────────────────

    #[tokio::test]
    async fn local_endpoint_blocked_by_default_allowed_with_opt_in() {
        assert!(
            LlmService::ensure_endpoint_allowed(&cfg("http://127.0.0.1:11434/v1", false))
                .await
                .is_err()
        );
        assert!(
            LlmService::ensure_endpoint_allowed(&cfg("http://127.0.0.1:11434/v1", true))
                .await
                .is_ok()
        );
        assert!(
            LlmService::ensure_endpoint_allowed(&cfg("http://10.0.0.5/v1", false))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn public_ip_allowed_and_bad_scheme_rejected() {
        assert!(
            LlmService::ensure_endpoint_allowed(&cfg("https://93.184.216.34/v1", false))
                .await
                .is_ok()
        );
        assert!(
            LlmService::ensure_endpoint_allowed(&cfg("ftp://93.184.216.34/v1", false))
                .await
                .is_err()
        );
    }

    /// A literal IP must never trigger a lookup at all.
    #[tokio::test]
    async fn literal_addresses_are_validated_without_dns() {
        let v = LlmService::validate_endpoint(
            &cfg("https://93.184.216.34/v1", false),
            Arc::new(ExplodingResolver),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(v.addrs, vec![public_addr(443)]);
        // The URL host is preserved, not rewritten to the address.
        assert_eq!(v.host, "93.184.216.34");
    }

    #[tokio::test]
    async fn plain_http_to_a_public_host_is_rejected() {
        let err = LlmService::validate_endpoint(
            &cfg("http://public.test/v1", false),
            Arc::new(FixedResolver(vec![public_addr(80)])),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("https://"), "unexpected error: {err}");

        // The same host over TLS is fine.
        assert!(LlmService::validate_endpoint(
            &cfg("https://public.test/v1", false),
            Arc::new(FixedResolver(vec![public_addr(443)])),
            Duration::from_secs(2),
        )
        .await
        .is_ok());

        // Opting in does not make cleartext to a public host acceptable.
        assert!(LlmService::validate_endpoint(
            &cfg("http://public.test/v1", true),
            Arc::new(FixedResolver(vec![public_addr(80)])),
            Duration::from_secs(2),
        )
        .await
        .is_err());
    }

    /// Fail closed: one blocked answer rejects the whole endpoint, even though
    /// another answer is public.
    #[tokio::test]
    async fn a_single_blocked_address_rejects_the_whole_endpoint() {
        let err = LlmService::validate_endpoint(
            &cfg("https://multi.test/v1", false),
            Arc::new(FixedResolver(vec![
                public_addr(443),
                SocketAddr::new("127.0.0.1".parse().unwrap(), 443),
            ])),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("127.0.0.1"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn the_pinned_set_is_exactly_the_validated_set() {
        let a = SocketAddr::new("127.0.0.1".parse().unwrap(), 4001);
        let b = SocketAddr::new("127.0.0.1".parse().unwrap(), 4002);
        let v = LlmService::validate_endpoint(
            &cfg("http://multi.test:4001/v1", true),
            Arc::new(FixedResolver(vec![a, b])),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(v.addrs, vec![a, b], "no address may be dropped or added");
    }

    #[tokio::test]
    async fn dns_resolution_is_bounded_by_a_timeout() {
        let started = std::time::Instant::now();
        let err = LlmService::validate_endpoint(
            &cfg("https://slow.test/v1", false),
            Arc::new(SlowResolver),
            Duration::from_millis(200),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("Timed out"), "unexpected error: {err}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "validation must not wait for the resolver"
        );
    }

    // ── End-to-end: pinning, rebinding, redirects, proxies ──────────────

    /// The rebinding shape: the name answers with one address during
    /// validation and a different one afterwards. The connection must use the
    /// validated address, and the second address must never be contacted.
    #[tokio::test]
    async fn rebinding_never_reaches_the_second_answer() {
        let first = TestServer::start(|_| chat_reply("from-first"));
        let second = TestServer::start(|_| chat_reply("from-second"));
        let (resolver, calls) = RebindResolver::new(vec![vec![first.addr], vec![second.addr]]);

        let config = cfg(&format!("http://rebind.test:{}/v1", first.port()), true);
        let text = LlmService::call_llm_api_with(
            &config,
            "prompt",
            resolver,
            Duration::from_secs(2),
            Duration::from_secs(5),
        )
        .await
        .unwrap();

        assert_eq!(text, "from-first");
        assert_eq!(first.hits(), 1, "the validated address must be used");
        assert_eq!(
            second.hits(),
            0,
            "the rebound address must never be contacted"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "reqwest must not perform a second lookup"
        );
    }

    /// The attacker shape: validation sees a public address, the next lookup
    /// would answer with loopback. The internal service must stay untouched.
    #[tokio::test]
    async fn rebinding_to_loopback_is_unreachable_after_a_public_validation() {
        let internal = TestServer::start(|_| chat_reply("INTERNAL-SECRET"));
        let (resolver, _calls) =
            RebindResolver::new(vec![vec![public_addr(443)], vec![internal.addr]]);

        let config = cfg("https://rebind.attacker.tld/v1", false);
        let result = LlmService::call_llm_api_with(
            &config,
            "prompt",
            resolver,
            Duration::from_secs(2),
            Duration::from_millis(700),
        )
        .await;

        assert!(result.is_err(), "the request must not succeed");
        assert_eq!(
            internal.hits(),
            0,
            "the internal service must never be contacted"
        );
    }

    /// With every address allowed, the request reaches one of the pinned
    /// addresses and nothing else.
    #[tokio::test]
    async fn multiple_addresses_are_all_pinned_and_only_those_are_reached() {
        let a = TestServer::start(|_| chat_reply("from-a"));
        let b = TestServer::start(|_| chat_reply("from-b"));
        let bystander = TestServer::start(|_| chat_reply("from-bystander"));
        let resolver = Arc::new(FixedResolver(vec![a.addr, b.addr]));

        let config = cfg(&format!("http://multi.test:{}/v1", a.port()), true);
        let text = LlmService::call_llm_api_with(
            &config,
            "prompt",
            resolver,
            Duration::from_secs(2),
            Duration::from_secs(5),
        )
        .await
        .unwrap();

        assert!(
            text == "from-a" || text == "from-b",
            "unexpected body {text}"
        );
        assert_eq!(a.hits() + b.hits(), 1);
        assert_eq!(bystander.hits(), 0);
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let target = TestServer::start(|_| chat_reply("REDIRECT-TARGET"));
        let target_port = target.port();
        let redirector = TestServer::start(move |_| {
            format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{target_port}/v1/chat/completions\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .into_bytes()
        });

        let config = cfg(
            &format!("http://redirect.test:{}/v1", redirector.port()),
            true,
        );
        let err = LlmService::call_llm_api_with(
            &config,
            "prompt",
            Arc::new(FixedResolver(vec![redirector.addr])),
            Duration::from_secs(2),
            Duration::from_secs(5),
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(err.contains("302"), "unexpected error: {err}");
        assert_eq!(redirector.hits(), 1);
        assert_eq!(target.hits(), 0, "the redirect target must not be fetched");
    }

    /// `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` must not be able to route the
    /// request (a proxy resolves the name itself, which bypasses the address
    /// checks entirely, and it sees the bearer token).
    static PROXY_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn inherited_proxy_environment_is_ignored() {
        // Async-aware: the guard is held across awaits, which a `std::sync`
        // mutex would not be allowed to do.
        let _guard = PROXY_ENV_LOCK.lock().await;

        let proxy = TestServer::start(|_| chat_reply("VIA-PROXY"));
        let direct = TestServer::start(|_| chat_reply("direct"));
        let proxy_url = format!("http://{}", proxy.addr);

        let keys = [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ];
        let saved: Vec<(String, Option<String>)> = keys
            .iter()
            .map(|k| (k.to_string(), std::env::var(k).ok()))
            .collect();
        for k in keys {
            std::env::set_var(k, &proxy_url);
        }
        std::env::remove_var("NO_PROXY");
        std::env::remove_var("no_proxy");

        let config = cfg(&format!("http://public.test:{}/v1", direct.port()), true);
        let text = LlmService::call_llm_api_with(
            &config,
            "prompt",
            Arc::new(FixedResolver(vec![direct.addr])),
            Duration::from_secs(2),
            Duration::from_secs(5),
        )
        .await
        .unwrap();

        // Control: a client that does *not* call `.no_proxy()` does go through
        // the proxy in this environment, so the assertion above is meaningful.
        let control = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let _ = control
            .get(format!("http://public.test:{}/v1", direct.port()))
            .send()
            .await;
        let control_hits = proxy.hits();
        let proxy_saw_absolute_uri = proxy
            .heads
            .lock()
            .unwrap()
            .iter()
            .any(|h| h.starts_with("GET http://"));

        for (k, v) in saved {
            match v {
                Some(v) => std::env::set_var(&k, v),
                None => std::env::remove_var(&k),
            }
        }

        assert_eq!(text, "direct", "the pinned client must not use the proxy");
        assert!(
            control_hits >= 1 && proxy_saw_absolute_uri,
            "control failed: the proxy env is not in effect, so this test proves nothing"
        );
        assert_eq!(
            direct.hits(),
            1,
            "only the pinned direct connection should have happened"
        );
    }

    #[tokio::test]
    async fn attacker_controlled_error_bodies_are_truncated() {
        let huge = "A".repeat(200_000);
        let server = TestServer::start(move |_| {
            http_response("500 Internal Server Error", "text/plain", &huge)
        });

        let config = cfg(&format!("http://err.test:{}/v1", server.port()), true);
        let err = LlmService::call_llm_api_with(
            &config,
            "prompt",
            Arc::new(FixedResolver(vec![server.addr])),
            Duration::from_secs(2),
            Duration::from_secs(10),
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(err.len() < 800, "error message leaked {} bytes", err.len());
    }

    /// The streaming path used to send with no validation of its own.
    #[tokio::test]
    async fn streaming_validates_and_pins_like_the_other_paths() {
        let server = TestServer::start(|_| sse_reply("hello"));
        let mut sink: Vec<String> = Vec::new();

        // Blocked endpoint: nothing is contacted at all.
        let blocked = LlmService::stream_llm_response_with(
            &cfg("http://127.0.0.1:9/v1", false),
            "prompt",
            16,
            &mut |c: &str| sink.push(c.to_string()),
            Arc::new(ExplodingResolver),
            Duration::from_secs(2),
            Duration::from_secs(5),
        )
        .await;
        assert!(blocked.is_err());
        assert_eq!(server.hits(), 0);

        // Allowed endpoint: the stream comes from the pinned address.
        let text = LlmService::stream_llm_response_with(
            &cfg(&format!("http://stream.test:{}/v1", server.port()), true),
            "prompt",
            16,
            &mut |c: &str| sink.push(c.to_string()),
            Arc::new(FixedResolver(vec![server.addr])),
            Duration::from_secs(2),
            Duration::from_secs(5),
        )
        .await
        .unwrap();

        assert_eq!(text, "hello");
        assert_eq!(sink, vec!["hello".to_string()]);
        assert_eq!(server.hits(), 1);
    }

    /// The bearer token must never reach a host other than the pinned one.
    #[tokio::test]
    async fn the_api_key_is_only_sent_to_the_pinned_origin() {
        let server = TestServer::start(|_| chat_reply("ok"));
        let config = cfg(&format!("http://origin.test:{}/v1", server.port()), true);
        LlmService::call_llm_api_with(
            &config,
            "prompt",
            Arc::new(FixedResolver(vec![server.addr])),
            Duration::from_secs(2),
            Duration::from_secs(5),
        )
        .await
        .unwrap();

        let heads = server.heads.lock().unwrap();
        assert!(
            heads.iter().any(|h| h
                .to_lowercase()
                .contains("authorization: bearer sk-secret-do-not-leak")),
            "the pinned origin should have received the key"
        );
    }
}
