use crate::handlers::{
    Entry, ExtractedLearning, MemError, SessionSummary, truncate_display,
};

/// Generate session summary using AI (synchronous wrapper with timeout)
pub(crate) fn generate_session_summary_sync(
    observations: &[&Entry],
) -> Result<SessionSummary, MemError> {
    use std::time::Duration;
    use tokio::runtime::Runtime;

    let rt =
        Runtime::new().map_err(|e| MemError::Other(format!("Failed to create runtime: {e}")))?;

    // 5 second timeout to prevent blocking the hook for too long
    rt.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(5),
            generate_session_summary_async(observations),
        )
        .await
        .map_err(|_| MemError::Other("AI summary generation timed out after 5s".to_string()))?
    })
}

/// Generate session summary using AI
async fn generate_session_summary_async(
    observations: &[&Entry],
) -> Result<SessionSummary, MemError> {
    use cas_runtime::tracing::claude_wrapper::traced_prompt;
    use cas_claude::QueryOptions;

    // Build prompt from observations
    let obs_text: String = observations
        .iter()
        .take(50) // Limit to prevent token overflow
        .map(|e| {
            format!(
                "- [{}] {}",
                e.source_tool.as_deref().unwrap_or("?"),
                e.content
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let prompt_text = format!(
        r#"Analyze these observations from a coding session and generate a structured summary.

## Observations
{obs_text}

## Task
Generate a JSON summary with:
- summary: 1-2 sentence overview of what was accomplished
- decisions: Array of key decisions made (architectural, design, etc.)
- tasks_completed: Array of tasks that were finished
- key_learnings: Array of important discoveries or patterns learned
- follow_up_tasks: Array of suggested next tasks

Respond with JSON only, no markdown:
{{"summary": "...", "decisions": [...], "tasks_completed": [...], "key_learnings": [...], "follow_up_tasks": [...]}}"#
    );

    let result = traced_prompt(
        &prompt_text,
        QueryOptions::new()
            .model("claude-opus-5-5")
            .max_turns(1)
            .extra_arg("--effort")
            .extra_arg("low"),
        "session_summary",
    )
    .await
    .map_err(|e| MemError::Other(format!("AI summary failed: {e}")))?;

    let response_text = result.text();

    // Parse JSON response
    let json_str = response_text
        .find('{')
        .and_then(|start| {
            response_text
                .rfind('}')
                .map(|end| &response_text[start..=end])
        })
        .unwrap_or(response_text);

    serde_json::from_str(json_str)
        .map_err(|e| MemError::Parse(format!("Failed to parse summary: {e}")))
}

/// Generate session title (synchronous wrapper with timeout)
pub fn generate_session_title_sync(observations: &[&Entry]) -> Result<String, MemError> {
    use std::time::Duration;
    use tokio::runtime::Runtime;

    let rt =
        Runtime::new().map_err(|e| MemError::Other(format!("Failed to create runtime: {e}")))?;

    // 15 second timeout - claude CLI spawn can take a few seconds
    rt.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(15),
            generate_session_title_async(observations),
        )
        .await
        .map_err(|_| MemError::Other("Title generation timed out after 15s".to_string()))?
    })
}

/// Generate a concise session title using AI
async fn generate_session_title_async(observations: &[&Entry]) -> Result<String, MemError> {
    use cas_runtime::tracing::claude_wrapper::traced_prompt;
    use cas_claude::QueryOptions;

    if observations.is_empty() {
        return Ok("Empty session".to_string());
    }

    // Build a brief summary of what happened
    let obs_text: String = observations
        .iter()
        .take(20) // Limit to key observations
        .map(|e| {
            let tool = e.source_tool.as_deref().unwrap_or("?");
            let content = truncate_display(&e.content, 100);
            format!("- [{tool}] {content}")
        })
        .collect::<Vec<_>>()
        .join("\n");

    let prompt_text = format!(
        r#"Generate a 5-8 word title summarizing this coding session.

## Session Activity
{obs_text}

## Examples of good titles:
- "Implemented user authentication flow"
- "Fixed payment processing bug"
- "Refactored database queries for performance"
- "Added dark mode support"
- "Set up CI/CD pipeline"

Respond with ONLY the title, no quotes or punctuation at the end."#
    );

    let result = traced_prompt(
        &prompt_text,
        QueryOptions::new()
            .model("claude-opus-5-5")
            .max_turns(1)
            .extra_arg("--effort")
            .extra_arg("low"),
        "session_title",
    )
    .await
    .map_err(|e| MemError::Other(format!("Title generation failed: {e}")))?;

    let title = result.text().trim().to_string();

    // Clean up the title - remove quotes if present
    let title = title.trim_matches('"').trim_matches('\'').to_string();

    // Ensure reasonable length
    if title.chars().count() > 100 {
        Ok(title.chars().take(100).collect())
    } else if title.is_empty() {
        Ok("Coding session".to_string())
    } else {
        Ok(title)
    }
}

/// Extract learnings from transcript (synchronous wrapper with timeout)
pub(crate) fn extract_learnings_sync(
    transcript_path: &str,
    file_paths: &[String],
) -> Result<Vec<ExtractedLearning>, MemError> {
    use std::time::Duration;
    use tokio::runtime::Runtime;

    let rt =
        Runtime::new().map_err(|e| MemError::Other(format!("Failed to create runtime: {e}")))?;

    // 5 second timeout to prevent blocking the hook for too long
    rt.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(5),
            extract_learnings_async(transcript_path, file_paths),
        )
        .await
        .map_err(|_| MemError::Other("Learning extraction timed out after 5s".to_string()))?
    })
}

/// Extract learnings from transcript using AI
///
/// Reads the transcript, sends it to the model to identify project conventions
/// that the user taught Claude during the session.
async fn extract_learnings_async(
    transcript_path: &str,
    file_paths: &[String],
) -> Result<Vec<ExtractedLearning>, MemError> {
    use cas_runtime::tracing::claude_wrapper::traced_prompt;
    use cas_claude::QueryOptions;

    // Read the transcript file
    let transcript = std::fs::read_to_string(transcript_path)
        .map_err(|e| MemError::Other(format!("Failed to read transcript: {e}")))?;

    // Skip if transcript is too short (likely no meaningful interaction)
    if transcript.len() < 500 {
        return Ok(vec![]);
    }

    // Truncate transcript if too long (keep last 50k chars - most recent context)
    // Find a valid char boundary to avoid slicing in the middle of multi-byte UTF-8 chars
    let transcript_excerpt = if transcript.len() > 50000 {
        let mut start = transcript.len() - 50000;
        // Walk forward to find a valid UTF-8 char boundary
        while start < transcript.len() && !transcript.is_char_boundary(start) {
            start += 1;
        }
        &transcript[start..]
    } else {
        &transcript
    };

    // Build file context from observed paths
    let file_context = if file_paths.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n## Files Modified This Session\n{}",
            file_paths
                .iter()
                .take(20)
                .map(|p| format!("- {p}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    };

    let prompt_text = format!(
        r#"Analyze this Claude Code session transcript and extract project-specific rules or conventions that the USER TAUGHT Claude.

## What to Look For
- User corrections: "No, don't do X, instead do Y"
- User preferences: "Always use X pattern", "Never import from Y"
- API corrections: "That function doesn't exist, use Z instead"
- Framework conventions: "In this project we use X for Y"
- Style rules: "We don't use useEffect here", "Always use generated types"

## What to IGNORE
- General programming knowledge (not project-specific)
- Claude's own discoveries without user confirmation
- One-off fixes that aren't conventions
- Debugging steps

## Transcript
{transcript_excerpt}
{file_context}

## Task
Extract 0-5 project-specific rules the user taught. For each, include:
- content: The rule in imperative form ("Use X", "Never Y", "Always Z")
- path_pattern: Glob pattern for files this applies to (e.g., "**/*.tsx", "lib/**/*.ex") or null if global
- confidence: 0.7-1.0 based on how explicit the user was
- tags: Relevant tags like ["react", "elixir", "testing"]

Respond with JSON array only, no markdown:
[{{"content": "...", "path_pattern": "...", "confidence": 0.9, "tags": ["..."]}}]

If no clear learnings found, respond with: []"#
    );

    let result = traced_prompt(
        &prompt_text,
        QueryOptions::new()
            .model("claude-opus-5-5")
            .max_turns(1)
            .extra_arg("--effort")
            .extra_arg("low"),
        "learning_extraction",
    )
    .await
    .map_err(|e| MemError::Other(format!("Learning extraction failed: {e}")))?;

    let response_text = result.text();

    // Parse JSON response
    let json_str = response_text
        .find('[')
        .and_then(|start| {
            response_text
                .rfind(']')
                .map(|end| &response_text[start..=end])
        })
        .unwrap_or("[]");

    let learnings: Vec<ExtractedLearning> = serde_json::from_str(json_str)
        .map_err(|e| MemError::Parse(format!("Failed to parse learnings: {e}")))?;

    // Filter out low-confidence learnings
    Ok(learnings
        .into_iter()
        .filter(|l| l.confidence >= 0.7)
        .collect())
}
