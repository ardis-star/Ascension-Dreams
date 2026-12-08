use crate::{
    db::{suggested_agent_name, Database, WorkspaceSnapshot, AGENT_PRESETS},
    injector::{self, SkillEntry},
    manager,
    memory::{self, WorkspaceScan},
    router::{self, ChatMessage, ModelCatalog, ProviderDetection, ProviderRouter},
    watchdog,
    worker::{self, validate_relative_path},
};
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashSet, fs, path::Path, process::{Child, Command, Stdio}, sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex}};
use tauri::{AppHandle, Emitter, State};

static PTT: Mutex<Option<PttRecording>> = Mutex::new(None);

#[derive(Debug)]
struct PttRecording {
    child: Child,
    path: String,
}

fn recorder_program() -> Option<(&'static str, Vec<&'static str>)> {
    if Command::new("pw-record").arg("--version").output().is_ok() {
        return Some(("pw-record", vec!["--format=s16", "--rate=16000", "--channels=1"]));
    }
    if Command::new("arecord").arg("--version").output().is_ok() {
        return Some(("arecord", vec!["-f", "S16_LE", "-r", "16000", "-c", "1"]));
    }
    None
}

pub struct AppState {
    pub db: Database,
    pub router: ProviderRouter,
    pub tts: Arc<Mutex<Option<Child>>>,
    pub manager_cancel: Arc<AtomicBool>,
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
pub fn update_ai_identity(app: AppHandle, state: State<'_, AppState>, id: String, display_name: Option<String>, avatar_data: Option<String>) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.update_ai_identity(
        &id,
        display_name.as_deref(),
        avatar_data.as_deref(),
    ).map_err(|error| format!("Update AI identity: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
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

#[derive(Debug, Deserialize)]
pub struct WorkspaceMemoryInput {
    #[serde(default)]
    pub workspace_path: String,
    #[serde(default)]
    pub project_name: String,
    #[serde(default)]
    pub project_summary: String,
    #[serde(default)]
    pub hard_guardrails: String,
}

#[derive(Debug, Deserialize)]
pub struct SharedTodoInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub workspace_path: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub assigned_team: String,
    #[serde(default)]
    pub assigned_ai_id: Option<String>,
    #[serde(default)]
    pub priority: i64,
    #[serde(default)]
    pub complexity: String,
    #[serde(default)]
    pub target_files: Vec<String>,
    #[serde(default)]
    pub verification_cmd: String,
}

#[derive(Debug, Deserialize)]
pub struct SharedTodoPatchInput {
    pub id: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub priority: Option<i64>,
    #[serde(default)]
    pub assigned_team: Option<String>,
    #[serde(default)]
    pub assigned_ai_id: Option<String>,
    #[serde(default)]
    pub complexity: Option<String>,
    #[serde(default)]
    pub verification_cmd: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TeamProfileInput {
    pub team_id: String,
    #[serde(default)]
    pub role_mission: String,
    #[serde(default)]
    pub system_persona: String,
    #[serde(default)]
    pub guardrail_rules: String,
    #[serde(default)]
    pub allowed_capabilities: Vec<String>,
    #[serde(default)]
    pub preferred_tier: String,
}

#[derive(Debug, Deserialize)]
pub struct InjectionInput {
    #[serde(default)]
    pub id: Option<String>,
    pub scope: String,
    #[serde(default)]
    pub target_id: String,
    pub title: String,
    pub content: String,
    #[serde(default = "default_injection_priority")]
    pub priority: i64,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
pub struct HddInput {
    pub category: String,
    pub key: String,
    pub content: String,
    #[serde(default = "default_importance")]
    pub importance: i64,
}

fn default_injection_priority() -> i64 { 50 }
fn default_importance() -> i64 { 3 }
fn default_true() -> bool { true }

fn active_workspace(db: &Database) -> Result<String, String> {
    db.snapshot().map(|snapshot| snapshot.project_path).map_err(|error| format!("SQLite snapshot: {error:#}"))
}

#[tauri::command]
pub fn scan_workspace_brain(state: State<'_, AppState>) -> Result<WorkspaceScan, String> {
    let workspace = active_workspace(&state.db)?;
    memory::scan_workspace_brain(&workspace).map_err(|error| format!("Scan repo: {error:#}"))
}

#[tauri::command]
pub fn scan_and_store_workspace_brain(app: AppHandle, state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let workspace = active_workspace(&state.db)?;
    let before = mutation_marker(&state.db)?;
    let scan = memory::scan_and_store(&state.db, &workspace).map_err(|error| format!("Scan repo: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(scan.build_commands.into_iter().chain(scan.test_commands).collect())
}

#[tauri::command]
pub fn save_workspace_memory(app: AppHandle, state: State<'_, AppState>, input: WorkspaceMemoryInput) -> Result<(), String> {
    let workspace = if input.workspace_path.trim().is_empty() { active_workspace(&state.db)? } else { input.workspace_path };
    let before = mutation_marker(&state.db)?;
    state.db
        .save_workspace_memory(&workspace, &input.project_name, &input.project_summary, &input.hard_guardrails)
        .map_err(|error| format!("Save project brain: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn save_shared_todo(app: AppHandle, state: State<'_, AppState>, input: SharedTodoInput) -> Result<String, String> {
    let workspace = if input.workspace_path.trim().is_empty() { active_workspace(&state.db)? } else { input.workspace_path };
    let before = mutation_marker(&state.db)?;
    let priority = if input.priority == 0 { 3 } else { input.priority };
    let complexity = if input.complexity.trim().is_empty() { "medium".to_owned() } else { input.complexity };
    let id = state.db.shared_todo_create(&memory::NewTodo {
        id: input.id,
        workspace_path: workspace,
        title: input.title,
        description: input.description,
        assigned_team: input.assigned_team,
        assigned_ai_id: input.assigned_ai_id,
        priority,
        complexity,
        target_files: input.target_files,
        verification_cmd: input.verification_cmd,
        created_by: "user".to_owned(),
    }).map_err(|error| format!("Save TODO: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(id)
}

#[tauri::command]
pub fn update_shared_todo(app: AppHandle, state: State<'_, AppState>, input: SharedTodoPatchInput) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.shared_todo_update(&input.id, &memory::TodoPatch {
        status: input.status,
        priority: input.priority,
        assigned_team: input.assigned_team,
        assigned_ai_id: input.assigned_ai_id.map(Some),
        complexity: input.complexity,
        verification_cmd: input.verification_cmd,
        ..memory::TodoPatch::default()
    }).map_err(|error| format!("Update TODO: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn delete_shared_todo(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.shared_todo_delete(&id).map_err(|error| format!("Delete TODO: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn escalate_shared_todo(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<String, String> {
    let before = mutation_marker(&state.db)?;
    let escalation = watchdog::escalate_todo(&state.db, &id, "Manual escalation from the brain view")
        .map_err(|error| format!("Escalate TODO: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(if escalation.escalated {
        format!("Escalated to a {} slot.", escalation.tier)
    } else {
        format!("Not escalated: {}", escalation.reason)
    })
}

#[tauri::command]
pub fn save_team_profile(app: AppHandle, state: State<'_, AppState>, input: TeamProfileInput) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.save_team_profile(
        &input.team_id,
        &input.role_mission,
        &input.system_persona,
        &input.guardrail_rules,
        &input.allowed_capabilities,
        &input.preferred_tier,
    ).map_err(|error| format!("Save team brain: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn save_injection(app: AppHandle, state: State<'_, AppState>, input: InjectionInput) -> Result<String, String> {
    let before = mutation_marker(&state.db)?;
    let id = state.db.save_prompt_injection(
        input.id.as_deref(),
        &input.scope,
        &input.target_id,
        &input.title,
        &input.content,
        input.priority,
        input.enabled,
    ).map_err(|error| format!("Save injection: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(id)
}

#[tauri::command]
pub fn set_injection_enabled(app: AppHandle, state: State<'_, AppState>, id: String, enabled: bool) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.set_prompt_injection_enabled(&id, enabled).map_err(|error| format!("Toggle injection: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn delete_injection(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.delete_prompt_injection(&id).map_err(|error| format!("Delete injection: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn set_skill_pinned(app: AppHandle, state: State<'_, AppState>, path: String, pinned: bool) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.set_skill_pinned(&path, pinned).map_err(|error| format!("Pin skill: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn scan_skills(state: State<'_, AppState>) -> Result<Vec<SkillEntry>, String> {
    let workspace = active_workspace(&state.db)?;
    let pinned = state.db.pinned_skills().map_err(|error| format!("Read pinned skills: {error:#}"))?;
    Ok(injector::discover_skills(&workspace, &pinned))
}

#[tauri::command]
pub fn set_ai_tier(app: AppHandle, state: State<'_, AppState>, id: String, tier: String) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.set_ai_capability_tier(&id, &tier).map_err(|error| format!("Save AI tier: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn fleet_action(app: AppHandle, state: State<'_, AppState>, action: String, ai_id: String, team: String) -> Result<String, String> {
    let before = mutation_marker(&state.db)?;
    let result = match action.as_str() {
        "assign" => state.db.promote_slot(&ai_id, &team)
            .map(|agent| format!("{} is now in {}", agent.name, agent.team))
            .map_err(|error| format!("Assign AI: {error:#}")),
        "wake_standby" => {
            watchdog::wake_standby(&state.db, &team, 1)
                .map(|agents| format!("Woke {} standby AI(s) into {}", agents.len(), team))
                .map_err(|error| format!("Wake standby: {error:#}"))
        }
        "pause" => state.db.set_slot_paused(&ai_id, true)
            .map(|_| "AI paused.".to_owned())
            .map_err(|error| format!("Pause AI: {error:#}")),
        "resume" => state.db.set_slot_paused(&ai_id, false)
            .map(|_| "AI resumed.".to_owned())
            .map_err(|error| format!("Resume AI: {error:#}")),
        "clear_cooldown" => state.db.clear_slot_cooldown(&ai_id)
            .map(|_| "Cooldown cleared.".to_owned())
            .map_err(|error| format!("Clear cooldown: {error:#}")),
        other => Err(format!("Unknown fleet action '{other}'")),
    };
    let result = result?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(result)
}

#[tauri::command]
pub fn set_manager_slot(app: AppHandle, state: State<'_, AppState>, ai_id: String, display_name: String) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.save_manager_settings(&ai_id, &display_name).map_err(|error| format!("Save Manager slot: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub async fn send_manager_message(
    app: AppHandle,
    state: State<'_, AppState>,
    message: String,
    session_id: Option<String>,
) -> Result<String, String> {
    let before = mutation_marker(&state.db)?;
    let session = session_id.filter(|value| !value.trim().is_empty()).unwrap_or_else(|| "default".to_owned());
    state.manager_cancel.store(false, Ordering::SeqCst);
    let cancel = state.manager_cancel.clone();
    let result = manager::send_manager_message(state.db.clone(), state.router.clone(), &message, &session, cancel).await;
    state.manager_cancel.store(false, Ordering::SeqCst);
    emit_snapshot_if_mutated(&app, &state.db, before);
    match result {
        Ok(turn) => Ok(turn.reply),
        Err(error) => Err(format!("Manager: {error:#}")),
    }
}

#[tauri::command]
pub fn stop_manager_turn(state: State<'_, AppState>) -> Result<(), String> {
    state.manager_cancel.store(true, Ordering::SeqCst);
    Ok(())
}

#[tauri::command]
pub fn get_manager_chat_messages(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<Vec<manager::ManagerChatMessage>, String> {
    state.db
        .manager_chat_messages(&session_id, 300)
        .map_err(|error| format!("Manager chat: {error:#}"))
}

#[tauri::command]
pub fn create_manager_chat_session(
    app: AppHandle,
    state: State<'_, AppState>,
    title: Option<String>,
) -> Result<String, String> {
    let before = mutation_marker(&state.db)?;
    let id = state
        .db
        .manager_chat_session_create(title.as_deref().unwrap_or("New chat"))
        .map_err(|error| format!("Create chat session: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(id)
}

#[tauri::command]
pub fn rename_manager_chat_session(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    title: String,
) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state
        .db
        .manager_chat_session_rename(&id, &title)
        .map_err(|error| format!("Rename chat session: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn delete_manager_chat_message(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state
        .db
        .manager_chat_message_delete(&id)
        .map_err(|error| format!("Delete chat message: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn delete_manager_chat_session(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state
        .db
        .manager_chat_session_delete(&id)
        .map_err(|error| format!("Delete chat session: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn clear_manager_chat_session(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state
        .db
        .manager_chat_session_clear(&id)
        .map_err(|error| format!("Clear chat session: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct MeetingIdArgs {
    pub id: String,
}

#[tauri::command]
pub fn complete_meeting(
    app: AppHandle,
    state: State<'_, AppState>,
    args: MeetingIdArgs,
) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state
        .db
        .complete_meeting(&args.id)
        .map_err(|error| format!("Complete meeting: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn leave_meeting(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state
        .db
        .leave_meeting(&id)
        .map_err(|error| format!("Leave meeting: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn save_hdd_entry(app: AppHandle, state: State<'_, AppState>, input: HddInput) -> Result<String, String> {
    let before = mutation_marker(&state.db)?;
    let id = state.db.hdd_upsert(&input.category, &input.key, &input.content, input.importance)
        .map_err(|error| format!("Save HDD: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(id)
}

#[tauri::command]
pub fn delete_hdd_entry(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.hdd_delete(&id).map_err(|error| format!("Delete HDD: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
}

#[tauri::command]
pub fn clear_manager_chat(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let before = mutation_marker(&state.db)?;
    state.db.lock().map_err(|error| format!("SQLite lock: {error:#}"))?
        .execute("DELETE FROM manager_chat_messages", [])
        .map_err(|error| format!("Clear Manager chat: {error:#}"))?;
    emit_snapshot_if_mutated(&app, &state.db, before);
    Ok(())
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

#[tauri::command]
pub async fn start_ptt_recording(app: AppHandle, state: State<'_, AppState>) -> Result<String, String> {
    // Push-to-talk always interrupts any in-flight spoken reply first.
    kill_tts(&state.tts);
    let mut guard = PTT.lock().map_err(|e| e.to_string())?;
    if guard.is_some() {
        return Err("recording already active".to_owned());
    }
    let (program, args) = recorder_program().ok_or_else(|| "no microphone recorder found (pw-record/arecord)".to_owned())?;
    let path = std::env::temp_dir().join(format!("ascension-ptt-{}.wav", uuid::Uuid::new_v4()));
    let path_str = path.to_string_lossy().to_string();
    let mut cmd = Command::new(program);
    for a in args { cmd.arg(a); }
    // pw-record writes WAV when given .wav extension; arecord needs format flags already.
    cmd.arg(&path_str).stdout(Stdio::null()).stderr(Stdio::null());
    let child = cmd.spawn().map_err(|e| e.to_string())?;
    *guard = Some(PttRecording { child, path: path_str.clone() });
    let _ = app;
    Ok(path_str)
}

#[tauri::command]
pub async fn stop_ptt_and_transcribe(state: State<'_, AppState>) -> Result<String, String> {
    let rec = {
        let mut guard = PTT.lock().map_err(|e| e.to_string())?;
        guard.take()
    };
    let rec = rec.ok_or_else(|| "no active recording".to_owned())?;
    let mut child = rec.child;
    let pid = child.id();
    if pid != 0 {
        let _ = Command::new("kill").arg("-INT").arg(pid.to_string()).status();
    }
    let _ = child.wait();
    // Give the recorder a moment to flush the WAV header.
    std::thread::sleep(std::time::Duration::from_millis(120));
    let bytes = fs::read(&rec.path).map_err(|e| e.to_string())?;
    let _ = fs::remove_file(&rec.path);
    if bytes.len() < 44 { return Err("recording too short or failed".to_owned()); }

    let key_id = state.db.first_enabled_key_id("Groq").map_err(|e| e.to_string())?
        .ok_or_else(|| "no enabled Groq key".to_owned())?;
    let cred = state.db.credential_by_id(&key_id).map_err(|e| e.to_string())?;
    let material = cred.secret.clone();

    let part = reqwest::multipart::Part::bytes(bytes)
        .file_name("audio.wav")
        .mime_str("audio/wav")
        .map_err(|e| e.to_string())?;
    let form = reqwest::multipart::Form::new()
        .part("file", part)
        .text("model", "whisper-large-v3-turbo");
    let client = reqwest::Client::new();
    let resp = client
        .post("https://api.groq.com/openai/v1/audio/transcriptions")
        .bearer_auth(material)
        .multipart(form)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("groq transcription failed: {status} {body}"));
    }
    let json: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    Ok(json.get("text").and_then(|v| v.as_str()).unwrap_or("").to_owned())
}

#[tauri::command]
pub fn stop_ptt_recording() -> Result<(), String> {
    let rec = {
        let mut guard = PTT.lock().map_err(|e| e.to_string())?;
        guard.take()
    };
    if let Some(mut rec) = rec {
        let pid = rec.child.id();
        if pid != 0 {
            let _ = Command::new("kill").arg("-INT").arg(pid.to_string()).status();
        }
        let _ = rec.child.wait();
        let _ = fs::remove_file(&rec.path);
    }
    Ok(())
}

#[tauri::command]
pub async fn speak_text(text: String) -> Result<(), String> {
    if text.trim().is_empty() { return Ok(()); }
    // Try Piper first.
    if Command::new("piper").arg("--version").output().is_ok() {
        let model = find_piper_model();
        if let Some(model) = model {
            let tmp = std::env::temp_dir().join(format!("ascension-tts-{}.wav", uuid::Uuid::new_v4()));
            let status = Command::new("piper")
                .arg("-m").arg(&model)
                .arg("-f").arg(&tmp)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .and_then(|mut c| {
                    use std::io::Write;
                    if let Some(mut stdin) = c.stdin.take() { let _ = stdin.write_all(text.as_bytes()); let _ = stdin.flush(); }
                    c.wait()
                });
            if status.map(|s| s.success()).unwrap_or(false) && tmp.exists() {
                play_wav(&tmp);
                let _ = fs::remove_file(&tmp);
                return Ok(());
            }
            let _ = fs::remove_file(&tmp);
        }
    }
    // Fallback to espeak-ng.
    if Command::new("espeak-ng").arg("--version").output().is_ok() {
        let tmp = std::env::temp_dir().join(format!("ascension-tts-{}.wav", uuid::Uuid::new_v4()));
        let status = Command::new("espeak-ng")
            .arg("-w").arg(&tmp)
            .arg(text.as_str())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if status.map(|s| s.success()).unwrap_or(false) && tmp.exists() {
            play_wav(&tmp);
            let _ = fs::remove_file(&tmp);
            return Ok(());
        }
        let _ = fs::remove_file(&tmp);
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct ManagerCallTurnArgs {
    pub meeting_id: String,
    pub user_text: String,
    #[serde(default = "default_turn_kind")]
    pub turn_kind: String,
    #[serde(default)]
    pub spec: String,
}

fn default_turn_kind() -> String { "text".to_owned() }

#[tauri::command]
pub async fn manager_call_turn(
    state: State<'_, AppState>,
    args: ManagerCallTurnArgs,
) -> Result<Value, String> {
    let turn = state
        .db
        .manager_call_turn(&args.meeting_id, &args.user_text, &args.turn_kind, &args.spec)
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!({
        "speaker": turn.speaker,
        "reply_text": turn.reply_text,
        "text": turn.reply_text,
        "updated_spec": turn.updated_spec,
        "meeting_id": args.meeting_id,
    }))
}

fn find_piper_model() -> Option<String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut roots = vec![String::from("/usr/share/piper"), String::from("/usr/local/share/piper")];
    if !home.trim().is_empty() {
        roots.insert(0, format!("{home}/.local/share/piper"));
    }
    for root in roots {
        if let Ok(entries) = std::fs::read_dir(&root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("onnx") {
                    return Some(path.to_string_lossy().to_string());
                }
                // one level deeper
                if path.is_dir() {
                    if let Ok(sub) = std::fs::read_dir(&path) {
                        for e in sub.flatten() {
                            let p = e.path();
                            if p.extension().and_then(|x| x.to_str()) == Some("onnx") {
                                return Some(p.to_string_lossy().to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

fn play_wav(path: &std::path::Path) {
    for player in ["pw-play", "paplay", "aplay"] {
        if Command::new(player).arg(path).status().map(|s| s.success()).unwrap_or(false) {
            return;
        }
    }
}

fn player_program() -> Option<&'static str> {
    for player in ["pw-play", "paplay", "aplay"] {
        if Command::new(player).arg("--version").output().is_ok() {
            return Some(player);
        }
    }
    None
}

/// Distinct native voice profile per seated role: (pitch 0-99, speed wpm).
fn role_voice(speaker: &str) -> (u32, u32) {
    match speaker.to_ascii_lowercase().as_str() {
        "plan" => (55, 165),
        "dev" => (35, 175),
        "marketing" => (60, 160),
        "qa" => (50, 155),
        "red" => (25, 150),
        "blue" => (65, 170),
        _ => (45, 160),
    }
}

fn clean_speech_text(text: &str) -> String {
    let stripped: String = text
        .chars()
        .map(|character| match character {
            '*' | '#' | '`' | '_' | '~' | '>' => ' ',
            '\n' | '\r' | '\t' => ' ',
            other => other,
        })
        .collect();
    let collapsed = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(1200).collect()
}

fn kill_tts(slot: &Mutex<Option<Child>>) {
    if let Ok(mut guard) = slot.lock() {
        if let Some(mut child) = guard.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn emit_speaking(app: &AppHandle, speaker: &str, speaking: bool) {
    let _ = app.emit("call_speaker_changed", json!({ "speaker": speaker, "speaking": speaking }));
}

/// Wait for the stored child to finish without holding the lock, so an
/// `End Call` or `Push to Talk` interrupt can take and kill it at any time.
fn wait_for_playback(slot: &Arc<Mutex<Option<Child>>>) {
    loop {
        std::thread::sleep(std::time::Duration::from_millis(60));
        let mut guard = match slot.lock() { Ok(guard) => guard, Err(_) => return };
        match guard.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(Some(_)) => { *guard = None; return; }
                Ok(None) => {}
                Err(_) => { *guard = None; return; }
            },
            None => return,
        }
    }
}

fn play_espeak(app: &AppHandle, slot: &Arc<Mutex<Option<Child>>>, text: &str, speaker: &str, player: &str) -> bool {
    let (pitch, _speed) = role_voice(speaker);
    let mut espeak = match Command::new("espeak-ng")
        .args(["-v", "en-us", "-s", "165", "-p", &pitch.to_string(), "--stdout"])
        .arg(text)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };
    let stdout = match espeak.stdout.take() {
        Some(stdout) => stdout,
        None => { let _ = espeak.wait(); return false; }
    };
    let mut command = Command::new(player);
    if player != "aplay" {
        command.arg("-");
    }
    let child = match command.stdin(Stdio::from(stdout)).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        Ok(child) => child,
        Err(_) => { let _ = espeak.kill(); let _ = espeak.wait(); return false; }
    };
    if let Ok(mut guard) = slot.lock() { *guard = Some(child); }
    emit_speaking(app, speaker, true);
    wait_for_playback(slot);
    emit_speaking(app, speaker, false);
    let _ = espeak.wait();
    true
}

fn play_call_voice(app: AppHandle, slot: Arc<Mutex<Option<Child>>>, text: String, speaker: String) {
    let Some(player) = player_program() else {
        emit_speaking(&app, &speaker, false);
        return;
    };
    let started = if Command::new("piper").arg("--version").output().is_ok() {
        match find_piper_model() {
            Some(model) => {
                let tmp = std::env::temp_dir().join(format!("ascension-call-{}.wav", uuid::Uuid::new_v4()));
                let generated = Command::new("piper")
                    .arg("-m").arg(&model)
                    .arg("-f").arg(&tmp)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .and_then(|mut child| {
                        use std::io::Write;
                        if let Some(mut stdin) = child.stdin.take() {
                            let _ = stdin.write_all(text.as_bytes());
                            let _ = stdin.flush();
                        }
                        child.wait()
                    });
                let ok = generated.map(|status| status.success()).unwrap_or(false) && tmp.exists();
                if ok {
                    match Command::new(player).arg(&tmp).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
                        Ok(child) => {
                            if let Ok(mut guard) = slot.lock() { *guard = Some(child); }
                            emit_speaking(&app, &speaker, true);
                            wait_for_playback(&slot);
                            let _ = fs::remove_file(&tmp);
                            true
                        }
                        Err(_) => { let _ = fs::remove_file(&tmp); false }
                    }
                } else {
                    let _ = fs::remove_file(&tmp);
                    false
                }
            }
            None => false,
        }
    } else {
        false
    };
    if !started {
        play_espeak(&app, &slot, &text, &speaker, player);
    }
    emit_speaking(&app, &speaker, false);
}

/// Synthesize and play a boardroom reply natively on Linux. The active player
/// child is stored in `AppState` so End Call / Push to Talk kills it instantly.
#[tauri::command]
pub fn speak_call_turn(
    app: AppHandle,
    state: State<'_, AppState>,
    text: String,
    speaker: Option<String>,
) -> Result<(), String> {
    let clean = clean_speech_text(&text);
    if clean.trim().is_empty() {
        return Ok(());
    }
    let speaker = speaker.filter(|value| !value.trim().is_empty()).unwrap_or_else(|| "Manager".to_owned());
    kill_tts(&state.tts);
    let slot = state.tts.clone();
    std::thread::spawn(move || play_call_voice(app, slot, clean, speaker));
    Ok(())
}

#[tauri::command]
pub fn stop_tts_playback(state: State<'_, AppState>) -> Result<(), String> {
    kill_tts(&state.tts);
    Ok(())
}
