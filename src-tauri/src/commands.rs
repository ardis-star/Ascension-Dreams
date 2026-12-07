use crate::{
    db::{suggested_agent_name, Database, WorkspaceSnapshot, AGENT_PRESETS},
    router::{self, ChatMessage, ModelCatalog, ProviderDetection, ProviderRouter},
    worker::{self, validate_relative_path},
};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::{collections::HashSet, fs, path::Path};
use tauri::{AppHandle, Emitter, State};

pub struct AppState {
    pub db: Database,
    pub router: ProviderRouter,
}

#[derive(Debug, Deserialize)]
pub struct ProfileInput {
    pub username: String,
    #[serde(default = "founder_title")]
    pub title: String,
    #[serde(default)]
    pub pin: Option<String>,
    #[serde(default)]
    pub clear_pin: bool,
}

fn founder_title() -> String { "Founder".to_owned() }

#[derive(Debug, Deserialize)]
pub struct ProjectInput {
    pub path: String,
    #[serde(default)]
    pub target_url: String,
}

#[derive(Debug, Deserialize)]
pub struct AddAgentInput {
    #[serde(default)]
    pub name: String,
    pub role: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    pub api_key: String,
}

#[derive(Debug, Deserialize)]
pub struct AiUnitUpdateInput {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub team: Option<String>,
    #[serde(default)]
    pub primary_model: Option<String>,
    #[serde(default)]
    pub fallback_model: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct ModelRequest {
    pub api_key: String,
    #[serde(default)]
    pub provider: String,
}

#[derive(Debug, Deserialize)]
pub struct TaskInput {
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub stage: String,
    #[serde(default)]
    pub priority: String,
    #[serde(default)]
    pub assignee_id: Option<String>,
    #[serde(default)]
    pub allowed_files: Vec<String>,
}

#[tauri::command]
pub fn get_snapshot(state: State<'_, AppState>) -> Result<WorkspaceSnapshot, String> {
    state.db.snapshot().map_err(|error| format!("SQLite snapshot: {error:#}"))
}

#[tauri::command]
pub fn save_profile(app: AppHandle, state: State<'_, AppState>, input: ProfileInput) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.save_user_account(
        &input.username,
        &input.title,
        input.pin.as_deref().filter(|pin| !pin.is_empty()),
        input.clear_pin,
    ).map_err(|error| format!("Profile save: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn reset_profile(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.reset_user_account().map_err(|error| format!("Profile reset: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub async fn choose_project_folder(app: AppHandle) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let selected = tokio::task::spawn_blocking(move || app.dialog().file().blocking_pick_folder())
        .await.map_err(|error| error.to_string())?;
    match selected {
        Some(path) => path.into_path().map(|path| Some(path.to_string_lossy().into_owned())).map_err(|error| error.to_string()),
        None => Ok(None),
    }
}

#[tauri::command]
pub fn set_project(app: AppHandle, state: State<'_, AppState>, input: ProjectInput) -> Result<(), String> {
    let entered = input.path.trim();
    if entered.is_empty() { return Err("Choose a project directory".to_owned()); }
    let canonical = fs::canonicalize(entered).map_err(|error| format!("Project path: {error}"))?;
    if !canonical.is_dir() { return Err("Project path must be a directory".to_owned()); }
    if canonical.parent().is_none() { return Err("Filesystem root cannot be used as a project".to_owned()); }
    let target = input.target_url.trim();
    let before = mutation_marker(&state.db)?;
    state.db.set_project(&canonical.to_string_lossy(), target).map_err(|error| format!("Save project: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn set_running(app: AppHandle, state: State<'_, AppState>, running: bool) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.set_running(running).map_err(|error| format!("Worker state: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn detect_provider(api_key: String) -> Option<ProviderDetection> {
    router::detect_provider(&api_key)
}

#[tauri::command]
pub async fn fetch_models(input: ModelRequest) -> ModelCatalog {
    let detected = router::detect_provider(&input.api_key).map(|detection| detection.provider).unwrap_or_default();
    let provider = if input.provider.trim().is_empty() { detected } else { input.provider.trim().to_owned() };
    router::fetch_models(&input.api_key, &provider).await
}

#[tauri::command]
pub fn bulk_import_keys(app: AppHandle, state: State<'_, AppState>, raw_text: String) -> Result<String, String> {
    let before = mutation_marker(&state.db)?;
    let report = state.db.bulk_import_keys(&raw_text)
        .map_err(|error| format!("Import API keys: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(format!(
        "Imported {} API key(s), skipped {} duplicate(s), and wired {} agent(s).",
        report.imported, report.duplicates, report.wired_agents,
    ))
}

#[tauri::command]
pub fn add_agent(app: AppHandle, state: State<'_, AppState>, input: AddAgentInput) -> Result<String, String> {
    if input.api_key.trim().len() < 8 { return Err("Paste a valid provider API key".to_owned()); }
    if AGENT_PRESETS.iter().all(|preset| preset.role != input.role) { return Err("Choose one of the supported role presets".to_owned()); }
    let detected = router::detect_provider(&input.api_key);
    let provider = if input.provider.trim().is_empty() || input.provider == "Auto" {
        detected.as_ref().map(|value| value.provider.clone()).ok_or_else(|| "Provider could not be detected; select one in Advanced".to_owned())?
    } else {
        input.provider.trim().to_owned()
    };
    if !router::supported_providers().iter().any(|candidate| *candidate == provider.as_str()) {
        return Err("Unsupported provider".to_owned());
    }
    let requested_model = input.model.trim();
    let model = if requested_model.is_empty()
        || requested_model == router::default_model(&provider)
        || router::is_deprecated_model(&provider, requested_model)
    {
        router::fallback_model_for_role(&provider, &input.role).to_owned()
    } else {
        requested_model.to_owned()
    };
    let name = if input.name.trim().is_empty() { suggested_agent_name(&input.role) } else { input.name.trim().to_owned() };
    let base_url = crate::db::provider_base_url(&provider);
    if base_url.is_empty() { return Err("Provider endpoint is not configured".to_owned()); }
    let before = mutation_marker(&state.db)?;
    let id = state.db.add_agent(&name, &input.role, &provider, &model, &base_url, input.api_key.trim())
        .map_err(|error| format!("Add agent: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(id)
}

#[tauri::command]
pub fn remove_agent(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.remove_agent(&id).map_err(|error| format!("Remove agent: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn save_agent_prompt(app: AppHandle, state: State<'_, AppState>, id: String, prompt: String) -> Result<(), String> {
    if prompt.chars().count() > 20_000 { return Err("Agent prompt exceeds 20,000 characters".to_owned()); }
    let before = mutation_marker(&state.db)?;
    state.db.set_agent_prompt(&id, &prompt).map_err(|error| format!("Save prompt: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub async fn test_agent(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<String, String> {
    let before = mutation_marker(&state.db)?;
    let result = state.router.test_agent(&id).await;
    emit_snapshot_if_mutated(&app, &state.db, before);
    match result {
        Ok(completion) => Ok(format!("{} / {} ms", completion.provider, completion.response_ms.round())),
        Err(error) => Err(format!("Agent test: {error:#}")),
    }
}

#[tauri::command]
pub fn update_ai_unit(app: AppHandle, state: State<'_, AppState>, input: AiUnitUpdateInput) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.update_ai_unit(
        &input.id,
        input.name.as_deref(),
        input.team.as_deref(),
        input.primary_model.as_deref(),
        input.fallback_model.as_deref(),
        input.enabled,
    ).map_err(|error| format!("Update AI unit: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub async fn test_ai_unit(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<String, String> {
    let before = mutation_marker(&state.db)?;
    let result = state.router.test_key(&id).await;
    emit_snapshot_if_mutated(&app, &state.db, before);
    match result {
        Ok(completion) => Ok(format!("{} / {} · {} ms", completion.provider, completion.model, completion.response_ms.round())),
        Err(error) => Err(format!("AI test: {error:#}")),
    }
}

#[tauri::command]
pub fn create_team(app: AppHandle, state: State<'_, AppState>, name: String, purpose: String) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.create_team(&name, &purpose).map_err(|error| format!("Create team: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn rename_team(app: AppHandle, state: State<'_, AppState>, old_name: String, new_name: String) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.rename_team(&old_name, &new_name).map_err(|error| format!("Rename team: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn create_task(app: AppHandle, state: State<'_, AppState>, input: TaskInput) -> Result<String, String> {
    let title = input.title.trim();
    let description = input.description.trim();
    if title.is_empty() { return Err("Task title is required".to_owned()); }
    let stage = if input.stage.trim().is_empty() { "plan" } else { input.stage.trim() };
    let priority = if input.priority.trim().is_empty() { "P2" } else { input.priority.trim() };
    let project_path = state.db.snapshot().map_err(|error| format!("SQLite snapshot: {error:#}"))?.project_path;
    let mut allowed_files = input.allowed_files.into_iter().map(|path| path.trim().to_owned()).filter(|path| !path.is_empty()).collect::<Vec<_>>();
    if allowed_files.is_empty() {
        allowed_files = infer_allowed_paths(&project_path, title, description).map_err(|error| format!("Infer safe task files: {error:#}"))?;
    }
    let mut unique = HashSet::new();
    allowed_files.retain(|path| unique.insert(path.clone()));
    if allowed_files.len() > 64 { return Err("A task can allow at most 64 paths".to_owned()); }
    for path in &allowed_files { validate_relative_path(path).map_err(|error| format!("Unsafe path: {error:#}"))?; }
    let before = mutation_marker(&state.db)?;
    let id = state.db.create_task(title, description, input.assignee_id.as_deref(), stage, priority, &allowed_files)
        .map_err(|error| format!("Create task: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(id)
}

#[tauri::command]
pub fn move_task(app: AppHandle, state: State<'_, AppState>, id: String, stage: String) -> Result<(), String> {
    if !["plan", "dev", "qa", "red-team", "blue-team", "shipped"].iter().any(|candidate| *candidate == stage.as_str()) {
        return Err("Invalid task stage".to_owned());
    }
    let before = mutation_marker(&state.db)?;
    state.db.move_task(&id, &stage).map_err(|error| format!("Move task: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn assign_task(app: AppHandle, state: State<'_, AppState>, task_id: String, assignee_id: Option<String>) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.assign_task(&task_id, assignee_id.as_deref()).map_err(|error| format!("Assign task: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn delete_task(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.delete_task(&id).map_err(|error| format!("Delete task: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn retry_task(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.retry_task(&id).map_err(|error| format!("Retry task: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub async fn send_ops_message(app: AppHandle, state: State<'_, AppState>, message: String, priority_interrupt: bool) -> Result<(), String> {
    let message = message.trim();
    if message.is_empty() { return Ok(()); }
    if message.chars().count() > 8000 { return Err("Message exceeds 8,000 characters".to_owned()); }
    if priority_interrupt {
        let before = mutation_marker(&state.db)?;
        state.db.append_priority_interrupt(message).map_err(|error| format!("Queue priority interrupt: {error:#}"))?;
        emit_snapshot_if_mutated(&app, &state.db, before);
        return Ok(());
    }

    let before = mutation_marker(&state.db)?;
    state.db.add_chat("ceo", message, false, "sent").map_err(|error| format!("Save message: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    let snapshot = state.db.snapshot().map_err(|error| format!("Read chat context: {error:#}"))?;
    let agent = snapshot.agents.iter().find(|agent| {
        agent.api_key_id.is_some() && (agent.role == "Ops Manager" || agent.name.to_ascii_lowercase().contains("ops manager"))
    }).cloned();
    let Some(agent) = agent else {
        let before = mutation_marker(&state.db)?;
        state.db.add_chat("system", "Add an Ops Manager role with an enabled API key to receive direct replies.", false, "system")
            .map_err(|error| format!("Save Ops Manager notice: {error:#}"))?;
        emit_snapshot_if_mutated(&app, &state.db, before);
        return Ok(());
    };
    let mut messages = vec![ChatMessage::text("system", agent.prompt.clone())];
    messages.extend(router::chat_context(&snapshot.chat));
    match worker::run_ops_manager(
        state.db.clone(),
        state.router.clone(),
        app.clone(),
        agent.clone(),
        messages,
        snapshot.project_path,
    ).await {
        Ok(reply) => {
            let before = mutation_marker(&state.db)?;
            state.db.add_chat("ops", &reply, false, "complete").map_err(|error| format!("Save Ops Manager reply: {error:#}"))?;
            let _ = state.db.add_memory(&agent.id, "", "chat", &reply);
            emit_snapshot_if_mutated(&app, &state.db, before);
            Ok(())
        }
        Err(error) => {
            let before = mutation_marker(&state.db)?;
            let _ = state.db.add_chat("system", &format!("Ops Manager request failed: {error:#}"), false, "error");
            emit_snapshot_if_mutated(&app, &state.db, before);
            Err(format!("Ops Manager request failed: {error:#}"))
        }
    }
}

fn mutation_marker(db: &Database) -> Result<i64, String> {
    db.mutation_marker().map_err(|error| format!("SQLite mutation marker: {error:#}"))
}

fn emit_snapshot_if_mutated(app: &AppHandle, db: &Database, before: i64) {
    if db.mutation_marker().map(|after| after != before).unwrap_or(false) {
        if let Ok(snapshot) = db.snapshot() {
            let _ = app.emit("workspace_updated", snapshot);
        }
    }
}

pub(crate) fn infer_allowed_paths(project_path: &str, title: &str, description: &str) -> Result<Vec<String>> {
    let root = Path::new(project_path);
    if !root.is_dir() { return Ok(Vec::new()); }
    let root = fs::canonicalize(root).context("canonicalize project directory")?;
    let mut explicit = Vec::new();
    for token in format!("{title} {description}").split_whitespace() {
        let candidate = token.trim_matches(|character: char| "`'\"()[]{}<>,;:!?".contains(character));
        if !candidate.contains('/') { continue; }
        if let Ok(relative) = validate_relative_path(candidate) {
            let target = root.join(&relative);
            if let Ok(metadata) = fs::symlink_metadata(&target) {
                if metadata.is_file() && !metadata.file_type().is_symlink() { explicit.push(relative); }
            }
        }
    }
    if !explicit.is_empty() {
        explicit.sort();
        explicit.dedup();
        return Ok(explicit.into_iter().take(12).collect());
    }
    let text = format!("{} {}", title.to_ascii_lowercase(), description.to_ascii_lowercase());
    let mut terms: HashSet<String> = text.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-')
        .filter(|term| term.len() >= 3 && !INFERENCE_STOP_WORDS.contains(term))
        .map(str::to_owned)
        .collect();
    let synonyms: &[(&[&str], &[&str])] = &[
        (&["ui", "frontend", "dashboard", "interface", "visual"], &["ui/index.html", "ui/styles.css", "ui/app.js", "ui/charts.js"]),
        (&["chart", "charts", "telemetry", "latency"], &["ui/charts.js", "src-tauri/src/db.rs", "src-tauri/src/router.rs"]),
        (&["account", "profile", "pin", "login"], &["src-tauri/src/db.rs", "src-tauri/src/commands.rs", "ui/app.js"]),
        (&["task", "assignment", "stage", "queue"], &["src-tauri/src/db.rs", "src-tauri/src/commands.rs", "ui/app.js"]),
        (&["agent", "provider", "model", "key"], &["src-tauri/src/db.rs", "src-tauri/src/router.rs", "ui/app.js"]),
        (&["worker", "run", "execution", "write"], &["src-tauri/src/worker.rs", "src-tauri/src/db.rs"]),
        (&["settings", "project", "folder"], &["src-tauri/src/commands.rs", "ui/app.js", "ui/index.html"]),
    ];
    let mut preferred = HashSet::new();
    for (trigger_terms, paths) in synonyms {
        if trigger_terms.iter().any(|trigger| terms.contains(*trigger)) {
            preferred.extend(paths.iter().map(|path| (*path).to_owned()));
        }
    }
    terms.retain(|term| term.len() >= 3);
    let mut ranked = Vec::<(usize, String)>::new();
    let mut visited = 0usize;
    let mut stack = vec![(root.clone(), 0usize)];
    while let Some((directory, depth)) = stack.pop() {
        if depth > 4 { continue; }
        let entries = match fs::read_dir(&directory) { Ok(entries) => entries, Err(_) => continue };
        for entry in entries.flatten() {
            visited += 1;
            if visited > 3000 { break; }
            let path = entry.path();
            let file_type = match entry.file_type() { Ok(file_type) => file_type, Err(_) => continue };
            if file_type.is_symlink() { continue; }
            let relative = match path.strip_prefix(&root) { Ok(value) => value.to_string_lossy().replace('\\', "/"), Err(_) => continue };
            if file_type.is_dir() {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if depth < 4 && !INFERENCE_SKIP_DIRS.iter().any(|blocked| *blocked == name.as_str()) { stack.push((path, depth + 1)); }
                continue;
            }
            if !file_type.is_file() || validate_relative_path(&relative).is_err() { continue; }
            let extension = path.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
            if !INFERENCE_EXTENSIONS.iter().any(|allowed| *allowed == extension.as_str()) { continue; }
            let lower = relative.to_ascii_lowercase();
            let mut score = if preferred.contains(&relative) { 12 } else { 0 };
            for term in &terms {
                if lower.contains(term) { score += if term.len() > 5 { 4 } else { 2 }; }
            }
            if score > 0 { ranked.push((score, relative)); }
        }
        if visited > 3000 { break; }
    }
    ranked.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    Ok(ranked.into_iter().take(12).map(|(_, path)| path).collect())
}

const INFERENCE_STOP_WORDS: &[&str] = &[
    "the", "and", "for", "with", "from", "that", "this", "into", "when", "where", "what", "which", "please", "make", "add", "new", "fix", "update", "change", "improve", "implement", "should", "could", "would", "will", "have", "has", "about", "under", "over", "task", "work", "file", "files", "code", "a", "an", "to", "of", "in", "on", "is", "it", "be", "as", "at", "by", "or", "if", "not", "we", "you", "our", "your",
];
const INFERENCE_SKIP_DIRS: &[&str] = &[
    ".git", "node_modules", "target", "vendor", ".venv", "venv", "dist", "build", ".next", "coverage", "out", "__pycache__", ".idea", ".vscode",
];
const INFERENCE_EXTENSIONS: &[&str] = &[
    "rs", "js", "mjs", "cjs", "ts", "tsx", "jsx", "html", "css", "json", "toml", "md", "sql", "py", "go", "java", "kt", "cs", "sh", "yml", "yaml",
];
