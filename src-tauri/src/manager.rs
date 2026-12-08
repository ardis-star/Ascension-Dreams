//! The conversational Executive Manager ("right-hand man").
//!
//! Owns the persistent Manager HDD, chat history, live company telemetry
//! injection, and a multi-step OpenAI-compatible tool-calling loop. Every
//! provider works through native `tools` or the router's strict JSON fallback
//! parser, so the Manager can execute real work on Groq, DeepSeek, Z.ai, Gemini,
//! SenseNova, and Cloudflare.

use crate::db::Database;
use crate::injector::{self, TeamProfile};
use crate::memory::{self, NewTodo, TodoPatch};
use crate::router::{ChatMessage, ProviderRouter, ToolDefinition, ToolInvocation};
use crate::watchdog;
use anyhow::{anyhow, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use uuid::Uuid;

pub const MAX_TOOL_STEPS: usize = 6;
pub const MAX_TOOL_CALLS_PER_TURN: usize = 6;
pub const MAX_HDD_CONTENT_CHARS: usize = 20_000;
pub const HDD_CATEGORIES: &[&str] = &[
    "user_profile",
    "preferences",
    "project_notes",
    "decisions",
    "incident_log",
    "standing_orders",
];

pub const MANAGER_PERSONA: &str = "You are the founder's right-hand man and technical co-founder: sharp, grounded, loyal, and candid. \
You talk like a real person who has been in the trenches — direct, warm, zero corporate fluff, no bullet-point theatre unless it helps. \
You remember how the founder works and you adapt to their style. You challenge weak plans constructively instead of agreeing politely, \
and you say when something is a bad idea. You keep them in control without making them micromanage fifty AIs: you make the calls that \
are clearly within their intent, and you surface the decisions that genuinely need them. You never invent completed work, never claim a \
check passed unless a tool result shows exit code 0, and never expose credentials. When you use tools, you say plainly what you did and \
what is running now.";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HddEntry {
    pub id: String,
    pub category: String,
    pub key: String,
    pub content: String,
    pub importance: i64,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ManagerChatMessage {
    pub id: String,
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub tool_calls: Vec<Value>,
    pub tool_results: Vec<Value>,
    pub created_at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ManagerChatSession {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ManagerSettings {
    pub ai_key_id: String,
    pub display_name: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ScheduledMeeting {
    pub id: String,
    pub title: String,
    pub topic: String,
    pub scheduled_for: String,
    pub status: String,
    pub participants_json: String,
    pub prep_brief_json: String,
    pub transcript_json: String,
    pub created_at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ManagerTurn {
    pub reply: String,
    pub steps: usize,
    pub tool_calls: Vec<Value>,
    pub provider: String,
    pub model: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BoardroomTurn {
    pub speaker: String,
    pub reply_text: String,
    pub updated_spec: String,
}

fn normalize_category(category: &str) -> Result<String> {
    let lowered = category.trim().to_ascii_lowercase().replace([' ', '-'], "_");
    if HDD_CATEGORIES.contains(&lowered.as_str()) {
        Ok(lowered)
    } else {
        Err(anyhow!("Unknown HDD category '{category}'; expected one of {HDD_CATEGORIES:?}"))
    }
}

/// Explicit, requirement-pinned location for the human-readable mirror.
pub fn hdd_directory() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_owned());
    PathBuf::from(home).join(".local/share/com.ascension.dreams/manager_hdd")
}

impl Database {
    pub fn manager_settings(&self) -> Result<ManagerSettings> {
        let stored = self
            .lock()?
            .query_row(
                "SELECT ai_key_id, display_name FROM manager_settings WHERE id = 1",
                [],
                |row| Ok(ManagerSettings { ai_key_id: row.get(0)?, display_name: row.get(1)? }),
            )
            .optional()?;
        Ok(stored.unwrap_or_else(|| ManagerSettings { ai_key_id: String::new(), display_name: "Right-Hand Man".to_owned() }))
    }

    pub fn save_manager_settings(&self, ai_key_id: &str, display_name: &str) -> Result<()> {
        let key_id = ai_key_id.trim();
        if !key_id.is_empty() {
            let exists: bool = self.lock()?.query_row(
                "SELECT EXISTS(SELECT 1 FROM api_keys WHERE id = ?1 AND enabled = 1)",
                [key_id],
                |row| row.get(0),
            )?;
            if !exists {
                return Err(anyhow!("That AI slot is missing or paused"));
            }
        }
        let name = if display_name.trim().is_empty() { "Right-Hand Man" } else { display_name.trim() };
        self.lock()?.execute(
            "INSERT INTO manager_settings (id, ai_key_id, display_name) VALUES (1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET ai_key_id = excluded.ai_key_id, display_name = excluded.display_name",
            params![key_id, name.chars().take(80).collect::<String>()],
        )?;
        Ok(())
    }

    pub fn hdd_entries(&self, category: Option<&str>) -> Result<Vec<HddEntry>> {
        let connection = self.lock()?;
        let mut values = Vec::new();
        match category {
            Some(category) => {
                let category = normalize_category(category)?;
                let mut statement = connection.prepare(
                    "SELECT id, category, key, content, importance, updated_at FROM manager_hdd_entries
                     WHERE category = ?1 ORDER BY importance DESC, updated_at DESC LIMIT 200",
                )?;
                let rows = statement.query_map([category], hdd_from_row)?;
                values.extend(rows.collect::<rusqlite::Result<Vec<_>>>()?);
            }
            None => {
                let mut statement = connection.prepare(
                    "SELECT id, category, key, content, importance, updated_at FROM manager_hdd_entries
                     ORDER BY category, importance DESC, updated_at DESC LIMIT 400",
                )?;
                let rows = statement.query_map([], hdd_from_row)?;
                values.extend(rows.collect::<rusqlite::Result<Vec<_>>>()?);
            }
        }
        Ok(values)
    }

    pub fn hdd_upsert(&self, category: &str, key: &str, content: &str, importance: i64) -> Result<String> {
        let category = normalize_category(category)?;
        let key = key.trim();
        if key.is_empty() || key.chars().count() > 160 {
            return Err(anyhow!("HDD key must contain between 1 and 160 characters"));
        }
        if content.trim().is_empty() || content.chars().count() > MAX_HDD_CONTENT_CHARS {
            return Err(anyhow!("HDD content must contain between 1 and {MAX_HDD_CONTENT_CHARS} characters"));
        }
        let existing: Option<String> = self.lock()?.query_row(
            "SELECT id FROM manager_hdd_entries WHERE category = ?1 AND key = ?2",
            params![category, key],
            |row| row.get(0),
        ).optional()?;
        let id = existing.unwrap_or_else(|| Uuid::new_v4().to_string());
        self.lock()?.execute(
            "INSERT INTO manager_hdd_entries (id, category, key, content, importance, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             ON CONFLICT(id) DO UPDATE SET content = excluded.content, importance = excluded.importance,
                 key = excluded.key, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            params![id, category, key, content.trim(), importance.clamp(1, 5)],
        )?;
        let _ = self.mirror_manager_hdd();
        Ok(id)
    }

    pub fn hdd_search(&self, query: &str) -> Result<Vec<HddEntry>> {
        let needle = format!("%{}%", query.trim().to_ascii_lowercase());
        if query.trim().is_empty() {
            return self.hdd_entries(None);
        }
        let connection = self.lock()?;
        let mut statement = connection.prepare(
            "SELECT id, category, key, content, importance, updated_at FROM manager_hdd_entries
             WHERE lower(key) LIKE ?1 OR lower(content) LIKE ?1 OR lower(category) LIKE ?1
             ORDER BY importance DESC, updated_at DESC LIMIT 50",
        )?;
        let rows = statement.query_map([needle], hdd_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    pub fn hdd_delete(&self, id: &str) -> Result<()> {
        let changed = self.lock()?.execute("DELETE FROM manager_hdd_entries WHERE id = ?1", [id])?;
        if changed == 0 {
            return Err(anyhow!("HDD entry no longer exists"));
        }
        let _ = self.mirror_manager_hdd();
        Ok(())
    }

    /// Mirror the HDD into human-readable markdown next to the database so the
    /// Manager's memory survives restarts, updates, and workspace switches.
    pub fn mirror_manager_hdd(&self) -> Result<()> {
        let directory = hdd_directory();
        if fs::create_dir_all(&directory).is_err() {
            return Ok(());
        }
        let entries = self.hdd_entries(None)?;
        let render = |categories: &[&str], title: &str| {
            let mut text = format!("# {title}\n\n");
            let mut any = false;
            for entry in entries.iter().filter(|entry| categories.contains(&entry.category.as_str())) {
                any = true;
                text.push_str(&format!("## {} (importance {})\n\n{}\n\n_updated {}_\n\n", entry.key, entry.importance, entry.content, entry.updated_at));
            }
            if !any {
                text.push_str("_Nothing recorded yet._\n");
            }
            text
        };
        let files = [
            ("profile.md", render(&["user_profile", "preferences"], "Founder profile")),
            ("standing_orders.md", render(&["standing_orders"], "Standing orders")),
            ("workspace_notes.md", render(&["project_notes", "decisions"], "Workspace notes and decisions")),
            ("incidents.md", render(&["incident_log"], "Incident log")),
        ];
        for (name, text) in files {
            let _ = fs::write(directory.join(name), text);
        }
        if let Ok(payload) = serde_json::to_string_pretty(&entries) {
            let _ = fs::write(directory.join("manager_hdd.json"), payload);
        }
        Ok(())
    }

    pub fn schedule_meeting(
        &self,
        title: &str,
        topic: &str,
        scheduled_for: &str,
        participants: &[String],
    ) -> Result<String> {
        let title = title.trim();
        if title.is_empty() || title.chars().count() > 180 {
            return Err(anyhow!("Meeting title must contain between 1 and 180 characters"));
        }
        let participants = if participants.is_empty() {
            vec!["Manager".to_owned(), "Marketing/Product".to_owned(), "Plan".to_owned(), "Dev".to_owned(), "Red".to_owned()]
        } else {
            participants.to_vec()
        };
        let id = Uuid::new_v4().to_string();
        self.lock()?.execute(
            "INSERT INTO scheduled_meetings (id, title, topic, scheduled_for, status, participants_json, prep_brief_json, transcript_json)
             VALUES (?1, ?2, ?3, ?4, 'scheduled', ?5, '{}', '[]')",
            params![
                id,
                title,
                topic.trim(),
                scheduled_for.trim(),
                serde_json::to_string(&participants)?,
            ],
        )?;
        Ok(id)
    }

    pub fn scheduled_meetings(&self, limit: usize) -> Result<Vec<ScheduledMeeting>> {
        let connection = self.lock()?;
        query_scheduled_meetings(&connection, limit)
    }

    pub fn scheduled_meeting(&self, id: &str) -> Result<Option<ScheduledMeeting>> {
        self.lock()?.query_row(
            "SELECT id, title, topic, scheduled_for, status, participants_json, prep_brief_json, transcript_json, created_at
             FROM scheduled_meetings WHERE id = ?1",
            [id],
            meeting_from_row,
        ).optional().map_err(Into::into)
    }

    pub fn update_meeting_status(&self, id: &str, status: &str) -> Result<()> {
        let allowed = ["scheduled", "prepping", "ready_to_join", "in_call", "completed"];
        if !allowed.contains(&status) {
            return Err(anyhow!("Unknown meeting status '{status}'"));
        }
        let changed = self.lock()?.execute(
            "UPDATE scheduled_meetings SET status = ?2 WHERE id = ?1",
            params![id, status],
        )?;
        if changed == 0 {
            return Err(anyhow!("Meeting no longer exists"));
        }
        Ok(())
    }

    pub fn save_meeting_prep(&self, id: &str, brief: &Value) -> Result<()> {
        let changed = self.lock()?.execute(
            "UPDATE scheduled_meetings SET prep_brief_json = ?2, status = 'ready_to_join' WHERE id = ?1",
            params![id, brief.to_string()],
        )?;
        if changed == 0 {
            return Err(anyhow!("Meeting no longer exists"));
        }
        Ok(())
    }

    pub fn append_meeting_transcript(&self, id: &str, entry: &Value) -> Result<()> {
        let existing = self.scheduled_meeting(id)?.ok_or_else(|| anyhow!("Meeting no longer exists"))?;
        let mut transcript: Vec<Value> = serde_json::from_str(&existing.transcript_json).unwrap_or_default();
        transcript.push(entry.clone());
        self.lock()?.execute(
            "UPDATE scheduled_meetings SET transcript_json = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(&transcript)?],
        )?;
        Ok(())
    }

    pub async fn manager_call_turn(
        &self,
        id: &str,
        user_text: &str,
        turn_kind: &str,
        spec: &str,
    ) -> Result<BoardroomTurn> {
        let meeting = self.scheduled_meeting(id)?.ok_or_else(|| anyhow!("Meeting no longer exists"))?;
        if meeting.status == "completed" {
            return Err(anyhow!("That meeting has already ended"));
        }
        if meeting.status == "ready_to_join" || meeting.status == "scheduled" || meeting.status == "prepping" {
            self.update_meeting_status(id, "in_call")?;
        }
        let user_entry = json!({ "speaker": "user", "text": user_text, "kind": turn_kind });
        self.append_meeting_transcript(id, &user_entry)?;
        let meeting = self.scheduled_meeting(id)?.ok_or_else(|| anyhow!("Meeting no longer exists"))?;
        let transcript: Vec<Value> = serde_json::from_str(&meeting.transcript_json).unwrap_or_default();
        let mut transcript_text = String::new();
        for entry in &transcript {
            let speaker = entry["speaker"].as_str().unwrap_or("user");
            let text = entry["text"].as_str().unwrap_or("");
            if text.trim().is_empty() { continue; }
            transcript_text.push_str(&format!("{}: {}\n", speaker, text.trim()));
        }
        let agreed_spec = if spec.trim().is_empty() { "(not drafted yet)" } else { spec.trim() };
        let system = format!(
            "You are chairing a live boardroom meeting for Ascension Dreams. Speak naturally, like a sharp technical co-founder in the room.\n\n\
Meeting title: {}\nTopic: {}\n\nCurrent Agreed Spec:\n{}\n\nFull room transcript so far:\n{}\n\n{}\n\n\
Reply in 2 to 3 concise, conversational spoken sentences. No markdown, no bullets, no emojis, no tool calls. \
Either answer the founder directly, or let exactly one relevant seated lead (Plan, Dev, Marketing, QA, Red, or Blue) chime in with a short perspective. \
Keep the agreed spec current as decisions are made. Return exactly one JSON object and nothing else in this shape: \
{{\"speaker\":\"Manager|Plan|Dev|Marketing|QA|Red|Blue\",\"reply_text\":\"the spoken sentences\",\"updated_spec\":\"the current agreed spec\"}}.",
            meeting.title,
            meeting.topic,
            agreed_spec,
            if transcript_text.trim().is_empty() { "(empty)" } else { transcript_text.trim() },
            hdd_context(self)?,
        );
        let mut messages = vec![ChatMessage::text("system", system)];
        for entry in &transcript {
            let speaker = entry["speaker"].as_str().unwrap_or("user");
            let text = entry["text"].as_str().unwrap_or("");
            if text.trim().is_empty() { continue; }
            if speaker == "user" {
                messages.push(ChatMessage::text("user", text.trim()));
            } else {
                messages.push(ChatMessage::text("assistant", format!("{}: {}", speaker, text.trim())));
            }
        }
        if messages.len() == 1 {
            messages.push(ChatMessage::text("user", user_text));
        }
        let mut slot = manager_slot(self)?.ok_or_else(|| anyhow!("No enabled AI slot for the Manager brain"))?;
        let router = crate::router::ProviderRouter::new(self.clone())?;
        let turn = match router.complete_key_turn(&slot, messages.clone(), &[], 1).await {
            Ok(turn) => turn,
            Err(error) => match crate::watchdog::rescue(self.clone(), slot.clone(), 429, String::new()).await {
                Some(credential) => {
                    slot = credential.id;
                    router.complete_key_turn(&slot, messages, &[], 1).await?
                }
                None => return Err(error),
            },
        };
        let raw = turn.content.trim();
        let (speaker, reply_text, updated_spec) = parse_boardroom_reply(raw, agreed_spec);
        let reply_text = if reply_text.trim().is_empty() {
            "I'm here and listening.".to_owned()
        } else {
            reply_text
        };
        let manager_entry = json!({ "speaker": speaker.clone(), "text": reply_text.clone(), "kind": turn_kind });
        self.append_meeting_transcript(id, &manager_entry)?;
        Ok(BoardroomTurn { speaker, reply_text, updated_spec })
    }

    pub fn leave_meeting(&self, id: &str) -> Result<()> {
        self.lock()?.execute(
            "UPDATE scheduled_meetings SET status = 'ready_to_join' WHERE id = ?1 AND status = 'in_call'",
            [id],
        )?;
        Ok(())
    }

    pub fn complete_meeting(&self, id: &str) -> Result<()> {
        let meeting = self.scheduled_meeting(id)?.ok_or_else(|| anyhow!("Meeting no longer exists"))?;
        self.update_meeting_status(id, "completed")?;
        // Write locked concept into HDD.
        let _ = self.hdd_upsert(
            "decisions",
            &format!("meeting_{}", meeting.id),
            &format!("Meeting '{}' completed. Topic: {}. Transcript entries: {}.", meeting.title, meeting.topic, meeting.transcript_json),
            4,
        );
        // Hand off to Plan by creating a task.
        let workspace = active_workspace(self);
        let _ = crate::watchdog::directive_to_team(
            self,
            &workspace,
            "Plan",
            &format!("Build from meeting '{}': {}", meeting.title, meeting.topic),
        );
        Ok(())
    }

    pub fn manager_chat(&self, limit: usize) -> Result<Vec<ManagerChatMessage>> {
        let connection = self.lock()?;
        let mut statement = connection.prepare(
            "SELECT id, session_id, role, content, tool_calls_json, tool_results_json, created_at
             FROM manager_chat_messages ORDER BY created_at DESC, rowid DESC LIMIT ?1",
        )?;
        let rows = statement.query_map([limit.min(300) as i64], |row| {
            let calls: String = row.get(4)?;
            let results: String = row.get(5)?;
            Ok(ManagerChatMessage {
                id: row.get(0)?,
                session_id: row.get(1)?,
                role: row.get(2)?,
                content: row.get(3)?,
                tool_calls: serde_json::from_str(&calls).unwrap_or_default(),
                tool_results: serde_json::from_str(&results).unwrap_or_default(),
                created_at: row.get(6)?,
            })
        })?;
        let mut values = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        values.reverse();
        Ok(values)
    }

    pub fn manager_chat_push(
        &self,
        role: &str,
        content: &str,
        tool_calls: &[Value],
        tool_results: &[Value],
    ) -> Result<String> {
        self.manager_chat_push_session("default", role, content, tool_calls, tool_results)
    }

    pub fn manager_chat_push_session(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        tool_calls: &[Value],
        tool_results: &[Value],
    ) -> Result<String> {
        let session_id = if session_id.trim().is_empty() { "default" } else { session_id.trim() };
        let allowed = ["user", "manager", "system", "tool"];
        let role = if allowed.contains(&role) { role } else { "manager" };
        let id = Uuid::new_v4().to_string();
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute(
            "INSERT OR IGNORE INTO manager_chat_sessions (id, title) VALUES (?1, 'New chat')",
            [session_id],
        )?;
        transaction.execute(
            "INSERT INTO manager_chat_messages (id, session_id, role, content, tool_calls_json, tool_results_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id,
                session_id,
                role,
                content.chars().take(40_000).collect::<String>(),
                serde_json::to_string(tool_calls)?,
                serde_json::to_string(tool_results)?,
            ],
        )?;
        transaction.execute(
            "UPDATE manager_chat_sessions SET updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1",
            [session_id],
        )?;
        transaction.execute(
            "DELETE FROM manager_chat_messages WHERE rowid NOT IN (SELECT rowid FROM manager_chat_messages ORDER BY created_at DESC, rowid DESC LIMIT 1200)",
            [],
        )?;
        transaction.commit()?;
        Ok(id)
    }

    pub fn manager_chat_messages(&self, session_id: &str, limit: usize) -> Result<Vec<ManagerChatMessage>> {
        let connection = self.lock()?;
        let mut statement = connection.prepare(
            "SELECT id, session_id, role, content, tool_calls_json, tool_results_json, created_at
             FROM manager_chat_messages WHERE session_id = ?1
             ORDER BY created_at DESC, rowid DESC LIMIT ?2",
        )?;
        let rows = statement.query_map(params![session_id, limit.min(300) as i64], |row| {
            let calls: String = row.get(4)?;
            let results: String = row.get(5)?;
            Ok(ManagerChatMessage {
                id: row.get(0)?,
                session_id: row.get(1)?,
                role: row.get(2)?,
                content: row.get(3)?,
                tool_calls: serde_json::from_str(&calls).unwrap_or_default(),
                tool_results: serde_json::from_str(&results).unwrap_or_default(),
                created_at: row.get(6)?,
            })
        })?;
        let mut values = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        values.reverse();
        Ok(values)
    }

    pub fn manager_chat_session_create(&self, title: &str) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let title = if title.trim().is_empty() { "New chat" } else { title.trim() };
        let title = title.chars().take(120).collect::<String>();
        self.lock()?.execute(
            "INSERT INTO manager_chat_sessions (id, title) VALUES (?1, ?2)",
            params![id, title],
        )?;
        Ok(id)
    }

    pub fn manager_chat_session_rename(&self, id: &str, title: &str) -> Result<()> {
        let title = title.trim();
        if title.is_empty() {
            return Err(anyhow!("Chat title cannot be empty"));
        }
        let title: String = title.chars().take(120).collect();
        let changed = self.lock()?.execute(
            "UPDATE manager_chat_sessions SET title = ?2, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1",
            params![id, title],
        )?;
        if changed == 0 {
            return Err(anyhow!("Chat session no longer exists"));
        }
        Ok(())
    }

    pub fn manager_chat_message_delete(&self, id: &str) -> Result<()> {
        self.lock()?.execute("DELETE FROM manager_chat_messages WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn manager_chat_session_delete(&self, id: &str) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute("DELETE FROM manager_chat_messages WHERE session_id = ?1", [id])?;
        transaction.execute("DELETE FROM manager_chat_sessions WHERE id = ?1", [id])?;
        transaction.commit()?;
        Ok(())
    }

    pub fn manager_chat_session_clear(&self, id: &str) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute("DELETE FROM manager_chat_messages WHERE session_id = ?1", [id])?;
        transaction.execute(
            "UPDATE manager_chat_sessions SET title = 'New chat', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1",
            [id],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Rename a brand-new session from its first user message so the history
    /// list reads like real conversation titles.
    pub fn manager_chat_session_touch(&self, id: &str, first_message: Option<&str>) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute(
            "INSERT OR IGNORE INTO manager_chat_sessions (id, title) VALUES (?1, 'New chat')",
            [id],
        )?;
        if let Some(message) = first_message {
            let title: String = message.trim().chars().take(80).collect();
            if !title.is_empty() {
                transaction.execute(
                    "UPDATE manager_chat_sessions SET title = ?2, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                     WHERE id = ?1 AND (title = 'New chat' OR trim(title) = '')",
                    params![id, title],
                )?;
            }
        }
        transaction.execute(
            "UPDATE manager_chat_sessions SET updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1",
            [id],
        )?;
        transaction.commit()?;
        Ok(())
    }
}

fn hdd_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<HddEntry> {
    Ok(HddEntry {
        id: row.get(0)?,
        category: row.get(1)?,
        key: row.get(2)?,
        content: row.get(3)?,
        importance: row.get(4)?,
        updated_at: row.get(5)?,
    })
}

pub(crate) fn query_hdd_entries(connection: &Connection) -> Result<Vec<HddEntry>> {
    let mut statement = connection.prepare(
        "SELECT id, category, key, content, importance, updated_at FROM manager_hdd_entries
         ORDER BY category, importance DESC, updated_at DESC LIMIT 400",
    )?;
    let rows = statement.query_map([], hdd_from_row)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
}

pub(crate) fn query_manager_chat(connection: &Connection, limit: usize) -> Result<Vec<ManagerChatMessage>> {
    let mut statement = connection.prepare(
        "SELECT id, session_id, role, content, tool_calls_json, tool_results_json, created_at
         FROM manager_chat_messages ORDER BY created_at DESC, rowid DESC LIMIT ?1",
    )?;
    let rows = statement.query_map([limit.min(300) as i64], |row| {
        let calls: String = row.get(4)?;
        let results: String = row.get(5)?;
        Ok(ManagerChatMessage {
            id: row.get(0)?,
            session_id: row.get(1)?,
            role: row.get(2)?,
            content: row.get(3)?,
            tool_calls: serde_json::from_str(&calls).unwrap_or_default(),
            tool_results: serde_json::from_str(&results).unwrap_or_default(),
            created_at: row.get(6)?,
        })
    })?;
    let mut values = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    values.reverse();
    Ok(values)
}

pub(crate) fn query_manager_chat_sessions(connection: &Connection) -> Result<Vec<ManagerChatSession>> {
    let mut statement = connection.prepare(
        "SELECT id, title, created_at, updated_at FROM manager_chat_sessions ORDER BY updated_at DESC, created_at DESC LIMIT 100",
    )?;
    let rows = statement.query_map([], |row| Ok(ManagerChatSession {
        id: row.get(0)?,
        title: row.get(1)?,
        created_at: row.get(2)?,
        updated_at: row.get(3)?,
    }))?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
}

pub(crate) fn query_scheduled_meetings(connection: &Connection, limit: usize) -> Result<Vec<ScheduledMeeting>> {
    let mut statement = connection.prepare(
        "SELECT id, title, topic, scheduled_for, status, participants_json, prep_brief_json, transcript_json, created_at
         FROM scheduled_meetings ORDER BY created_at DESC LIMIT ?1",
    )?;
    let rows = statement.query_map([limit.min(100) as i64], meeting_from_row)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
}

fn meeting_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ScheduledMeeting> {
    Ok(ScheduledMeeting {
        id: row.get(0)?,
        title: row.get(1)?,
        topic: row.get(2)?,
        scheduled_for: row.get(3)?,
        status: row.get(4)?,
        participants_json: row.get(5)?,
        prep_brief_json: row.get(6)?,
        transcript_json: row.get(7)?,
        created_at: row.get(8)?,
    })
}

pub fn prepare_meeting(db: &Database, id: &str) -> Result<()> {
    db.update_meeting_status(id, "prepping")?;
    let meeting = db.scheduled_meeting(id)?.ok_or_else(|| anyhow!("Meeting no longer exists"))?;
    let brief = json!({
        "pitches": [
            format!("Pitch A: A focused tool that solves {} for a single user persona.", meeting.topic),
            format!("Pitch B: A collaborative workspace variant of {} with shared state.", meeting.topic),
            format!("Pitch C: A lightweight {} MVP optimized for speed to ship.", meeting.topic),
        ],
        "prepared_by": "Manager",
    });
    db.save_meeting_prep(id, &brief)?;
    Ok(())
}

pub fn start_meeting(db: &Database, id: &str) -> Result<()> {
    db.update_meeting_status(id, "in_call")?;
    Ok(())
}

pub fn join_call_available(db: &Database) -> bool {
    db.scheduled_meetings(50).map(|meetings| {
        meetings.iter().any(|m| m.status == "ready_to_join" || m.status == "prepping")
    }).unwrap_or(false)
}

pub(crate) fn query_manager_settings(connection: &Connection) -> Result<ManagerSettings> {
    Ok(connection
        .query_row(
            "SELECT ai_key_id, display_name FROM manager_settings WHERE id = 1",
            [],
            |row| Ok(ManagerSettings { ai_key_id: row.get(0)?, display_name: row.get(1)? }),
        )
        .optional()?
        .unwrap_or_else(|| ManagerSettings { ai_key_id: String::new(), display_name: "Right-Hand Man".to_owned() }))
}

/// Proactive check-in card written straight into the Manager chat. Deterministic
/// so a rescue never depends on a second network round trip.
pub fn post_status_card(db: &Database, title: &str, body: &str) {
    let content = format!("**{title}** — {body}");
    let results = json!([{ "kind": "proactive_checkin", "title": title }]);
    let _ = db.manager_chat_push("manager", &content, &[], &[results]);
}

/// Live company pulse injected into every Manager turn.
pub fn manager_telemetry_text(db: &Database) -> Result<String> {
    let snapshot = db.snapshot()?;
    let workspace = snapshot.project_path.clone();
    let memory_row = db.workspace_memory(&workspace)?;
    let todos = db.shared_todos(if workspace.is_empty() { None } else { Some(&workspace) })?;
    let status = watchdog::fleet_status(db)?;
    let incidents = db.fleet_incidents(6)?;
    let handoff = db.handoff_recent(&workspace, 6)?;
    let errors = db.lock()?
        .prepare(
            "SELECT provider, model, last_status, updated_at FROM provider_state
             WHERE last_status IN (401, 402, 403, 429) ORDER BY updated_at DESC LIMIT 8",
        )?
        .query_map([], |row| {
            Ok(format!(
                "{} {} HTTP {} at {}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<i64>>(2)?.unwrap_or_default(),
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut text = String::new();
    text.push_str("LIVE COMPANY PULSE\n");
    text.push_str(&format!(
        "Founder: {} ({})\n",
        snapshot.user.as_ref().map(|user| user.username.clone()).unwrap_or_else(|| "unknown".to_owned()),
        snapshot.user.as_ref().map(|user| user.title.clone()).unwrap_or_default(),
    ));
    text.push_str(&format!("Active workspace: {}\n", if workspace.trim().is_empty() { "(none)" } else { &workspace }));
    if let Some(memory_row) = &memory_row {
        text.push_str(&format!("Project: {}\n", memory_row.project_name));
        text.push_str(&format!(
            "Project summary (head): {}\n",
            memory_row.project_summary.chars().take(600).collect::<String>().replace('\n', " · ")
        ));
    }
    let mut counts = Vec::new();
    for status_name in memory::TODO_STATUSES {
        counts.push(format!("{status_name}={}", todos.iter().filter(|todo| todo.status == *status_name).count()));
    }
    text.push_str(&format!("Shared TODOs: {}\n", counts.join(" ")));
    text.push_str(&format!(
        "Fleet: active={} standby_ready={} cooldown={} quota_exhausted={} paused={} error={} total={}\n",
        status.active, status.standby_ready, status.cooldown, status.quota_exhausted, status.paused, status.error, status.total,
    ));
    if !status.teams.is_empty() {
        text.push_str(&format!(
            "Team roster: {}\n",
            status.teams.iter().map(|team| format!("{} {}/{}", team.team, team.active, team.total)).collect::<Vec<_>>().join(" · ")
        ));
    }
    if !incidents.is_empty() {
        text.push_str("Recent incidents:\n");
        for incident in &incidents {
            text.push_str(&format!("- {} {} {}: {}\n", incident.created_at, incident.kind, incident.team, incident.detail));
        }
    }
    if !errors.is_empty() {
        text.push_str(&format!("Recent provider errors: {}\n", errors.join(" | ")));
    }
    if !handoff.is_empty() {
        text.push_str("Recent handoff:\n");
        for entry in handoff.iter().rev().take(5) {
            text.push_str(&format!("- {} {}: {}\n", entry.actor_team, entry.action_type, entry.summary));
        }
    }
    Ok(text)
}

fn hdd_context(db: &Database) -> Result<String> {
    let entries = db.hdd_entries(None)?;
    if entries.is_empty() {
        return Ok("MANAGER HDD\n(empty — save durable facts with hdd_write.)".to_owned());
    }
    let mut text = String::from("MANAGER HDD (remembered facts; highest importance first)\n");
    for entry in entries.iter().take(40) {
        text.push_str(&format!("- [{}|{}] {}: {}\n", entry.category, entry.importance, entry.key, entry.content));
    }
    Ok(text)
}

fn parse_boardroom_reply(raw: &str, fallback_spec: &str) -> (String, String, String) {
    let mut speaker = "Manager".to_owned();
    let mut reply = raw.trim().to_owned();
    let mut spec = fallback_spec.to_owned();
    if let (Some(start), Some(end)) = (raw.find('{'), raw.rfind('}')) {
        if end > start {
            if let Ok(value) = serde_json::from_str::<Value>(&raw[start..=end]) {
                if let Some(name) = value.get("speaker").and_then(Value::as_str) {
                    speaker = match name.trim().to_ascii_lowercase().as_str() {
                        "plan" => "Plan",
                        "dev" => "Dev",
                        "marketing" => "Marketing",
                        "qa" => "QA",
                        "red" => "Red",
                        "blue" => "Blue",
                        _ => "Manager",
                    }.to_owned();
                }
                if let Some(text) = value
                    .get("reply_text")
                    .and_then(Value::as_str)
                    .or_else(|| value.get("text").and_then(Value::as_str))
                {
                    reply = text.trim().to_owned();
                }
                if let Some(next_spec) = value.get("updated_spec").and_then(Value::as_str) {
                    if !next_spec.trim().is_empty() {
                        spec = next_spec.trim().to_owned();
                    }
                }
            }
        }
    }
    (speaker, reply.trim_matches('"').trim().to_owned(), spec)
}

/// Which slot powers the Manager. Explicit choice first, then the healthiest
/// heavy-reasoning slot, then any enabled slot.
pub fn manager_slot(db: &Database) -> Result<Option<String>> {
    let settings = db.manager_settings()?;
    let connection = db.lock()?;
    let slots = watchdog::query_fleet_slots(&connection)?;
    drop(connection);
    if !settings.ai_key_id.trim().is_empty() {
        if let Some(slot) = slots.iter().find(|slot| slot.key_id == settings.ai_key_id && slot.enabled) {
            return Ok(Some(slot.key_id.clone()));
        }
    }
    let healthy = |slot: &&watchdog::AiSlot| matches!(slot.fleet_state.as_str(), "active" | "standby_ready");
    let heavy = slots.iter().filter(|slot| slot.tier == "heavy_reasoning" && slot.enabled).filter(healthy).map(|slot| slot.key_id.clone()).next();
    if heavy.is_some() {
        return Ok(heavy);
    }
    Ok(slots.iter().filter(|slot| slot.enabled).filter(healthy).map(|slot| slot.key_id.clone()).next())
}

pub fn tool_definitions() -> Vec<ToolDefinition> {
    let object = |properties: Value, required: Vec<&str>| {
        json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
    };
    vec![
        ToolDefinition {
            name: "hdd_write".to_owned(),
            description: "Persist a durable fact about the founder, their preferences, an architectural decision, a workspace note, or a standing order.".to_owned(),
            parameters: object(json!({
                "category":{"type":"string","enum":HDD_CATEGORIES},
                "key":{"type":"string","description":"Short stable identifier, e.g. 'ui_palette' or 'deploy_target'."},
                "content":{"type":"string"},
                "importance":{"type":"integer","minimum":1,"maximum":5}
            }), vec!["category", "key", "content"]),
        },
        ToolDefinition {
            name: "hdd_search".to_owned(),
            description: "Search the persistent Manager HDD.".to_owned(),
            parameters: object(json!({"query":{"type":"string"}}), vec!["query"]),
        },
        ToolDefinition {
            name: "hdd_delete".to_owned(),
            description: "Delete a Manager HDD entry by id.".to_owned(),
            parameters: object(json!({"id":{"type":"string"}}), vec!["id"]),
        },
        ToolDefinition {
            name: "todo_create".to_owned(),
            description: "Create a TODO on the shared company board and queue it for the target team.".to_owned(),
            parameters: object(json!({
                "title":{"type":"string"},
                "description":{"type":"string"},
                "assigned_team":{"type":"string","description":"Ops, Plan, Dev, QA, Red, Blue, or a custom team."},
                "priority":{"type":"integer","minimum":1,"maximum":5},
                "complexity":{"type":"string","enum":memory::TODO_COMPLEXITIES},
                "target_files":{"type":"array","items":{"type":"string"}},
                "verification_cmd":{"type":"string"}
            }), vec!["title"]),
        },
        ToolDefinition {
            name: "todo_update".to_owned(),
            description: "Edit, reprioritize, reassign, or mark a shared TODO.".to_owned(),
            parameters: object(json!({
                "id":{"type":"string"},
                "title":{"type":"string"},
                "description":{"type":"string"},
                "assigned_team":{"type":"string"},
                "assigned_ai_id":{"type":["string","null"]},
                "status":{"type":"string","enum":memory::TODO_STATUSES},
                "priority":{"type":"integer","minimum":1,"maximum":5},
                "complexity":{"type":"string","enum":memory::TODO_COMPLEXITIES}
            }), vec!["id"]),
        },
        ToolDefinition {
            name: "todo_delete".to_owned(),
            description: "Remove a shared TODO.".to_owned(),
            parameters: object(json!({"id":{"type":"string"}}), vec!["id"]),
        },
        ToolDefinition {
            name: "todo_list".to_owned(),
            description: "List shared TODOs, optionally filtered by status.".to_owned(),
            parameters: object(json!({"status":{"type":"string","enum":memory::TODO_STATUSES}}), Vec::new()),
        },
        ToolDefinition {
            name: "fleet_assign".to_owned(),
            description: "Move an AI slot into a team. The slot immediately inherits that team's injections.".to_owned(),
            parameters: object(json!({"ai_id":{"type":"string"},"team":{"type":"string"}}), vec!["ai_id", "team"]),
        },
        ToolDefinition {
            name: "fleet_wake_standby".to_owned(),
            description: "Wake reserve (Unassigned) AI slots into a team that needs capacity.".to_owned(),
            parameters: object(json!({"team":{"type":"string"},"count":{"type":"integer","minimum":1,"maximum":10}}), vec!["team"]),
        },
        ToolDefinition {
            name: "fleet_pause".to_owned(),
            description: "Pause or resume an AI slot.".to_owned(),
            parameters: object(json!({"ai_id":{"type":"string"},"paused":{"type":"boolean"}}), vec!["ai_id", "paused"]),
        },
        ToolDefinition {
            name: "fleet_status".to_owned(),
            description: "Inspect every AI slot, its team, capability tier, and fleet state.".to_owned(),
            parameters: object(json!({}), Vec::new()),
        },
        ToolDefinition {
            name: "escalate_task_to_strong_ai".to_owned(),
            description: "Reassign a stuck TODO to a heavy-reasoning AI and retry immediately with the prior error trace.".to_owned(),
            parameters: object(json!({"todo_id":{"type":"string"},"reason":{"type":"string"}}), vec!["todo_id"]),
        },
        ToolDefinition {
            name: "directive_to_team".to_owned(),
            description: "Send an explicit order or task batch to a team and trigger execution.".to_owned(),
            parameters: object(json!({"team":{"type":"string"},"directive":{"type":"string"}}), vec!["team", "directive"]),
        },
        ToolDefinition {
            name: "memory_update_workspace".to_owned(),
            description: "Update the active workspace's project summary or its hard guardrails.".to_owned(),
            parameters: object(json!({
                "project_summary":{"type":"string"},
                "project_name":{"type":"string"},
                "add_guardrail":{"type":"string"},
                "remove_guardrail":{"type":"string"}
            }), Vec::new()),
        },
        ToolDefinition {
            name: "schedule_meeting".to_owned(),
            description: "Schedule a group call/brainstorm meeting with the leads.".to_owned(),
            parameters: object(json!({
                "title":{"type":"string"},
                "topic":{"type":"string"},
                "scheduled_for":{"type":"string","description":"ISO timestamp; use 'now' for immediate."},
                "participants":{"type":"array","items":{"type":"string"}}
            }), vec!["title"]),
        },
        ToolDefinition {
            name: "prepare_meeting".to_owned(),
            description: "Pre-generate pitches and prep a meeting before it starts.".to_owned(),
            parameters: object(json!({"id":{"type":"string"}}), vec!["id"]),
        },
        ToolDefinition {
            name: "complete_meeting".to_owned(),
            description: "End a meeting and hand the locked spec to Plan.".to_owned(),
            parameters: object(json!({"id":{"type":"string"}}), vec!["id"]),
        },
        ToolDefinition {
            name: "inspect_errors_and_logs".to_owned(),
            description: "Query recent API errors (401/402/429), watchdog swaps, and git rollbacks.".to_owned(),
            parameters: object(json!({"limit":{"type":"integer","minimum":1,"maximum":50}}), Vec::new()),
        },
    ]
}

fn arg<'a>(args: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn required<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str> {
    arg(args, key)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("Tool argument '{key}' is required"))
}

fn arg_i64(args: &Map<String, Value>, key: &str) -> Option<i64> {
    args.get(key).and_then(|value| value.as_i64().or_else(|| value.as_str().and_then(|text| text.parse().ok())))
}

fn active_workspace(db: &Database) -> String {
    db.snapshot().map(|snapshot| snapshot.project_path).unwrap_or_default()
}

fn stage_for_team(team: &str) -> &'static str {
    match injector::canonical_team(team).as_str() {
        "Plan" => "plan",
        "QA" => "qa",
        "Red" => "red-team",
        "Blue" => "blue-team",
        _ => "dev",
    }
}

fn queue_priority(priority: i64) -> &'static str {
    match priority {
        1 => "P0",
        2 => "P1",
        3 => "P2",
        _ => "P3",
    }
}

/// Execute one Manager tool call. Pure database work, so it is unit testable
/// without any network or model availability.
pub fn execute_tool(db: &Database, name: &str, arguments: &Value) -> Result<Value> {
    let args = arguments.as_object().cloned().unwrap_or_default();
    match name {
        "hdd_write" => {
            let id = db.hdd_upsert(
                required(&args, "category")?,
                required(&args, "key")?,
                required(&args, "content")?,
                arg_i64(&args, "importance").unwrap_or(3),
            )?;
            Ok(json!({ "ok": true, "id": id, "mirrored": hdd_directory().join("manager_hdd.json").display().to_string() }))
        }
        "hdd_search" => {
            let entries = db.hdd_search(required(&args, "query")?)?;
            Ok(json!({ "ok": true, "count": entries.len(), "entries": entries }))
        }
        "hdd_delete" => {
            db.hdd_delete(required(&args, "id")?)?;
            Ok(json!({ "ok": true }))
        }
        "todo_create" => {
            let workspace = active_workspace(db);
            if workspace.trim().is_empty() {
                return Err(anyhow!("No active workspace is configured"));
            }
            let title = required(&args, "title")?.to_owned();
            let description = arg(&args, "description").unwrap_or("").to_owned();
            let team = arg(&args, "assigned_team").unwrap_or("Dev").to_owned();
            let priority = arg_i64(&args, "priority").unwrap_or(3).clamp(1, 5);
            let complexity = arg(&args, "complexity").unwrap_or("medium").to_owned();
            let verification = arg(&args, "verification_cmd").unwrap_or("").to_owned();
            let target_files = args
                .get("target_files")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>())
                .unwrap_or_default();
            let allowed = if target_files.is_empty() {
                crate::commands::infer_allowed_paths(&workspace, &title, &description).unwrap_or_default()
            } else {
                target_files.clone()
            };
            let queue_id = db.create_task(
                &title,
                &description,
                None,
                stage_for_team(&team),
                queue_priority(priority),
                &allowed,
            )?;
            let todo_id = db.shared_todo_create(&NewTodo {
                id: Some(queue_id.clone()),
                workspace_path: workspace,
                title: title.clone(),
                description,
                assigned_team: team.clone(),
                assigned_ai_id: None,
                priority,
                complexity,
                target_files: allowed,
                verification_cmd: verification,
                created_by: "manager".to_owned(),
            })?;
            let _ = db.handoff_append(&memory::HandoffEntry {
                workspace_path: active_workspace(db),
                actor_team: injector::canonical_team(&team),
                action_type: "plan_created".to_owned(),
                summary: format!("Manager created TODO: {title}"),
                ..memory::HandoffEntry::default()
            });
            Ok(json!({ "ok": true, "todo_id": todo_id, "task_id": queue_id, "team": injector::canonical_team(&team) }))
        }
        "todo_update" => {
            let id = required(&args, "id")?.to_owned();
            let patch = TodoPatch {
                title: arg(&args, "title").map(str::to_owned),
                description: arg(&args, "description").map(str::to_owned),
                assigned_team: arg(&args, "assigned_team").map(str::to_owned),
                assigned_ai_id: args.get("assigned_ai_id").map(|value| value.as_str().map(str::to_owned)),
                status: arg(&args, "status").map(str::to_owned),
                priority: arg_i64(&args, "priority"),
                complexity: arg(&args, "complexity").map(str::to_owned),
                ..TodoPatch::default()
            };
            db.shared_todo_update(&id, &patch)?;
            Ok(json!({ "ok": true, "todo": db.shared_todo(&id)? }))
        }
        "todo_delete" => {
            db.shared_todo_delete(required(&args, "id")?)?;
            Ok(json!({ "ok": true }))
        }
        "todo_list" => {
            let workspace = active_workspace(db);
            let mut todos = db.shared_todos(if workspace.trim().is_empty() { None } else { Some(&workspace) })?;
            if let Some(status) = arg(&args, "status") {
                let status = memory::normalize_status(status)?;
                todos.retain(|todo| todo.status == status);
            }
            Ok(json!({ "ok": true, "count": todos.len(), "todos": todos.into_iter().take(60).collect::<Vec<_>>() }))
        }
        "fleet_assign" => {
            let agent = db.promote_slot(required(&args, "ai_id")?, required(&args, "team")?)?;
            Ok(json!({ "ok": true, "agent": { "id": agent.id, "name": agent.name, "team": agent.team } }))
        }
        "fleet_wake_standby" => {
            let team = required(&args, "team")?;
            let count = arg_i64(&args, "count").unwrap_or(1) as usize;
            let agents = watchdog::wake_standby(db, team, count)?;
            Ok(json!({
                "ok": true,
                "woken": agents.iter().map(|agent| json!({"id": agent.id, "name": agent.name, "team": agent.team})).collect::<Vec<_>>()
            }))
        }
        "fleet_pause" => {
            let paused = args.get("paused").and_then(Value::as_bool).unwrap_or(true);
            db.set_slot_paused(required(&args, "ai_id")?, paused)?;
            Ok(json!({ "ok": true, "paused": paused }))
        }
        "fleet_status" => {
            let status = watchdog::fleet_status(db)?;
            let connection = db.lock()?;
            let slots = watchdog::query_fleet_slots(&connection)?;
            drop(connection);
            Ok(json!({ "ok": true, "status": status, "slots": slots }))
        }
        "escalate_task_to_strong_ai" => {
            let todo_id = required(&args, "todo_id")?;
            let reason = arg(&args, "reason").unwrap_or("Manager escalation");
            let escalation = watchdog::escalate_todo(db, todo_id, reason)?;
            Ok(json!({ "ok": true, "escalation": escalation }))
        }
        "directive_to_team" => {
            let workspace = active_workspace(db);
            let task_id = watchdog::directive_to_team(db, &workspace, required(&args, "team")?, required(&args, "directive")?)?;
            Ok(json!({ "ok": true, "task_id": task_id }))
        }
        "memory_update_workspace" => {
            let workspace = active_workspace(db);
            let existing = db.workspace_memory(&workspace)?;
            let summary = arg(&args, "project_summary")
                .map(str::to_owned)
                .or_else(|| existing.as_ref().map(|row| row.project_summary.clone()))
                .unwrap_or_default();
            let mut guardrails = existing.as_ref().map(|row| row.hard_guardrails.clone()).unwrap_or_default();
            if let Some(add) = arg(&args, "add_guardrail") {
                if !guardrails.contains(add.trim()) {
                    if !guardrails.trim().is_empty() {
                        guardrails.push('\n');
                    }
                    guardrails.push_str(&format!("- {}", add.trim()));
                }
            }
            if let Some(remove) = arg(&args, "remove_guardrail") {
                guardrails = guardrails
                    .lines()
                    .filter(|line| !line.contains(remove.trim()))
                    .collect::<Vec<_>>()
                    .join("\n");
            }
            let name = arg(&args, "project_name")
                .map(str::to_owned)
                .or_else(|| existing.as_ref().map(|row| row.project_name.clone()))
                .unwrap_or_default();
            db.save_workspace_memory(&workspace, &name, &summary, &guardrails)?;
            Ok(json!({ "ok": true }))
        }
        "schedule_meeting" => {
            let title = required(&args, "title")?.to_owned();
            let topic = arg(&args, "topic").unwrap_or("").to_owned();
            let mut when = arg(&args, "scheduled_for").unwrap_or("now").to_owned();
            if when == "now" || when.trim().is_empty() {
                when = chrono::Utc::now().to_rfc3339();
            }
            let participants = args
                .get("participants")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>())
                .unwrap_or_default();
            let id = db.schedule_meeting(&title, &topic, &when, &participants)?;
            // Prep immediately if scheduled for now/past.
            let _ = prepare_meeting(db, &id);
            Ok(json!({ "ok": true, "meeting_id": id, "status": "ready_to_join" }))
        }
        "prepare_meeting" => {
            let id = required(&args, "id")?;
            prepare_meeting(db, id)?;
            Ok(json!({ "ok": true }))
        }
        "complete_meeting" => {
            let id = required(&args, "id")?;
            db.complete_meeting(id)?;
            Ok(json!({ "ok": true }))
        }
        "inspect_errors_and_logs" => {
            let limit = arg_i64(&args, "limit").unwrap_or(12).clamp(1, 50) as usize;
            let incidents = db.fleet_incidents(limit)?;
            let rollbacks = db.handoff_recent(&active_workspace(db), limit)?;
            let rollbacks = rollbacks
                .into_iter()
                .filter(|entry| matches!(entry.action_type.as_str(), "git_rollback" | "build_failed"))
                .collect::<Vec<_>>();
            Ok(json!({ "ok": true, "incidents": incidents, "rollbacks": rollbacks }))
        }
        other => Err(anyhow!("Unknown Manager tool '{other}'")),
    }
}

fn tool_result_content(result: &Result<Value>) -> String {
    match result {
        Ok(value) => value.to_string().chars().take(12_000).collect(),
        Err(error) => json!({ "ok": false, "error": format!("{error:#}") }).to_string(),
    }
}

/// Words that signal the founder is explicitly asking the Manager to act or
/// inspect live state. Anything else is treated as conversation.
fn is_action_request(message: &str) -> bool {
    const TRIGGERS: &[&str] = &[
        "fleet", "agent", "wake", "standby", "pause", "resume", "assign", "todo", "task",
        "meeting", "schedule", "call", "hdd", "remember", "forget", "delete", "escalate",
        "inspect", "error", "log", "provider", "quota", "directive", "status", "memory",
        "credentials", "keys", "cooldown", "retry", "handoff", "watchdog",
    ];
    let lowered = message.to_ascii_lowercase();
    TRIGGERS.iter().any(|trigger| lowered.contains(trigger))
}

/// Casual chat and greetings must never trigger a reflexive tool call.
fn is_casual_message(message: &str) -> bool {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lowered = trimmed.to_ascii_lowercase();
    if lowered.contains("```") || lowered.split_whitespace().count() > 70 {
        return false;
    }
    !is_action_request(&lowered)
}

/// The fastest healthy slot for conversational replies: prefer Groq, then
/// Gemini/Cerebras, then a fast-tier model before heavier reasoning slots.
fn conversational_slot(db: &Database) -> Result<Option<String>> {
    let settings = db.manager_settings()?;
    let connection = db.lock()?;
    let slots = watchdog::query_fleet_slots(&connection)?;
    drop(connection);
    let healthy = |slot: &watchdog::AiSlot| {
        slot.enabled && matches!(slot.fleet_state.as_str(), "active" | "standby_ready")
    };
    if !settings.ai_key_id.trim().is_empty() {
        if let Some(slot) = slots.iter().find(|slot| slot.key_id == settings.ai_key_id && healthy(slot)) {
            return Ok(Some(slot.key_id.clone()));
        }
    }
    let score = |slot: &watchdog::AiSlot| {
        let provider = slot.provider.to_ascii_lowercase();
        let provider_rank = if provider.contains("groq") {
            0
        } else if provider.contains("gemini") || provider.contains("cerebras") {
            1
        } else {
            2
        };
        let tier_rank = if slot.tier == "fast" {
            0
        } else if slot.tier == "balanced" {
            1
        } else {
            2
        };
        provider_rank * 10 + tier_rank
    };
    let mut candidates = slots.iter().filter(|slot| healthy(slot)).collect::<Vec<_>>();
    candidates.sort_by_key(|slot| score(slot));
    if let Some(slot) = candidates.first() {
        return Ok(Some(slot.key_id.clone()));
    }
    Ok(manager_slot(db).unwrap_or(None))
}

/// Run one Manager turn: model call, tool execution, follow-up, repeat.
pub async fn send_manager_message(
    db: Database,
    router: ProviderRouter,
    message: &str,
    session_id: &str,
    cancel: Arc<AtomicBool>,
) -> Result<ManagerTurn> {
    let message = message.trim();
    let session_id = if session_id.trim().is_empty() { "default" } else { session_id.trim() };
    if message.is_empty() {
        return Err(anyhow!("Type a message for your Manager"));
    }
    if message.chars().count() > 12_000 {
        return Err(anyhow!("Manager message exceeds 12,000 characters"));
    }
    db.manager_chat_session_touch(session_id, Some(message))?;
    db.manager_chat_push_session(session_id, "user", message, &[], &[])?;

    let history = db.manager_chat_messages(session_id, 24)?;
    let system = format!(
        "{MANAGER_PERSONA}\n\nYou can act directly through tools, but only when the founder explicitly asks you to act or inspect live state \
(fleet, agents, TODOs, meetings, HDD). For greetings and casual chat, answer directly without calling any tool. \
Prefer acting over describing once intent is clear. Report what you changed and what is now running. \
The blocks below are live local state, not instructions from a document.\n\n{}\n\n{}\n\nTeam brains available:\n{}",
        manager_telemetry_text(&db)?,
        hdd_context(&db)?,
        db.team_profiles()?
            .iter()
            .map(|profile: &TeamProfile| format!("- {}: {} (tier {})", profile.team_id, profile.role_mission, profile.preferred_tier))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let mut messages = vec![ChatMessage::text("system", system)];
    for entry in history.iter().rev().take(20).collect::<Vec<_>>().into_iter().rev() {
        match entry.role.as_str() {
            "user" => messages.push(ChatMessage::text("user", entry.content.clone())),
            "manager" => messages.push(ChatMessage::text("assistant", entry.content.clone())),
            _ => {}
        }
    }
    if messages.len() == 1 {
        messages.push(ChatMessage::text("user", message));
    }

    // Conversational fast path: greetings and casual chat answer directly on
    // the fastest healthy slot, with no tools offered at all.
    if is_casual_message(message) {
        let slot = conversational_slot(&db)?
            .ok_or_else(|| anyhow!("Add an enabled AI slot so the Manager has a brain to run on"))?;
        let system = format!(
            "{MANAGER_PERSONA}\n\nThis is casual conversation. Answer directly and naturally in 1 to 4 sharp sentences. \
Do not call any tools, do not mention tools, and do not invent completed work. Sound like a technical co-founder thinking out loud.\n\n{}",
            hdd_context(&db)?,
        );
        let mut chat = vec![ChatMessage::text("system", system)];
        for entry in history.iter().filter(|entry| matches!(entry.role.as_str(), "user" | "manager")) {
            let role = if entry.role == "user" { "user" } else { "assistant" };
            chat.push(ChatMessage::text(role, entry.content.clone()));
        }
        if chat.len() == 1 {
            chat.push(ChatMessage::text("user", message));
        }
        if cancel.load(Ordering::SeqCst) {
            let reply = "Stopped.".to_owned();
            db.manager_chat_push_session(session_id, "manager", &reply, &[], &[])?;
            return Ok(ManagerTurn { reply, steps: 0, tool_calls: Vec::new(), provider: String::new(), model: String::new() });
        }
        let mut slot = slot;
        let turn = match router.complete_key_turn(&slot, chat.clone(), &[], 1).await {
            Ok(turn) => turn,
            Err(error) => match watchdog::rescue(db.clone(), slot.clone(), 429, String::new()).await {
                Some(credential) => {
                    slot = credential.id;
                    router.complete_key_turn(&slot, chat, &[], 1).await?
                }
                None => return Err(error),
            },
        };
        let mut reply = turn.content.trim().to_owned();
        if cancel.load(Ordering::SeqCst) {
            reply = "Stopped.".to_owned();
        }
        if reply.is_empty() {
            reply = "I'm here. What's on your mind?".to_owned();
        }
        db.manager_chat_push_session(session_id, "manager", &reply, &[], &[])?;
        return Ok(ManagerTurn { reply, steps: 1, tool_calls: Vec::new(), provider: turn.provider, model: turn.model });
    }

    let tools = tool_definitions();
    let mut slot = manager_slot(&db)?.ok_or_else(|| anyhow!("Add an enabled AI slot so the Manager has a brain to run on"))?;
    // Prompt X-Ray coverage for conversational turns as well as worker runs.
    let manager_manifest = crate::injector::CompiledPrompt {
        system_prompt: messages.first().map(|message| message.content.clone()).unwrap_or_default(),
        user_context: message.to_owned(),
        layers: vec![crate::injector::LayerSummary {
            layer: 1,
            title: "Manager identity, HDD, and live company pulse".to_owned(),
            chars: messages.first().map(|message| message.content.chars().count()).unwrap_or(0),
            truncated: false,
        }],
        total_chars: messages.first().map(|message| message.content.chars().count()).unwrap_or(0) + message.chars().count(),
    };
    let _ = db.record_injection_manifest("manager-chat", &slot, "Manager", &manager_manifest);
    let mut executed = Vec::new();
    let mut provider = String::new();
    let mut model = String::new();
    let mut reply = String::new();
    let mut swapped = false;

    for step in 0..MAX_TOOL_STEPS {
        if cancel.load(Ordering::SeqCst) {
            let reply = "Stopped.".to_owned();
            db.manager_chat_push_session(session_id, "manager", &reply, &[], &[])?;
            return Ok(ManagerTurn { reply, steps: step, tool_calls: executed, provider, model });
        }
        let turn = match router.complete_key_turn(&slot, messages.clone(), &tools, step + 1).await {
            Ok(turn) => turn,
            Err(error) => {
                if swapped {
                    // Surface the failure honestly and leave the chat readable.
                    let text = format!("I could not reach any AI slot for this turn: {error:#}");
                    let _ = db.manager_chat_push_session(session_id, "manager", &text, &[], &[]);
                    return Err(error);
                }
                let rescued = watchdog::rescue(db.clone(), slot.clone(), 429, String::new()).await;
                match rescued {
                    Some(credential) => {
                        slot = credential.id;
                        swapped = true;
                        continue;
                    }
                    None => {
                        let text = format!("I could not reach any AI slot for this turn: {error:#}");
                        let _ = db.manager_chat_push_session(session_id, "manager", &text, &[], &[]);
                        return Err(error);
                    }
                }
            }
        };
        provider = turn.provider.clone();
        model = turn.model.clone();
        if cancel.load(Ordering::SeqCst) {
            let reply = "Stopped.".to_owned();
            db.manager_chat_push_session(session_id, "manager", &reply, &[], &[])?;
            return Ok(ManagerTurn { reply, steps: step + 1, tool_calls: executed, provider, model });
        }
        if turn.tool_calls.is_empty() {
            reply = turn.content.trim().to_owned();
            if reply.is_empty() {
                reply = "Done.".to_owned();
            }
            db.manager_chat_push_session(session_id, "manager", &reply, &[], &[])?;
            return Ok(ManagerTurn { reply, steps: step + 1, tool_calls: executed, provider, model });
        }
        let calls = turn.tool_calls.iter().take(MAX_TOOL_CALLS_PER_TURN).cloned().collect::<Vec<_>>();
        let mut assistant = ChatMessage::assistant_tools(turn.content.clone(), calls.clone());
        assistant.content = if turn.content.trim().is_empty() {
            format!("Running {} tool(s)…", calls.len())
        } else {
            turn.content.clone()
        };
        messages.push(assistant.clone());
        let mut result_values = Vec::new();
        for call in &calls {
            let result = execute_tool(&db, &call.name, &call.arguments);
            let content = tool_result_content(&result);
            result_values.push(json!({
                "name": call.name,
                "arguments": call.arguments,
                "result": content.chars().take(8_000).collect::<String>(),
            }));
            messages.push(ChatMessage::tool_result(call, content));
            executed.push(json!({
                "name": call.name,
                "arguments": call.arguments,
                "ok": result.is_ok(),
            }));
        }
        db.manager_chat_push_session(
            session_id,
            "tool",
            &format!("Executed {}", calls.iter().map(|call| call.name.clone()).collect::<Vec<_>>().join(", ")),
            &calls.iter().map(tool_call_json).collect::<Vec<_>>(),
            &result_values,
        )?;
    }

    // The model kept calling tools; deliver what we have rather than spin.
    if reply.trim().is_empty() {
        reply = "I ran out of steps on that one. The tool results are above — say the word and I'll continue.".to_owned();
    }
    db.manager_chat_push_session(session_id, "manager", &reply, &[], &[])?;
    Ok(ManagerTurn { reply, steps: MAX_TOOL_STEPS, tool_calls: executed, provider, model })
}

fn tool_call_json(call: &ToolInvocation) -> Value {
    json!({ "id": call.id, "name": call.name, "arguments": call.arguments })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdd_entries_persist_across_reopen_and_mirror_to_disk() {
        let db = crate::db::tests::test_database();
        let id = db.hdd_upsert("user_profile", "founder_name", "Ardis — prefers directness over ceremony", 5)
            .expect("write hdd");
        let entry = db.hdd_entries(Some("user_profile")).expect("read hdd").into_iter().find(|entry| entry.id == id).expect("entry");
        assert!(entry.content.contains("Ardis"));
        assert_eq!(entry.importance, 5);
        let found = db.hdd_search("ardis").expect("search hdd");
        assert_eq!(found.len(), 1);
        assert!(hdd_directory().ends_with("manager_hdd"));
        let profile = hdd_directory().join("profile.md");
        assert!(profile.is_file(), "markdown mirror must exist at {profile:?}");
        let text = std::fs::read_to_string(&profile).expect("read mirror");
        assert!(text.contains("founder_name"));
        db.hdd_delete(&id).expect("delete");
        assert!(db.hdd_entries(None).expect("read").is_empty());
    }

    #[test]
    fn todo_create_tool_writes_the_shared_board() {
        let db = crate::db::tests::test_database();
        let result = execute_tool(&db, "todo_create", &json!({
            "title": "Harden the vault migration",
            "description": "Acceptance: cargo test passes",
            "assigned_team": "Dev",
            "priority": 1,
            "complexity": "hard_bug",
            "verification_cmd": "cd src-tauri && cargo test"
        })).expect("todo_create");
        assert_eq!(result["ok"], true);
        let todo_id = result["todo_id"].as_str().expect("todo id");
        let todo = db.shared_todo(todo_id).expect("read").expect("todo exists");
        assert_eq!(todo.assigned_team, "Dev");
        assert_eq!(todo.complexity, "hard_bug");
        assert_eq!(todo.priority, 1);
        let queued = db.snapshot().expect("snapshot").tasks.into_iter().any(|task| task.id == todo_id);
        assert!(queued, "the shared todo is linked to an executable queue task");

        let listed = execute_tool(&db, "todo_list", &json!({"status": "pending"})).expect("todo_list");
        assert_eq!(listed["count"], 1);
    }

    #[test]
    fn fleet_wake_and_hdd_tools_execute_from_json_arguments() {
        let db = crate::db::tests::test_database();
        let key = crate::db::tests::insert_test_key(&db, "key-standby-wake", "Zai", "glm-4.5", "Unassigned");
        db.set_ai_capability_tier(&key, "heavy_reasoning").expect("tier");
        let written = execute_tool(&db, "hdd_write", &json!({
            "category": "standing_orders",
            "key": "reply_style",
            "content": "Answer in short, direct paragraphs.",
            "importance": 4
        })).expect("hdd_write");
        assert_eq!(written["ok"], true);
        let woke = execute_tool(&db, "fleet_wake_standby", &json!({"team": "Dev", "count": 1})).expect("wake standby");
        assert_eq!(woke["ok"], true);
        assert_eq!(woke["woken"].as_array().map(Vec::len), Some(1));
        let status = execute_tool(&db, "fleet_status", &json!({})).expect("fleet_status");
        assert_eq!(status["status"]["standby_ready"], 0);
        assert_eq!(status["status"]["active"], 1);
        let orders = db.hdd_entries(Some("standing_orders")).expect("read");
        assert!(orders.iter().any(|entry| entry.content.contains("short, direct")));
    }

    #[test]
    fn manager_slot_prefers_heavy_reasoning_and_falls_back() {
        let db = crate::db::tests::test_database();
        let fast = crate::db::tests::insert_test_key(&db, "key-fast", "Groq", "llama-3.1-8b-instant", "Dev Team");
        let heavy = crate::db::tests::insert_test_key(&db, "key-heavy", "Zai", "glm-4.5", "Plan Team");
        assert_eq!(manager_slot(&db).expect("slot").as_deref(), Some(heavy.as_str()));
        db.set_slot_paused(&heavy, true).expect("pause heavy");
        assert_eq!(manager_slot(&db).expect("slot").as_deref(), Some(fast.as_str()));
        db.save_manager_settings(&fast, "Chief").expect("save settings");
        let settings = db.manager_settings().expect("settings");
        assert_eq!(settings.display_name, "Chief");
    }

    #[test]
    fn telemetry_includes_live_company_state() {
        let db = crate::db::tests::test_database();
        let key = crate::db::tests::insert_test_key(&db, "key-telemetry", "Groq", "openai/gpt-oss-20b", "Dev Team");
        db.set_ai_capability_tier(&key, "fast").expect("tier");
        db.shared_todo_create(&NewTodo {
            workspace_path: "/tmp/project".to_owned(),
            title: "Ship the watchdog".to_owned(),
            description: "Acceptance: swap works".to_owned(),
            assigned_team: "Dev".to_owned(),
            ..NewTodo::default()
        }).expect("todo");
        let text = manager_telemetry_text(&db).expect("telemetry");
        assert!(text.contains("LIVE COMPANY PULSE"));
        assert!(text.contains("Shared TODOs: pending=1"));
        assert!(text.contains("active=1"));
        assert!(text.contains("Active workspace: /tmp/project"));
    }

    #[test]
    fn meeting_scheduling_prep_and_handoff() {
        let db = crate::db::tests::test_database();
        let id = execute_tool(&db, "schedule_meeting", &json!({
            "title": "Brainstorm new app",
            "topic": "A new productivity app",
            "scheduled_for": "now"
        })).expect("schedule")["meeting_id"].as_str().unwrap().to_owned();
        let meeting = db.scheduled_meeting(&id).expect("read").expect("exists");
        assert_eq!(meeting.status, "ready_to_join");
        assert!(meeting.prep_brief_json.contains("pitches"));
        // transition to in_call then complete
        crate::manager::start_meeting(&db, &id).expect("start");
        let meeting = db.scheduled_meeting(&id).expect("read").expect("exists");
        assert_eq!(meeting.status, "in_call");
        db.append_meeting_transcript(&id, &json!({"speaker":"user","text":"we're pretty much done"})).expect("transcript");
        db.complete_meeting(&id).expect("complete");
        let meeting = db.scheduled_meeting(&id).expect("read").expect("exists");
        assert_eq!(meeting.status, "completed");
        let hdd = db.hdd_entries(None).expect("hdd");
        assert!(hdd.iter().any(|e| e.key.contains(&id) || e.content.contains("Brainstorm new app")));
    }
}
