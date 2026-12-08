//! Shared workspace memory ("Project Brain"), the live company task board, and
//! the rolling inter-agent handoff feed.
//!
//! Every AI reads from the same ground truth so a downstream agent never
//! overwrites fresh work or repeats a solved problem. All access goes through
//! the existing single SQLite connection owned by [`crate::db::Database`].

use crate::db::Database;
use anyhow::{anyhow, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

pub const MAX_SUMMARY_CHARS: usize = 24_000;
pub const MAX_GUARDRAILS_CHARS: usize = 16_000;
pub const MAX_TODO_DESCRIPTION_CHARS: usize = 20_000;
pub const MAX_HANDOFF_ROWS: usize = 400;

pub const TODO_STATUSES: &[&str] = &["pending", "in_progress", "blocked", "review", "done", "failed"];
pub const TODO_COMPLEXITIES: &[&str] = &["small", "medium", "hard_bug"];
pub const HANDOFF_ACTIONS: &[&str] = &[
    "plan_created",
    "patch_applied",
    "build_passed",
    "build_failed",
    "audit_flagged",
    "git_rollback",
    "manager_directive",
];

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct WorkspaceMemory {
    pub workspace_path: String,
    pub project_name: String,
    pub project_summary: String,
    pub hard_guardrails: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SharedTodo {
    pub id: String,
    pub workspace_path: String,
    pub title: String,
    pub description: String,
    pub assigned_team: String,
    pub assigned_ai_id: Option<String>,
    pub status: String,
    pub priority: i64,
    pub complexity: String,
    pub target_files: Vec<String>,
    pub verification_cmd: String,
    pub attempt_count: i64,
    pub last_error: String,
    pub created_by: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HandoffEntry {
    pub id: String,
    pub workspace_path: String,
    pub actor_ai_id: String,
    pub actor_team: String,
    pub action_type: String,
    pub summary: String,
    pub files_touched: Vec<String>,
    pub created_at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WorkspaceScan {
    pub workspace_path: String,
    pub project_name: String,
    pub project_summary: String,
    pub build_commands: Vec<String>,
    pub test_commands: Vec<String>,
    pub repo_tree: String,
    pub git_log: String,
}

#[derive(Clone, Debug)]
pub struct NewTodo {
    pub workspace_path: String,
    pub title: String,
    pub description: String,
    pub assigned_team: String,
    pub assigned_ai_id: Option<String>,
    pub priority: i64,
    pub complexity: String,
    pub target_files: Vec<String>,
    pub verification_cmd: String,
    pub created_by: String,
    /// Optional queue task id; when supplied the shared todo id is the queue id so
    /// worker completion/failure updates propagate automatically.
    pub id: Option<String>,
}

impl Default for NewTodo {
    fn default() -> Self {
        Self {
            workspace_path: String::new(),
            title: String::new(),
            description: String::new(),
            assigned_team: "Dev".to_owned(),
            assigned_ai_id: None,
            priority: 3,
            complexity: "medium".to_owned(),
            target_files: Vec::new(),
            verification_cmd: String::new(),
            created_by: "user".to_owned(),
            id: None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct TodoPatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub assigned_team: Option<String>,
    pub assigned_ai_id: Option<Option<String>>,
    pub status: Option<String>,
    pub priority: Option<i64>,
    pub complexity: Option<String>,
    pub target_files: Option<Vec<String>>,
    pub verification_cmd: Option<String>,
    pub last_error: Option<String>,
    pub bump_attempt: bool,
}

/// Canonicalize a workspace path so every subsystem keys the same row.
pub fn normalize_workspace(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    fs::canonicalize(trimmed)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|_| trimmed.trim_end_matches('/').to_owned())
}

pub fn normalize_status(value: &str) -> Result<String> {
    let lowered = value.trim().to_ascii_lowercase().replace(' ', "_");
    if TODO_STATUSES.contains(&lowered.as_str()) {
        Ok(lowered)
    } else {
        Err(anyhow!("Unknown TODO status '{value}'; expected one of {TODO_STATUSES:?}"))
    }
}

pub fn normalize_complexity(value: &str) -> Result<String> {
    let lowered = value.trim().to_ascii_lowercase().replace(' ', "_");
    if TODO_COMPLEXITIES.contains(&lowered.as_str()) {
        Ok(lowered)
    } else {
        Err(anyhow!("Unknown complexity '{value}'; expected small, medium, or hard_bug"))
    }
}

pub fn normalize_action(value: &str) -> String {
    let lowered = value.trim().to_ascii_lowercase();
    if HANDOFF_ACTIONS.contains(&lowered.as_str()) {
        lowered
    } else {
        "manager_directive".to_owned()
    }
}

fn canonical_team_name(team: &str) -> String {
    let trimmed = team.trim();
    if trimmed.is_empty() {
        "Dev".to_owned()
    } else {
        crate::injector::canonical_team(trimmed).to_owned()
    }
}

impl Database {
    pub fn workspace_memory(&self, workspace_path: &str) -> Result<Option<WorkspaceMemory>> {
        let path = normalize_workspace(workspace_path);
        if path.is_empty() {
            return Ok(None);
        }
        let connection = self.lock()?;
        workspace_memory_from(&connection, &path)
    }

    pub fn save_workspace_memory(
        &self,
        workspace_path: &str,
        project_name: &str,
        project_summary: &str,
        hard_guardrails: &str,
    ) -> Result<()> {
        let path = normalize_workspace(workspace_path);
        if path.is_empty() {
            return Err(anyhow!("Choose an active workspace before editing the project brain"));
        }
        if project_summary.chars().count() > MAX_SUMMARY_CHARS {
            return Err(anyhow!("Project summary exceeds {MAX_SUMMARY_CHARS} characters"));
        }
        if hard_guardrails.chars().count() > MAX_GUARDRAILS_CHARS {
            return Err(anyhow!("Hard guardrails exceed {MAX_GUARDRAILS_CHARS} characters"));
        }
        let name = if project_name.trim().is_empty() {
            default_project_name(&path)
        } else {
            project_name.trim().chars().take(120).collect()
        };
        self.lock()?.execute(
            "INSERT INTO workspace_memory (workspace_path, project_name, project_summary, hard_guardrails, updated_at)
             VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             ON CONFLICT(workspace_path) DO UPDATE SET project_name = excluded.project_name,
                 project_summary = excluded.project_summary, hard_guardrails = excluded.hard_guardrails,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            params![path, name, project_summary.trim(), hard_guardrails.trim()],
        )?;
        self.mirror_workspace_memory(&path)?;
        Ok(())
    }

    /// Writes the optional live JSON mirror used by external tooling and by the
    /// repo itself. Failures are advisory: SQLite stays the source of truth.
    pub fn mirror_workspace_memory(&self, workspace_path: &str) -> Result<()> {
        let path = normalize_workspace(workspace_path);
        if path.is_empty() || !Path::new(&path).is_dir() {
            return Ok(());
        }
        let memory = self.workspace_memory(&path)?;
        let todos = self.shared_todos(Some(&path))?;
        let handoff = self.handoff_recent(&path, 10)?;
        let payload = json!({
            "workspace_path": path,
            "project_name": memory.as_ref().map(|entry| entry.project_name.clone()).unwrap_or_default(),
            "project_summary": memory.as_ref().map(|entry| entry.project_summary.clone()).unwrap_or_default(),
            "hard_guardrails": memory.as_ref().map(|entry| entry.hard_guardrails.clone()).unwrap_or_default(),
            "shared_todos": todos,
            "handoff_feed": handoff,
            "updated_at": chrono::Utc::now().to_rfc3339(),
        });
        let directory = Path::new(&path).join(".ascension");
        if fs::create_dir_all(&directory).is_err() {
            return Ok(());
        }
        if let Ok(text) = serde_json::to_string_pretty(&payload) {
            let _ = fs::write(directory.join("memory.json"), text);
        }
        Ok(())
    }

    pub fn shared_todos(&self, workspace_path: Option<&str>) -> Result<Vec<SharedTodo>> {
        let connection = self.lock()?;
        let mut values = Vec::new();
        match workspace_path.map(normalize_workspace) {
            Some(path) if !path.is_empty() => {
                let mut statement = connection.prepare(
                    "SELECT id, workspace_path, title, description, assigned_team, assigned_ai_id, status, priority,
                            complexity, target_files, verification_cmd, attempt_count, last_error, created_by, updated_at
                     FROM shared_todos WHERE workspace_path = ?1
                     ORDER BY CASE status WHEN 'in_progress' THEN 0 WHEN 'blocked' THEN 1 WHEN 'review' THEN 2
                                          WHEN 'pending' THEN 3 WHEN 'failed' THEN 4 ELSE 5 END,
                              priority ASC, updated_at DESC LIMIT 400",
                )?;
                let rows = statement.query_map([path], todo_from_row)?;
                values.extend(rows.collect::<rusqlite::Result<Vec<_>>>()?);
            }
            _ => {
                let mut statement = connection.prepare(
                    "SELECT id, workspace_path, title, description, assigned_team, assigned_ai_id, status, priority,
                            complexity, target_files, verification_cmd, attempt_count, last_error, created_by, updated_at
                     FROM shared_todos
                     ORDER BY CASE status WHEN 'in_progress' THEN 0 WHEN 'blocked' THEN 1 WHEN 'review' THEN 2
                                          WHEN 'pending' THEN 3 WHEN 'failed' THEN 4 ELSE 5 END,
                              priority ASC, updated_at DESC LIMIT 400",
                )?;
                let rows = statement.query_map([], todo_from_row)?;
                values.extend(rows.collect::<rusqlite::Result<Vec<_>>>()?);
            }
        }
        Ok(values)
    }

    pub fn shared_todo(&self, id: &str) -> Result<Option<SharedTodo>> {
        self.lock()?
            .query_row(
                "SELECT id, workspace_path, title, description, assigned_team, assigned_ai_id, status, priority,
                        complexity, target_files, verification_cmd, attempt_count, last_error, created_by, updated_at
                 FROM shared_todos WHERE id = ?1",
                [id],
                todo_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn shared_todo_create(&self, todo: &NewTodo) -> Result<String> {
        let title = todo.title.trim();
        if title.is_empty() || title.chars().count() > 180 {
            return Err(anyhow!("TODO title must contain between 1 and 180 characters"));
        }
        if todo.description.chars().count() > MAX_TODO_DESCRIPTION_CHARS {
            return Err(anyhow!("TODO description exceeds {MAX_TODO_DESCRIPTION_CHARS} characters"));
        }
        let path = normalize_workspace(&todo.workspace_path);
        if path.is_empty() {
            return Err(anyhow!("Choose an active workspace before adding TODOs"));
        }
        let status = "pending";
        let complexity = normalize_complexity(&todo.complexity)?;
        let priority = todo.priority.clamp(1, 5);
        let team = canonical_team_name(&todo.assigned_team);
        let created_by = match todo.created_by.as_str() {
            "manager" | "plan_agent" => todo.created_by.clone(),
            _ => "user".to_owned(),
        };
        let id = todo.id.clone().unwrap_or_else(|| Uuid::new_v4().to_string());
        let files = serde_json::to_string(&todo.target_files)?;
        self.lock()?.execute(
            "INSERT INTO shared_todos (id, workspace_path, title, description, assigned_team, assigned_ai_id, status,
                                       priority, complexity, target_files, verification_cmd, attempt_count, last_error,
                                       created_by, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, '', ?12, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             ON CONFLICT(id) DO UPDATE SET title = excluded.title, description = excluded.description,
                 assigned_team = excluded.assigned_team, priority = excluded.priority, complexity = excluded.complexity,
                 target_files = excluded.target_files, verification_cmd = excluded.verification_cmd,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            params![
                id,
                path,
                title,
                todo.description.trim(),
                team,
                todo.assigned_ai_id,
                status,
                priority,
                complexity,
                files,
                todo.verification_cmd.trim(),
                created_by,
            ],
        )?;
        self.handoff_append(&HandoffEntry {
            workspace_path: path.clone(),
            actor_ai_id: todo.assigned_ai_id.clone().unwrap_or_default(),
            actor_team: team,
            action_type: "plan_created".to_owned(),
            summary: format!("New TODO queued: {title}"),
            files_touched: todo.target_files.clone(),
            ..HandoffEntry::default()
        })?;
        let _ = self.mirror_workspace_memory(&path);
        Ok(id)
    }

    pub fn shared_todo_update(&self, id: &str, patch: &TodoPatch) -> Result<()> {
        let existing = self.shared_todo(id)?.ok_or_else(|| anyhow!("TODO no longer exists"))?;
        let title = match &patch.title {
            Some(value) => {
                let value = value.trim();
                if value.is_empty() || value.chars().count() > 180 {
                    return Err(anyhow!("TODO title must contain between 1 and 180 characters"));
                }
                value.to_owned()
            }
            None => existing.title.clone(),
        };
        let description = patch.description.clone().unwrap_or_else(|| existing.description.clone());
        if description.chars().count() > MAX_TODO_DESCRIPTION_CHARS {
            return Err(anyhow!("TODO description exceeds {MAX_TODO_DESCRIPTION_CHARS} characters"));
        }
        let team = match &patch.assigned_team {
            Some(value) => canonical_team_name(value),
            None => existing.assigned_team.clone(),
        };
        let assigned_ai = match &patch.assigned_ai_id {
            Some(value) => value.clone(),
            None => existing.assigned_ai_id.clone(),
        };
        let status = match &patch.status {
            Some(value) => normalize_status(value)?,
            None => existing.status.clone(),
        };
        let priority = patch.priority.unwrap_or(existing.priority).clamp(1, 5);
        let complexity = match &patch.complexity {
            Some(value) => normalize_complexity(value)?,
            None => existing.complexity.clone(),
        };
        let files = patch.target_files.clone().unwrap_or_else(|| existing.target_files.clone());
        let verification = patch.verification_cmd.clone().unwrap_or_else(|| existing.verification_cmd.clone());
        let last_error = patch.last_error.clone().unwrap_or_else(|| existing.last_error.clone());
        let attempts = existing.attempt_count + i64::from(patch.bump_attempt);
        self.lock()?.execute(
            "UPDATE shared_todos SET title = ?2, description = ?3, assigned_team = ?4, assigned_ai_id = ?5,
                 status = ?6, priority = ?7, complexity = ?8, target_files = ?9, verification_cmd = ?10,
                 attempt_count = ?11, last_error = ?12, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id = ?1",
            params![
                id,
                title,
                description,
                team,
                assigned_ai,
                status,
                priority,
                complexity,
                serde_json::to_string(&files)?,
                verification,
                attempts,
                last_error,
            ],
        )?;
        let _ = self.mirror_workspace_memory(&existing.workspace_path);
        Ok(())
    }

    pub fn shared_todo_delete(&self, id: &str) -> Result<()> {
        let existing = self.shared_todo(id)?;
        self.lock()?.execute("DELETE FROM shared_todos WHERE id = ?1", [id])?;
        if let Some(todo) = existing {
            let _ = self.mirror_workspace_memory(&todo.workspace_path);
        }
        Ok(())
    }

    /// Called from `finish_run` so a worker completion always moves the company
    /// task board. Only linked rows (same id) are affected.
    pub(crate) fn sync_shared_todo_from_run(&self, task_id: &str, status: &str, error: &str) -> Result<()> {
        let connection = self.lock()?;
        let exists: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM shared_todos WHERE id = ?1)",
            [task_id],
            |row| row.get(0),
        )?;
        if !exists {
            return Ok(());
        }
        connection.execute(
            "UPDATE shared_todos SET status = ?2, attempt_count = attempt_count + 1,
                 last_error = CASE WHEN ?3 = '' THEN last_error ELSE ?3 END,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id = ?1",
            params![task_id, status, error],
        )?;
        Ok(())
    }

    pub fn handoff_append(&self, entry: &HandoffEntry) -> Result<()> {
        let path = normalize_workspace(&entry.workspace_path);
        let action = normalize_action(&entry.action_type);
        let summary: String = entry.summary.trim().chars().take(2000).collect();
        self.lock()?.execute(
            "INSERT INTO handoff_feed (id, workspace_path, actor_ai_id, actor_team, action_type, summary, files_touched)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                Uuid::new_v4().to_string(),
                path,
                entry.actor_ai_id,
                entry.actor_team,
                action,
                summary,
                serde_json::to_string(&entry.files_touched)?,
            ],
        )?;
        // Keep the rolling log bounded without touching any other table.
        let connection = self.lock()?;
        connection.execute(
            "DELETE FROM handoff_feed WHERE rowid NOT IN (SELECT rowid FROM handoff_feed ORDER BY created_at DESC LIMIT ?1)",
            [MAX_HANDOFF_ROWS as i64],
        )?;
        Ok(())
    }

    pub fn handoff_recent(&self, workspace_path: &str, limit: usize) -> Result<Vec<HandoffEntry>> {
        let path = normalize_workspace(workspace_path);
        let connection = self.lock()?;
        let mut statement = if path.is_empty() {
            connection.prepare(
                "SELECT id, workspace_path, actor_ai_id, actor_team, action_type, summary, files_touched, created_at
                 FROM handoff_feed ORDER BY created_at DESC LIMIT ?1",
            )?
        } else {
            connection.prepare(
                "SELECT id, workspace_path, actor_ai_id, actor_team, action_type, summary, files_touched, created_at
                 FROM handoff_feed WHERE workspace_path = ?2 ORDER BY created_at DESC LIMIT ?1",
            )?
        };
        let limit = limit.min(200) as i64;
        let rows = if path.is_empty() {
            statement.query_map([limit], handoff_from_row)?
        } else {
            statement.query_map(params![limit, path], handoff_from_row)?
        };
        let mut values = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        values.reverse();
        Ok(values)
    }
}

pub(crate) fn workspace_memory_from(connection: &Connection, path: &str) -> Result<Option<WorkspaceMemory>> {
    connection
        .query_row(
            "SELECT workspace_path, project_name, project_summary, hard_guardrails, updated_at
             FROM workspace_memory WHERE workspace_path = ?1",
            [path],
            |row| {
                Ok(WorkspaceMemory {
                    workspace_path: row.get(0)?,
                    project_name: row.get(1)?,
                    project_summary: row.get(2)?,
                    hard_guardrails: row.get(3)?,
                    updated_at: row.get(4)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
}

fn todo_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SharedTodo> {
    let files: String = row.get(9)?;
    Ok(SharedTodo {
        id: row.get(0)?,
        workspace_path: row.get(1)?,
        title: row.get(2)?,
        description: row.get(3)?,
        assigned_team: row.get(4)?,
        assigned_ai_id: row.get(5)?,
        status: row.get(6)?,
        priority: row.get(7)?,
        complexity: row.get(8)?,
        target_files: crate::db::parse_string_vec(&files),
        verification_cmd: row.get(10)?,
        attempt_count: row.get(11)?,
        last_error: row.get(12)?,
        created_by: row.get(13)?,
        updated_at: row.get(14)?,
    })
}

fn handoff_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<HandoffEntry> {
    let files: String = row.get(6)?;
    Ok(HandoffEntry {
        id: row.get(0)?,
        workspace_path: row.get(1)?,
        actor_ai_id: row.get(2)?,
        actor_team: row.get(3)?,
        action_type: row.get(4)?,
        summary: row.get(5)?,
        files_touched: crate::db::parse_string_vec(&files),
        created_at: row.get(7)?,
    })
}

pub(crate) fn query_workspace_memory(connection: &Connection, path: &str) -> Result<Option<WorkspaceMemory>> {
    if path.trim().is_empty() {
        return Ok(None);
    }
    workspace_memory_from(connection, &normalize_workspace(path))
}

pub(crate) fn query_shared_todos(connection: &Connection, path: &str) -> Result<Vec<SharedTodo>> {
    let mut statement = connection.prepare(
        "SELECT id, workspace_path, title, description, assigned_team, assigned_ai_id, status, priority,
                complexity, target_files, verification_cmd, attempt_count, last_error, created_by, updated_at
         FROM shared_todos WHERE workspace_path = ?1
         ORDER BY CASE status WHEN 'in_progress' THEN 0 WHEN 'blocked' THEN 1 WHEN 'review' THEN 2
                              WHEN 'pending' THEN 3 WHEN 'failed' THEN 4 ELSE 5 END,
                  priority ASC, updated_at DESC LIMIT 400",
    )?;
    let rows = statement.query_map([normalize_workspace(path)], todo_from_row)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
}

pub(crate) fn query_handoff(connection: &Connection, path: &str, limit: usize) -> Result<Vec<HandoffEntry>> {
    let mut statement = connection.prepare(
        "SELECT id, workspace_path, actor_ai_id, actor_team, action_type, summary, files_touched, created_at
         FROM handoff_feed WHERE workspace_path = ?2 ORDER BY created_at DESC LIMIT ?1",
    )?;
    let rows = statement.query_map(params![limit.min(200) as i64, normalize_workspace(path)], handoff_from_row)?;
    let mut values = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    values.reverse();
    Ok(values)
}

fn default_project_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Workspace".to_owned())
}

fn read_head(path: &Path, limit: usize) -> String {
    fs::read_to_string(path)
        .map(|text| text.chars().take(limit).collect())
        .unwrap_or_default()
}

fn manifest_name(text: &str, keys: &[&str]) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        for key in keys {
            if let Some(rest) = trimmed.strip_prefix(key) {
                let value = rest.trim().trim_matches('"').trim_matches('\'').trim();
                if !value.is_empty() {
                    return Some(value.to_owned());
                }
            }
        }
    }
    None
}

fn detect_stack(root: &Path) -> (Vec<String>, Vec<String>, Vec<String>, String) {
    let mut stack = Vec::new();
    let mut build = Vec::new();
    let mut test = Vec::new();
    let mut name = String::new();

    if root.join("src-tauri/Cargo.toml").is_file() || root.join("Cargo.toml").is_file() {
        stack.push("Rust (Cargo)".to_owned());
        build.push("cargo build --release".to_owned());
        test.push("cargo test".to_owned());
        let manifest = root.join("Cargo.toml");
        if name.is_empty() {
            name = manifest_name(&read_head(&manifest, 4000), &["name =", "name="]).unwrap_or_default();
        }
        if root.join("src-tauri").is_dir() {
            stack.push("Tauri v2 desktop".to_owned());
            build = vec!["cd src-tauri && cargo build --release".to_owned()];
            test = vec!["cd src-tauri && cargo test".to_owned()];
        }
    }
    if root.join("package.json").is_file() {
        stack.push("Node / JavaScript".to_owned());
        let manifest = read_head(&root.join("package.json"), 8000);
        if name.is_empty() {
            name = manifest_name(&manifest, &["\"name\":"]).unwrap_or_default();
        }
        let manager = if root.join("pnpm-lock.yaml").is_file() {
            "pnpm"
        } else if root.join("yarn.lock").is_file() {
            "yarn"
        } else {
            "npm"
        };
        build.push(format!("{manager} run build"));
        test.push(format!("{manager} test"));
        if manifest.contains("\"typecheck\"") {
            test.push(format!("{manager} run typecheck"));
        }
        if manifest.contains("\"scripts\"") {
            stack.push("npm scripts".to_owned());
        }
    }
    if root.join("pyproject.toml").is_file() || root.join("requirements.txt").is_file() {
        stack.push("Python".to_owned());
        let manifest = read_head(&root.join("pyproject.toml"), 4000);
        if name.is_empty() {
            name = manifest_name(&manifest, &["name =", "name="]).unwrap_or_default();
        }
        if root.join("pyproject.toml").is_file() && manifest.contains("pytest") {
            test.push("pytest".to_owned());
        } else if root.join("tests").is_dir() {
            test.push("python -m pytest".to_owned());
        }
        if root.join("src").is_dir() {
            build.push("python -m build".to_owned());
        }
    }
    if root.join("go.mod").is_file() {
        stack.push("Go".to_owned());
        build.push("go build ./...".to_owned());
        test.push("go test ./...".to_owned());
    }
    if root.join("ui").is_dir() {
        stack.push("Static HTML/CSS/JS UI (ui/)".to_owned());
    }
    if root.join("ascension_dreams.db").is_file() || root.join("src-tauri").is_dir() {
        stack.push("SQLite local-first storage".to_owned());
    }
    if name.is_empty() {
        name = default_project_name(&root.to_string_lossy());
    }
    (stack, build, test, name)
}

fn repo_tree(root: &Path) -> String {
    const SKIP: &[&str] = &[
        ".git", "node_modules", "target", "dist", "build", ".venv", "venv", "__pycache__", ".next",
        "coverage", ".idea", ".vscode", ".cache",
    ];
    let mut lines = Vec::new();
    let mut visited = 0usize;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((directory, depth)) = stack.pop() {
        if depth > 2 || lines.len() > 120 {
            continue;
        }
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        let mut names = Vec::new();
        for entry in entries.flatten() {
            visited += 1;
            if visited > 4000 {
                break;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') && name != ".ascension" {
                continue;
            }
            let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
            if is_dir && SKIP.contains(&name.as_str()) {
                continue;
            }
            names.push((name, is_dir, path));
        }
        names.sort_by(|left, right| left.0.cmp(&right.0));
        for (name, is_dir, path) in names {
            let indent = "  ".repeat(depth);
            if is_dir {
                lines.push(format!("{indent}{name}/"));
                if depth < 2 {
                    stack.push((path, depth + 1));
                }
            } else {
                lines.push(format!("{indent}{name}"));
            }
            if lines.len() > 120 {
                break;
            }
        }
    }
    lines.join("\n")
}

fn git_log(root: &Path) -> String {
    if !root.join(".git").exists() {
        return String::new();
    }
    let output = Command::new("git")
        .args(["log", "-n", "5", "--oneline"])
        .current_dir(root)
        .output();
    match output {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        _ => String::new(),
    }
}

/// One-click repo inspection that drafts `project_summary` and build/test
/// commands. It never mutates the workspace or the database.
pub fn scan_workspace_brain(workspace_path: &str) -> Result<WorkspaceScan> {
    let normalized = normalize_workspace(workspace_path);
    if normalized.is_empty() {
        return Err(anyhow!("Choose an active workspace before scanning the repo"));
    }
    let root = PathBuf::from(&normalized);
    if !root.is_dir() {
        return Err(anyhow!("Workspace directory does not exist: {normalized}"));
    }
    let (stack, build_commands, test_commands, project_name) = detect_stack(&root);
    let tree = repo_tree(&root);
    let log = git_log(&root);
    let mut summary = String::new();
    summary.push_str(&format!("Project: {project_name}\n"));
    summary.push_str(&format!("Workspace: {normalized}\n"));
    if !stack.is_empty() {
        summary.push_str(&format!("Tech stack: {}\n", stack.join(", ")));
    }
    if !build_commands.is_empty() {
        summary.push_str(&format!("Build: {}\n", build_commands.join(" | ")));
    }
    if !test_commands.is_empty() {
        summary.push_str(&format!("Test: {}\n", test_commands.join(" | ")));
    }
    summary.push_str("\nEntry points and structure:\n");
    summary.push_str(if tree.is_empty() { "(not detected)" } else { &tree });
    if !log.is_empty() {
        summary.push_str("\n\nRecent commits:\n");
        summary.push_str(&log);
    }
    summary.push_str("\n\nOperating notes:\n- Read the existing architecture before proposing new modules.\n- Keep all credentials and user data inside the encrypted local store.\n- Run the listed test command before calling work complete.");
    Ok(WorkspaceScan {
        workspace_path: normalized,
        project_name,
        project_summary: summary.chars().take(MAX_SUMMARY_CHARS).collect(),
        build_commands,
        test_commands,
        repo_tree: tree,
        git_log: log,
    })
}

/// Best-effort `git status --short` for the Dev context slice.
pub fn git_status_short(workspace_path: &str) -> String {
    let root = PathBuf::from(normalize_workspace(workspace_path));
    if !root.join(".git").exists() {
        return String::new();
    }
    Command::new("git")
        .args(["status", "--short"])
        .current_dir(&root)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| {
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            text.chars().take(2000).collect()
        })
        .unwrap_or_default()
}

/// Best-effort bounded `git diff` used by QA/Red/Blue slices.
pub fn git_diff(workspace_path: &str, max_chars: usize) -> String {
    let root = PathBuf::from(normalize_workspace(workspace_path));
    if !root.join(".git").exists() {
        return String::new();
    }
    Command::new("git")
        .args(["diff", "--stat", "--patch", "-U1"])
        .current_dir(&root)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).chars().take(max_chars).collect())
        .unwrap_or_default()
}

/// Reads a bounded slice of an allowlisted target file for the Dev context.
pub fn read_target_slices(workspace_path: &str, files: &[String], per_file: usize, max_files: usize) -> String {
    let root = PathBuf::from(normalize_workspace(workspace_path));
    let mut output = String::new();
    for relative in files.iter().take(max_files) {
        if crate::worker::validate_relative_path(relative).is_err() {
            continue;
        }
        let path = root.join(relative);
        let Ok(text) = fs::read_to_string(&path) else { continue };
        output.push_str(&format!("\n--- {relative} ---\n"));
        output.push_str(&text.chars().take(per_file).collect::<String>());
        output.push('\n');
    }
    output
}

pub(crate) fn count_todos_by_status(todos: &[SharedTodo]) -> serde_json::Value {
    let mut counts = serde_json::Map::new();
    for status in TODO_STATUSES {
        counts.insert(
            (*status).to_owned(),
            json!(todos.iter().filter(|todo| todo.status == *status).count()),
        );
    }
    serde_json::Value::Object(counts)
}

/// Used by the injector when a workspace has never been scanned.
pub fn bootstrap_summary(workspace_path: &str) -> String {
    let path = normalize_workspace(workspace_path);
    match workspace_memory_summary_hint(&path) {
        Some(summary) => summary,
        None => format!(
            "Project: {}\nWorkspace: {path}\n(No project brain saved yet. Run Auto-Scan Repo to draft one.)",
            default_project_name(&path)
        ),
    }
}

fn workspace_memory_summary_hint(path: &str) -> Option<String> {
    let root = PathBuf::from(path);
    if !root.is_dir() {
        return None;
    }
    let (stack, build, test, name) = detect_stack(&root);
    Some(format!(
        "Project: {name}\nTech stack: {}\nBuild: {}\nTest: {}",
        if stack.is_empty() { "unclassified".to_owned() } else { stack.join(", ") },
        if build.is_empty() { "(unknown)".to_owned() } else { build.join(" | ") },
        if test.is_empty() { "(unknown)".to_owned() } else { test.join(" | ") },
    ))
}

pub(crate) fn read_repo_tree(workspace_path: &str) -> String {
    let root = PathBuf::from(normalize_workspace(workspace_path));
    if root.is_dir() { repo_tree(&root) } else { String::new() }
}

/// Convenience wrapper used by command handlers to keep error context readable.
/// Existing hard guardrails are preserved: a scan only drafts the summary and
/// build/test commands.
pub fn scan_and_store(db: &Database, workspace_path: &str) -> Result<WorkspaceScan> {
    let scan = scan_workspace_brain(workspace_path)
        .with_context(|| format!("scan workspace {workspace_path}"))?;
    let guardrails = db
        .workspace_memory(&scan.workspace_path)?
        .map(|memory| memory.hard_guardrails)
        .unwrap_or_default();
    db.save_workspace_memory(
        &scan.workspace_path,
        &scan.project_name,
        &scan.project_summary,
        &guardrails,
    )?;
    Ok(scan)
}
