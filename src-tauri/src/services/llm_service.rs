use git2::{Delta, DiffOptions, Patch, Repository};
use tauri::{AppHandle, Emitter};

use crate::models::{
    BranchDiff, DiffFile, DiffStats, FindingCategory, FindingSeverity, LlmConfig, ReviewFinding,
    ReviewResult,
};
use crate::AppError;
use chrono::Utc;
use uuid::Uuid;

pub struct LlmService;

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
        let url = Self::build_models_url(&config.endpoint)?;
        let client = Self::get_client()?;

        let mut request = client.get(&url);
        if !config.api_key.is_empty() {
            request = request.header("Authorization", format!("Bearer {}", config.api_key));
        }
        let response = request.send().await.map_err(Self::map_reqwest_error)?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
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
    fn truncate_error_body(body: &str) -> String {
        truncate_str(body.trim(), 500).to_string()
    }

    fn get_client() -> Result<&'static reqwest::Client, AppError> {
        use std::sync::LazyLock;
        static CLIENT: LazyLock<Result<reqwest::Client, AppError>> = LazyLock::new(|| {
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(120))
                .build()
                .map_err(|e| AppError::Llm(format!("Failed to build HTTP client: {}", e)))
        });
        CLIENT.as_ref().map_err(|e| match e {
            AppError::Llm(msg) => AppError::Llm(msg.clone()),
            other => AppError::Llm(other.to_string()),
        })
    }

    async fn call_llm_api(config: &LlmConfig, prompt: &str) -> Result<String, AppError> {
        let url = Self::build_chat_url(&config.endpoint)?;
        let client = Self::get_client()?;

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
            let body = response.text().await.unwrap_or_default();
            return Err(AppError::Llm(format!(
                "LLM API error ({}): {}",
                status, body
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
        let url = Self::build_chat_url(&config.endpoint)?;
        let client = Self::get_client()?;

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
            let body = response.text().await.unwrap_or_default();
            return Err(AppError::Llm(format!(
                "LLM API error ({}): {}",
                status, body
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
                    let _ = app.emit("ai-review-chunk", content);
                }
            }
        }

        // Process any remaining data in the buffer
        let remaining = buffer.trim().to_string();
        if let Some(content) = Self::extract_sse_content(&remaining) {
            full_text.push_str(&content);
            let _ = app.emit("ai-review-chunk", content);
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
