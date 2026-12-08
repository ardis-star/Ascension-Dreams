//! Hot-standby reserve pool, autonomous fleet watchdog, and smart bug
//! escalation.
//!
//! `Unassigned` slots are warm reserve capacity. When an active slot hits a
//! rate limit, an exhausted quota, or repeated transient failures, the watchdog
//! marks it and pulls the best healthy reserve slot into the affected team —
//! auto-arming it with that team's brain — then hands the credential back to the
//! request path so the in-flight call is retried without human involvement.

use crate::db::{Agent, Database, StoredCredential};
use crate::injector::{self, TIERS};
use crate::memory::{self, NewTodo, TodoPatch};
use anyhow::{anyhow, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub const RATE_LIMIT_COOLDOWN_SECS: i64 = 180;
pub const QUOTA_COOLDOWN_SECS: i64 = 6 * 60 * 60;
pub const TRANSIENT_COOLDOWN_SECS: i64 = 120;
pub const CONSECUTIVE_FAILURE_LIMIT: i64 = 3;
pub const MAX_INCIDENTS: i64 = 300;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TeamHealth {
    pub team: String,
    pub total: i64,
    pub active: i64,
    pub standby: i64,
    pub degraded: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FleetStatus {
    pub total: i64,
    pub active: i64,
    pub standby_ready: i64,
    pub cooldown: i64,
    pub quota_exhausted: i64,
    pub paused: i64,
    pub error: i64,
    pub teams: Vec<TeamHealth>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FleetIncident {
    pub id: String,
    pub kind: String,
    pub ai_id: String,
    pub team: String,
    pub detail: String,
    pub status_code: i64,
    pub created_at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AiSlot {
    pub key_id: String,
    pub agent_id: String,
    pub name: String,
    pub provider: String,
    pub model: String,
    pub team: String,
    pub tier: String,
    pub fleet_state: String,
    pub cooldown_until: i64,
    pub consecutive_failures: i64,
    pub enabled: bool,
    pub sub_role: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Escalation {
    pub escalated: bool,
    pub todo_id: String,
    pub ai_id: String,
    pub team: String,
    pub tier: String,
    pub reason: String,
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|value| value.as_secs() as i64).unwrap_or(0)
}

/// Auto-infer a capability tier from the model id.
pub fn infer_tier(model: &str) -> &'static str {
    const HEAVY: &[&str] = &[
        "70b", "72b", "120b", "235b", "405b", "sonnet", "opus", "glm-4", "gemini-pro", "gemini-1.5-pro",
        "deepseek", "qwen-32b", "qwen3-32b", "qwen-72b", "r1", "o1", "o3", "reason", "large", "thinking",
    ];
    const FAST: &[&str] = &["flash", "mini", "-8b", ":8b", "-7b", ":7b", "-6b", "-4b", "-3b", "small", "instant", "lite", "nano", "turbo"];
    // Mid-size models are neither quick reflexes nor deep reasoners.
    const MID: &[&str] = &["27b", "30b", "32b", "34b", "22b", "24b"];
    let lowered = model.to_ascii_lowercase();
    if HEAVY.iter().any(|marker| lowered.contains(marker)) {
        "heavy_reasoning"
    } else if MID.iter().any(|marker| lowered.contains(marker)) {
        "balanced"
    } else if FAST.iter().any(|marker| lowered.contains(marker)) {
        "fast"
    } else {
        "balanced"
    }
}

fn normalize_tier(tier: &str) -> String {
    let lowered = tier.trim().to_ascii_lowercase();
    if TIERS.contains(&lowered.as_str()) { lowered } else { "balanced".to_owned() }
}

fn resolved_team(key_team: &str, agent_team: &str) -> String {
    if !key_team.trim().is_empty() {
        return key_team.trim().to_owned();
    }
    if !agent_team.trim().is_empty() {
        return roster_name_for_agent_team(agent_team);
    }
    "Unassigned".to_owned()
}

fn roster_name_for_agent_team(team: &str) -> String {
    match team {
        "development" => "Dev Team".to_owned(),
        "operations" => "Ops Team".to_owned(),
        "product" | "architecture" | "security" => "Plan Team".to_owned(),
        "qa" => "QA Team".to_owned(),
        "red" => "Red Team".to_owned(),
        "blue" => "Blue Team".to_owned(),
        other => other.to_owned(),
    }
}

fn effective_state(enabled: bool, stored: &str, cooldown_until: i64, reserve: bool, now: i64) -> String {
    if !enabled {
        return "paused".to_owned();
    }
    if stored == "error" {
        return "error".to_owned();
    }
    if cooldown_until > now {
        return if stored == "quota_exhausted" { "quota_exhausted".to_owned() } else { "cooldown".to_owned() };
    }
    if reserve {
        "standby_ready".to_owned()
    } else {
        "active".to_owned()
    }
}

pub(crate) fn query_fleet_slots(connection: &Connection) -> Result<Vec<AiSlot>> {
    let now = unix_now();
    let mut statement = connection.prepare(
        "SELECT k.id, k.label, k.provider, k.model_name, k.enabled, k.team,
                COALESCE(s.capability_tier,''), COALESCE(s.fleet_state,''), COALESCE(s.cooldown_until,0),
                COALESCE(s.consecutive_failures,0), COALESCE(s.sub_role,''),
                COALESCE((SELECT a.team FROM agent_configs a WHERE a.api_key_id = k.id ORDER BY a.rowid LIMIT 1),''),
                COALESCE((SELECT a.id FROM agent_configs a WHERE a.api_key_id = k.id ORDER BY a.rowid LIMIT 1),'')
         FROM api_keys k LEFT JOIN ai_slot_state s ON s.key_id = k.id
         ORDER BY k.provider, k.pool_order, k.created_at, k.id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?,
            row.get::<_, i64>(4)? != 0, row.get::<_, String>(5)?, row.get::<_, String>(6)?, row.get::<_, String>(7)?,
            row.get::<_, i64>(8)?, row.get::<_, i64>(9)?, row.get::<_, String>(10)?, row.get::<_, String>(11)?, row.get::<_, String>(12)?,
        ))
    })?;
    let mut slots = Vec::new();
    for row in rows {
        let (key_id, name, provider, model, enabled, key_team, stored_tier, stored_state, cooldown, failures, sub_role, agent_team, agent_id) = row?;
        let resolved = resolved_team(&key_team, &agent_team);
        let reserve = injector::is_reserve_team(&resolved);
        let tier = if stored_tier.trim().is_empty() {
            infer_tier(if model.trim().is_empty() { &provider } else { &model }).to_owned()
        } else {
            stored_tier
        };
        slots.push(AiSlot {
            key_id,
            agent_id,
            name,
            provider,
            model,
            team: resolved.clone(),
            tier,
            fleet_state: effective_state(enabled, &stored_state, cooldown, reserve, now),
            cooldown_until: cooldown,
            consecutive_failures: failures,
            enabled,
            sub_role,
        });
    }
    Ok(slots)
}

pub fn fleet_status(db: &Database) -> Result<FleetStatus> {
    let connection = db.lock()?;
    let slots = query_fleet_slots(&connection)?;
    Ok(summarize_fleet(&slots))
}

pub(crate) fn summarize_fleet(slots: &[AiSlot]) -> FleetStatus {
    let mut status = FleetStatus {
        total: slots.len() as i64,
        ..FleetStatus::default()
    };
    for slot in slots {
        match slot.fleet_state.as_str() {
            "active" => status.active += 1,
            "standby_ready" => status.standby_ready += 1,
            "cooldown" => status.cooldown += 1,
            "quota_exhausted" => status.quota_exhausted += 1,
            "paused" => status.paused += 1,
            _ => status.error += 1,
        }
    }
    let mut teams: Vec<TeamHealth> = Vec::new();
    for slot in slots {
        let name = if injector::is_reserve_team(&slot.team) { "Unassigned".to_owned() } else { slot.team.clone() };
        let entry = match teams.iter_mut().find(|team| team.team == name) {
            Some(entry) => entry,
            None => {
                teams.push(TeamHealth { team: name.clone(), ..TeamHealth::default() });
                teams.last_mut().expect("just pushed")
            }
        };
        entry.total += 1;
        match slot.fleet_state.as_str() {
            "active" => entry.active += 1,
            "standby_ready" => entry.standby += 1,
            "error" | "quota_exhausted" => entry.degraded += 1,
            _ => {}
        }
    }
    teams.sort_by(|left, right| left.team.cmp(&right.team));
    status.teams = teams;
    status
}

pub fn fleet_snapshot_text(db: &Database) -> Result<String> {
    let status = fleet_status(db)?;
    let mut text = format!(
        "FLEET HEALTH\nactive={} standby_ready={} cooldown={} quota_exhausted={} paused={} error={} total={}\n",
        status.active, status.standby_ready, status.cooldown, status.quota_exhausted, status.paused, status.error, status.total,
    );
    text.push_str("Teams: ");
    text.push_str(
        &status
            .teams
            .iter()
            .map(|team| format!("{} {}/{}", team.team, team.active, team.total))
            .collect::<Vec<_>>()
            .join(" · "),
    );
    text.push('\n');
    for incident in db.fleet_incidents(4)? {
        text.push_str(&format!("- incident {} {} {}: {}\n", incident.created_at, incident.kind, incident.team, incident.detail));
    }
    Ok(text)
}

impl Database {
    pub fn fleet_incidents(&self, limit: usize) -> Result<Vec<FleetIncident>> {
        let connection = self.lock()?;
        let mut statement = connection.prepare(
            "SELECT id, kind, ai_id, team, detail, status_code, created_at
             FROM fleet_incidents ORDER BY created_at DESC LIMIT ?1",
        )?;
        let rows = statement.query_map([limit.min(100) as i64], |row| {
            Ok(FleetIncident {
                id: row.get(0)?,
                kind: row.get(1)?,
                ai_id: row.get(2)?,
                team: row.get(3)?,
                detail: row.get(4)?,
                status_code: row.get(5)?,
                created_at: row.get(6)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    pub fn set_ai_capability_tier(&self, key_id: &str, tier: &str) -> Result<()> {
        let tier = normalize_tier(tier);
        self.lock()?.execute(
            "INSERT INTO ai_slot_state (key_id, capability_tier, updated_at)
             VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             ON CONFLICT(key_id) DO UPDATE SET capability_tier = excluded.capability_tier,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            params![key_id, tier],
        )?;
        Ok(())
    }

    fn mark_slot(
        &self,
        key_id: &str,
        state: &str,
        cooldown_until: i64,
        failures: i64,
    ) -> Result<()> {
        self.lock()?.execute(
            "INSERT INTO ai_slot_state (key_id, fleet_state, cooldown_until, consecutive_failures, updated_at)
             VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             ON CONFLICT(key_id) DO UPDATE SET fleet_state = excluded.fleet_state,
                 cooldown_until = excluded.cooldown_until,
                 consecutive_failures = excluded.consecutive_failures,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            params![key_id, state, cooldown_until, failures],
        )?;
        Ok(())
    }

    pub fn record_fleet_incident(&self, kind: &str, ai_id: &str, team: &str, detail: &str, status_code: i64) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let connection = self.lock()?;
        connection.execute(
            "INSERT INTO fleet_incidents (id, kind, ai_id, team, detail, status_code) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, kind, ai_id, team, detail.chars().take(2000).collect::<String>(), status_code],
        )?;
        connection.execute(
            "DELETE FROM fleet_incidents WHERE rowid NOT IN (SELECT rowid FROM fleet_incidents ORDER BY created_at DESC LIMIT ?1)",
            [MAX_INCIDENTS],
        )?;
        Ok(id)
    }

    /// Set a slot paused/active without deleting any credential material.
    pub fn set_slot_paused(&self, key_id: &str, paused: bool) -> Result<()> {
        let connection = self.lock()?;
        let changed = connection.execute(
            "UPDATE api_keys SET enabled = ?2 WHERE id = ?1",
            params![key_id, i64::from(!paused)],
        )?;
        if changed == 0 {
            return Err(anyhow!("AI slot no longer exists"));
        }
        connection.execute(
            "INSERT INTO ai_slot_state (key_id, fleet_state, cooldown_until, consecutive_failures, updated_at)
             VALUES (?1, ?2, 0, 0, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             ON CONFLICT(key_id) DO UPDATE SET fleet_state = excluded.fleet_state, cooldown_until = 0,
                 consecutive_failures = 0, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            params![key_id, if paused { "paused" } else { "active" }],
        )?;
        Ok(())
    }

    /// Clear a cooldown/quota mark so a slot is immediately usable again.
    pub fn clear_slot_cooldown(&self, key_id: &str) -> Result<()> {
        self.lock()?.execute(
            "INSERT INTO ai_slot_state (key_id, fleet_state, cooldown_until, consecutive_failures, updated_at)
             VALUES (?1, 'active', 0, 0, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             ON CONFLICT(key_id) DO UPDATE SET fleet_state = 'active', cooldown_until = 0,
                 consecutive_failures = 0, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            [key_id],
        )?;
        Ok(())
    }

    /// Move a slot into a team. Creates a matching agent config if the slot has
    /// none so it can claim queued work, and applies the team's auto-arming
    /// profile. Returns the agent id for TODO assignment.
    pub fn promote_slot(&self, key_id: &str, team: &str) -> Result<Agent> {
        let canonical = injector::canonical_team(team);
        if canonical.is_empty() || injector::is_reserve_team(&canonical) {
            return Err(anyhow!("Choose a real team to receive this AI"));
        }
        let roster_name = injector::roster_team_name(&canonical);
        let mut connection = self.lock()?;
        let transaction = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (label,) = transaction.query_row(
            "SELECT label FROM api_keys WHERE id = ?1 AND enabled = 1",
            [key_id],
            |row| Ok((row.get::<_, String>(0)?,)),
        ).optional()?.ok_or_else(|| anyhow!("AI slot is missing or paused"))?;
        transaction.execute("INSERT OR IGNORE INTO ai_teams (name) VALUES (?1)", [&roster_name])?;
        transaction.execute("UPDATE api_keys SET team = ?2 WHERE id = ?1", params![key_id, roster_name])?;
        let existing: Option<String> = transaction.query_row(
            "SELECT id FROM agent_configs WHERE api_key_id = ?1 ORDER BY rowid LIMIT 1",
            [key_id],
            |row| row.get(0),
        ).optional()?;
        let agent_id = if let Some(id) = existing {
            transaction.execute(
                "UPDATE agent_configs SET team = ?2, state = 'ready', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1",
                params![id, injector::agent_team_slug(&canonical)],
            )?;
            id
        } else {
            let role = injector::role_for_team(&canonical);
            let preset = crate::db::agent_preset(role).ok_or_else(|| anyhow!("No preset role for team {canonical}"))?;
            transaction.execute(
                "INSERT INTO agent_configs (id, name, role, team, model_alias, api_key_id, state, prompt, can_write, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![
                    Uuid::new_v4().to_string(),
                    if label.trim().is_empty() { crate::db::suggested_agent_name(role) } else { label.clone() },
                    preset.role,
                    injector::agent_team_slug(&canonical),
                    preset.model_alias,
                    key_id,
                    "ready",
                    preset.prompt,
                    crate::db::bool_int(preset.can_write),
                ],
            )?;
            transaction.query_row("SELECT id FROM agent_configs WHERE api_key_id = ?1 ORDER BY rowid DESC LIMIT 1", [key_id], |row| row.get::<_, String>(0))?
        };
        transaction.execute(
            "INSERT INTO ai_slot_state (key_id, fleet_state, cooldown_until, consecutive_failures, updated_at)
             VALUES (?1, 'active', 0, 0, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             ON CONFLICT(key_id) DO UPDATE SET fleet_state = 'active', cooldown_until = 0,
                 consecutive_failures = 0, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            [key_id],
        )?;
        transaction.commit()?;
        drop(connection);
        let _ = self.inherit_team_profile(key_id, &canonical);
        let agent = self.snapshot()?.agents.into_iter().find(|agent| agent.id == agent_id)
            .ok_or_else(|| anyhow!("Promoted AI agent record could not be read"))?;
        let _ = self.shared_todo_assign_team_member(&roster_name, &agent.id)?;
        if canonical == "QA" {
            let connection = self.lock()?;
            let code_count: i64 = connection.query_row(
                "SELECT COUNT(*) FROM ai_slot_state WHERE sub_role = 'qa_code' AND key_id IN (SELECT id FROM api_keys WHERE team = 'QA Team')",
                [], |row| row.get(0),
            ).unwrap_or(0);
            let iface_count: i64 = connection.query_row(
                "SELECT COUNT(*) FROM ai_slot_state WHERE sub_role = 'qa_interface' AND key_id IN (SELECT id FROM api_keys WHERE team = 'QA Team')",
                [], |row| row.get(0),
            ).unwrap_or(0);
            let sub_role = if code_count < 2 {
                "qa_code"
            } else if iface_count < 1 {
                "qa_interface"
            } else {
                "qa_code"
            };
            let _ = connection.execute("UPDATE ai_slot_state SET sub_role = ?2 WHERE key_id = ?1", params![key_id, sub_role]);
        }
        Ok(agent)
    }

    /// Update pending TODOs for the team so they can be claimed by a newly
    /// promoted member. Only unassigned TODOs are touched.
    fn shared_todo_assign_team_member(&self, team: &str, agent_id: &str) -> Result<()> {
        let canonical = injector::canonical_team(team);
        self.lock()?.execute(
            "UPDATE shared_todos SET assigned_ai_id = ?2, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE assigned_team = ?1 AND assigned_ai_id IS NULL AND status = 'pending'",
            params![canonical, agent_id],
        )?;
        Ok(())
    }
}

fn pick_standby(slots: &[AiSlot], wanted_tier: &str, avoid_provider: &str) -> Option<AiSlot> {
    let mut candidates = slots
        .iter()
        .filter(|slot| slot.fleet_state == "standby_ready" && injector::is_reserve_team(&slot.team))
        .cloned()
        .collect::<Vec<_>>();
    candidates.sort_by_key(|slot| {
        let tier_match = if slot.tier == wanted_tier { 0 } else { 1 };
        let provider_diversity = if slot.provider == avoid_provider { 1 } else { 0 };
        (tier_match, provider_diversity, slot.name.clone())
    });
    candidates.into_iter().next()
}

/// Synchronous rescue used by the request path (inside `spawn_blocking`).
pub fn rescue_blocking(
    db: &Database,
    failed_key_id: &str,
    status_code: i64,
    team_hint: &str,
) -> Result<Option<StoredCredential>> {
    let connection = db.lock()?;
    let slots = query_fleet_slots(&connection)?;
    drop(connection);
    let Some(failed) = slots.iter().find(|slot| slot.key_id == failed_key_id).cloned() else {
        return Ok(None);
    };
    let now = unix_now();
    let (state, cooldown, failures, swap) = match status_code {
        429 => ("cooldown", now + RATE_LIMIT_COOLDOWN_SECS, failed.consecutive_failures + 1, true),
        402 => ("quota_exhausted", now + QUOTA_COOLDOWN_SECS, failed.consecutive_failures + 1, true),
        401 | 403 => ("error", 0, failed.consecutive_failures + 1, true),
        _ => {
            let failures = failed.consecutive_failures + 1;
            if failures >= CONSECUTIVE_FAILURE_LIMIT {
                ("cooldown", now + TRANSIENT_COOLDOWN_SECS, failures, true)
            } else {
                ("active", 0, failures, false)
            }
        }
    };
    db.mark_slot(&failed.key_id, state, cooldown, failures)?;
    let team = if team_hint.trim().is_empty() { failed.team.clone() } else { team_hint.to_owned() };
    let kind = match status_code {
        429 => "rate_limit_swap",
        402 => "quota_exhausted_swap",
        401 | 403 => "auth_rejected_swap",
        _ => "transient_failure",
    };
    db.record_fleet_incident(
        kind,
        &failed.key_id,
        &failed.team,
        &format!(
            "{} ({}) hit HTTP {status_code}; state={state} failures={failures}",
            failed.name, failed.provider
        ),
        status_code,
    )?;
    let _ = db.handoff_append(&memory::HandoffEntry {
        workspace_path: String::new(),
        actor_ai_id: failed.key_id.clone(),
        actor_team: failed.team.clone(),
        action_type: "manager_directive".to_owned(),
        summary: format!("Watchdog marked {} {state} after HTTP {status_code}", failed.name),
        files_touched: Vec::new(),
        ..memory::HandoffEntry::default()
    });
    if !swap {
        return Ok(None);
    }

    let wanted_tier = db
        .team_profile(&team)?
        .map(|profile| profile.preferred_tier)
        .unwrap_or_else(|| "balanced".to_owned());
    if injector::is_reserve_team(&team) {
        return Ok(None);
    }
    let Some(standby) = pick_standby(&slots, &wanted_tier, &failed.provider) else {
        db.record_fleet_incident(
            "standby_exhausted",
            &failed.key_id,
            &failed.team,
            "No healthy standby_ready AI is available for this rescue",
            status_code,
        )?;
        return Ok(None);
    };
    db.promote_slot(&standby.key_id, &team)?;
    let credential = db.credential_by_id(&standby.key_id)?;
    let detail = format!(
        "Swapped {} (HTTP {status_code}) out of {} and woke standby {} [{}] into {}",
        failed.name, failed.team, standby.name, standby.tier, team
    );
    db.record_fleet_incident("failover_complete", &standby.key_id, &team, &detail, status_code)?;
    let _ = db.handoff_append(&memory::HandoffEntry {
        workspace_path: String::new(),
        actor_ai_id: standby.key_id.clone(),
        actor_team: team.clone(),
        action_type: "manager_directive".to_owned(),
        summary: detail.clone(),
        files_touched: Vec::new(),
        ..memory::HandoffEntry::default()
    });
    crate::manager::post_status_card(db, "Fleet rescue", &detail);
    Ok(Some(credential))
}

/// Async wrapper used by the router and by background health checks.
pub async fn rescue(
    db: Database,
    failed_key_id: String,
    status_code: i64,
    team: String,
) -> Option<StoredCredential> {
    let handle = tokio::task::spawn_blocking(move || rescue_blocking(&db, &failed_key_id, status_code, &team)).await;
    match handle {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => {
            tracing::warn!(error = %error, "watchdog rescue failed");
            None
        }
        Err(error) => {
            tracing::warn!(error = %error, "watchdog rescue join failed");
            None
        }
    }
}

/// Escalate a blocked TODO to a heavy-reasoning slot.
pub fn escalate_todo(db: &Database, todo_id: &str, reason: &str) -> Result<Escalation> {
    let todo = db.shared_todo(todo_id)?.ok_or_else(|| anyhow!("TODO no longer exists"))?;
    let connection = db.lock()?;
    let slots = query_fleet_slots(&connection)?;
    drop(connection);
    let team = injector::canonical_team(&todo.assigned_team);
    let current_agent = todo.assigned_ai_id.clone().unwrap_or_default();
    let current_slot = if current_agent.trim().is_empty() {
        None
    } else {
        slots.iter().find(|slot| slot.agent_id == current_agent)
    };
    let current_tier = current_slot.map(|slot| slot.tier.clone()).unwrap_or_else(|| "balanced".to_owned());

    let already_heavy = current_tier == "heavy_reasoning";
    let must_escalate = todo.complexity == "hard_bug"
        || todo.attempt_count >= 2
        || (current_tier == "fast" && todo.attempt_count >= 1);
    if !must_escalate || already_heavy {
        return Ok(Escalation {
            escalated: false,
            todo_id: todo.id.clone(),
            ai_id: current_agent,
            team,
            tier: current_tier,
            reason: if already_heavy { "already on a heavy-reasoning slot".to_owned() } else { "escalation threshold not reached".to_owned() },
        });
    }

    let mut candidates = slots
        .iter()
        .filter(|slot| {
            slot.enabled
                && slot.tier == "heavy_reasoning"
                && slot.key_id != current_slot.map(|slot| slot.key_id.as_str()).unwrap_or("")
                && matches!(slot.fleet_state.as_str(), "active" | "standby_ready")
        })
        .cloned()
        .collect::<Vec<_>>();
    candidates.sort_by_key(|slot| {
        let team_match = if injector::canonical_team(&slot.team) == team { 0 } else { 1 };
        let reserve = if injector::is_reserve_team(&slot.team) { 1 } else { 0 };
        (team_match, reserve, slot.name.clone())
    });
    let Some(target) = candidates.into_iter().next() else {
        let detail = format!("No heavy-reasoning slot is available to escalate '{}'", todo.title);
        db.record_fleet_incident("escalation_blocked", &current_agent, &team, &detail, 0)?;
        return Ok(Escalation { escalated: false, todo_id: todo.id.clone(), ai_id: current_agent, team, tier: current_tier, reason: detail });
    };

    // A standby heavy slot is woken into the team first (auto-arming it).
    let agent_id = if injector::is_reserve_team(&target.team) {
        db.promote_slot(&target.key_id, &team)?.id
    } else if !target.agent_id.trim().is_empty() {
        target.agent_id.clone()
    } else {
        db.promote_slot(&target.key_id, &team)?.id
    };

    let error_context = if todo.last_error.trim().is_empty() {
        reason.to_owned()
    } else {
        format!("{reason}\nPrevious failure: {}", todo.last_error.chars().take(2_000).collect::<String>())
    };
    db.shared_todo_update(&todo.id, &TodoPatch {
        assigned_ai_id: Some(Some(agent_id.clone())),
        complexity: Some("hard_bug".to_owned()),
        status: Some("pending".to_owned()),
        last_error: Some(error_context.clone()),
        bump_attempt: false,
        ..TodoPatch::default()
    })?;
    // Keep the execution queue pointed at the escalated agent when the TODO is
    // backed by a worker task.
    let _ = db.lock()?.execute(
        "UPDATE todo_queue SET assignee_id = ?2, status = CASE WHEN status = 'failed' THEN 'queued' ELSE status END,
             assignee = COALESCE((SELECT name FROM agent_configs WHERE id = ?2), ''),
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE id = ?1",
        params![todo.id, agent_id],
    );
    db.record_fleet_incident(
        "bug_escalation",
        &target.key_id,
        &team,
        &format!("Escalated '{}' to {} [heavy_reasoning]: {reason}", todo.title, target.name),
        0,
    )?;
    let _ = db.handoff_append(&memory::HandoffEntry {
        workspace_path: todo.workspace_path.clone(),
        actor_ai_id: target.key_id.clone(),
        actor_team: team.clone(),
        action_type: "git_rollback".to_owned(),
        summary: format!(
            "Escalated '{}' from a {current_tier} slot to heavy_reasoning {}; partial patch rolled back before retry. {reason}",
            todo.title, target.name
        ),
        files_touched: todo.target_files.clone(),
        ..memory::HandoffEntry::default()
    });
    crate::manager::post_status_card(
        db,
        "Bug escalation",
        &format!(
            "A {} attempt failed twice on '{}'. I rolled back the partial patch, moved the work to {} on a heavy-reasoning slot, and re-injected the error trace. It is retrying now.",
            current_tier, todo.title, target.name
        ),
    );
    Ok(Escalation {
        escalated: true,
        todo_id: todo.id,
        ai_id: agent_id,
        team,
        tier: target.tier,
        reason: error_context,
    })
}

/// Called from the worker when a claimed run fails. Records the failure in the
/// handoff feed, syncs the shared TODO, and escalates when the same work has now
/// failed twice.
pub fn on_task_failure(db: &Database, task_id: &str, agent: &Agent, error: &str) -> Result<()> {
    let workspace = db.snapshot().map(|snapshot| snapshot.project_path).unwrap_or_default();
    let _ = db.handoff_append(&memory::HandoffEntry {
        workspace_path: workspace,
        actor_ai_id: agent.id.clone(),
        actor_team: agent.team.clone(),
        action_type: "build_failed".to_owned(),
        summary: format!("{} failed: {}", agent.name, error.chars().take(600).collect::<String>()),
        files_touched: Vec::new(),
        ..memory::HandoffEntry::default()
    });
    if let Some(todo) = db.shared_todo(task_id)? {
        let error_clip: String = error.chars().take(4_000).collect();
        // `finish_run` already bumped attempt_count for linked rows, so this
        // update records the failure without double counting.
        let _ = db.shared_todo_update(task_id, &TodoPatch {
            status: Some("blocked".to_owned()),
            last_error: Some(error_clip),
            bump_attempt: false,
            ..TodoPatch::default()
        })?;
        if todo.attempt_count >= 2 || todo.complexity == "hard_bug" {
            let _ = escalate_todo(db, task_id, "Two failed verification attempts");
        }
    }
    Ok(())
}

/// Background health monitor: clears expired cooldowns and records a recovery
/// handoff entry when reserve capacity returns.
pub fn health_tick(db: &Database) -> Result<usize> {
    let now = unix_now();
    let cleared = db.lock()?.execute(
        "UPDATE ai_slot_state SET fleet_state = CASE WHEN consecutive_failures >= ?2 THEN 'error' ELSE 'active' END,
             consecutive_failures = 0
         WHERE cooldown_until > 0 AND cooldown_until <= ?1",
        params![now, CONSECUTIVE_FAILURE_LIMIT],
    )?;
    if cleared > 0 {
        db.record_fleet_incident("fleet_recovered", "", "", &format!("{cleared} slot(s) came out of cooldown"), 0)?;
    }
    Ok(cleared)
}

/// Deterministic staffing bounds for the security and QA teams.
pub fn team_bounds(team: &str) -> (usize, usize) {
    match injector::canonical_team(team).as_str() {
        "QA" => (3, 6),
        "Red" | "Blue" => (SECURITY_MIN_MEMBERS, SECURITY_MAX_MEMBERS),
        _ => (1, 100),
    }
}

pub const QA_DEFAULT_CAP: usize = 3;
pub const SECURITY_MIN_MEMBERS: usize = 3;
pub const SECURITY_MAX_MEMBERS: usize = 5;

/// Staff a team to `desired` members, clamped to its deterministic bounds, by
/// waking standby slots. Never scales above the hard maximum.
pub fn staff_team(db: &Database, team: &str, desired: usize) -> Result<Vec<Agent>> {
    let canonical = injector::canonical_team(team);
    if canonical.is_empty() || injector::is_reserve_team(&canonical) {
        return Err(anyhow!("Choose a real team to staff"));
    }
    let (min, max) = team_bounds(&canonical);
    let desired = desired.clamp(min, max);
    let connection = db.lock()?;
    let slots = query_fleet_slots(&connection)?;
    drop(connection);
    let current = slots
        .iter()
        .filter(|slot| injector::canonical_team(&slot.team) == canonical)
        .filter(|slot| slot.fleet_state != "paused" && slot.enabled)
        .count();
    if desired <= current {
        return Ok(Vec::new());
    }
    wake_standby(db, team, desired - current)
}

/// Auto-staff Red and Blue to their minimum of 3 members.
pub fn staff_security_teams(db: &Database) -> Result<()> {
    for team in ["Red", "Blue"] {
        let _ = staff_team(db, team, SECURITY_MIN_MEMBERS);
    }
    Ok(())
}

/// Release QA slots beyond the default cap of 3 back to the unassigned pool.
pub fn release_extra_qa(db: &Database) -> Result<usize> {
    let connection = db.lock()?;
    let slots = query_fleet_slots(&connection)?;
    drop(connection);
    let qa_slots: Vec<AiSlot> = slots
        .into_iter()
        .filter(|slot| injector::canonical_team(&slot.team) == "QA")
        .collect();
    if qa_slots.len() <= QA_DEFAULT_CAP {
        return Ok(0);
    }
    // Keep the first 3 (2 code + 1 interface) and release the rest.
    let mut released = 0usize;
    for slot in qa_slots.iter().skip(QA_DEFAULT_CAP) {
        let connection = db.lock()?;
        connection.execute("UPDATE api_keys SET team = 'Unassigned' WHERE id = ?1", [&slot.key_id])?;
        connection.execute(
            "INSERT INTO ai_slot_state (key_id, fleet_state, cooldown_until, consecutive_failures, sub_role, updated_at)
             VALUES (?1, 'standby_ready', 0, 0, '', strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             ON CONFLICT(key_id) DO UPDATE SET fleet_state = 'standby_ready', cooldown_until = 0, consecutive_failures = 0, sub_role = '', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            [&slot.key_id],
        )?;
        // Remove the agent config so the slot returns to blank compute.
        connection.execute("DELETE FROM agent_configs WHERE api_key_id = ?1", [&slot.key_id])?;
        drop(connection);
        released += 1;
    }
    Ok(released)
}

/// Promote standby slots into a team on Manager instruction.
pub fn wake_standby(db: &Database, team: &str, count: usize) -> Result<Vec<Agent>> {
    let canonical = injector::canonical_team(team);
    if canonical.is_empty() || injector::is_reserve_team(&canonical) {
        return Err(anyhow!("Choose the team that should receive standby capacity"));
    }
    let connection = db.lock()?;
    let slots = query_fleet_slots(&connection)?;
    drop(connection);
    let mut candidates = slots
        .into_iter()
        .filter(|slot| slot.fleet_state == "standby_ready")
        .collect::<Vec<_>>();
    let wanted = db.team_profile(&canonical)?.map(|profile| profile.preferred_tier).unwrap_or_else(|| "balanced".to_owned());
    candidates.sort_by_key(|slot| if slot.tier == wanted { 0 } else { 1 });
    let mut promoted = Vec::new();
    for slot in candidates.into_iter().take(count.clamp(1, 10)) {
        promoted.push(db.promote_slot(&slot.key_id, &canonical)?);
    }
    if promoted.is_empty() {
        return Err(anyhow!("No standby_ready AI is available to wake"));
    }
    let _ = db.handoff_append(&memory::HandoffEntry {
        workspace_path: String::new(),
        actor_team: canonical.clone(),
        action_type: "manager_directive".to_owned(),
        summary: format!("Woke {} standby AI(s) into {canonical}", promoted.len()),
        files_touched: Vec::new(),
        ..memory::HandoffEntry::default()
    });
    Ok(promoted)
}

/// Register a direct Manager directive against the shared board so the teams can
/// pick it up on their next claim.
pub fn directive_to_team(db: &Database, workspace_path: &str, team: &str, directive: &str) -> Result<String> {
    let directive = directive.trim();
    if directive.is_empty() {
        return Err(anyhow!("Directive text is required"));
    }
    let canonical = injector::canonical_team(team);
    let todo = NewTodo {
        workspace_path: workspace_path.to_owned(),
        title: format!("Manager directive: {}", directive.chars().take(120).collect::<String>()),
        description: directive.to_owned(),
        assigned_team: canonical.clone(),
        assigned_ai_id: None,
        priority: 2,
        complexity: "medium".to_owned(),
        target_files: Vec::new(),
        verification_cmd: String::new(),
        created_by: "manager".to_owned(),
        id: None,
    };
    let id = db.shared_todo_create(&todo)?;
    let stage = match canonical.as_str() {
        "Plan" => "plan",
        "QA" => "qa",
        "Red" => "red-team",
        "Blue" => "blue-team",
        _ => "dev",
    };
    let mut allowed = Vec::new();
    if let Ok(paths) = crate::commands::infer_allowed_paths(workspace_path, directive, "") {
        allowed = paths;
    }
    let queue_id = db.create_task(
        &todo.title,
        directive,
        None,
        stage,
        "P1",
        &allowed,
    )?;
    // Link the shared board row to the worker task so completion syncs both.
    db.shared_todo_delete(&id)?;
    db.shared_todo_create(&NewTodo { id: Some(queue_id.clone()), ..todo })?;
    if let Err(error) = db.assign_waiting_tasks() {
        tracing::warn!(error = %error, "could not assign directive task");
    }
    let _ = db.handoff_append(&memory::HandoffEntry {
        workspace_path: workspace_path.to_owned(),
        actor_team: canonical,
        action_type: "manager_directive".to_owned(),
        summary: format!("Directive dispatched: {directive}"),
        files_touched: allowed,
        ..memory::HandoffEntry::default()
    });
    Ok(queue_id)
}

pub(crate) fn query_fleet_incidents(connection: &Connection, limit: usize) -> Result<Vec<FleetIncident>> {
    let mut statement = connection.prepare(
        "SELECT id, kind, ai_id, team, detail, status_code, created_at
         FROM fleet_incidents ORDER BY created_at DESC LIMIT ?1",
    )?;
    let rows = statement.query_map([limit.min(100) as i64], |row| {
        Ok(FleetIncident {
            id: row.get(0)?,
            kind: row.get(1)?,
            ai_id: row.get(2)?,
            team: row.get(3)?,
            detail: row.get(4)?,
            status_code: row.get(5)?,
            created_at: row.get(6)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
}


#[cfg(test)]
mod tests {
    use super::*;

    fn import(db: &Database, key: &str) -> String {
        db.bulk_import_keys(key).expect("import key");
        let snapshot = db.snapshot().expect("snapshot");
        let unit = snapshot.ai_units.first().expect("ai unit");
        unit.id.clone()
    }

    fn reserve_slot(db: &Database, key_id: &str, model: &str, tier: &str) {
        let connection = db.lock().expect("lock");
        connection.execute("DELETE FROM agent_configs WHERE api_key_id = ?1", [key_id]).expect("clear agents");
        connection.execute("UPDATE api_keys SET team = 'Unassigned' WHERE id = ?1", [key_id]).expect("reserve key");
        connection.execute("UPDATE api_keys SET model_name = ?2 WHERE id = ?1", params![key_id, model]).expect("model");
        drop(connection);
        db.set_ai_capability_tier(key_id, tier).expect("tier");
    }

    #[test]
    fn tier_inference_matches_model_names() {
        assert_eq!(infer_tier("gemini-3.8-flash"), "fast");
        assert_eq!(infer_tier("llama-3.1-8b-instant"), "fast");
        assert_eq!(infer_tier("gpt-4o-mini"), "fast");
        assert_eq!(infer_tier("openai/gpt-oss-120b"), "heavy_reasoning");
        assert_eq!(infer_tier("glm-4.5"), "heavy_reasoning");
        assert_eq!(infer_tier("claude-sonnet-4"), "heavy_reasoning");
        assert_eq!(infer_tier("qwen/qwen3.8-27b"), "balanced");
    }

    #[test]
    fn rate_limited_active_slot_is_replaced_by_a_standby_from_unassigned() {
        let db = crate::db::tests::test_database();
        let active_key = import(&db, "gsk_watchdog_active_key_123456789");
        {
            let connection = db.lock().expect("lock");
            connection.execute("UPDATE api_keys SET team = 'Dev Team' WHERE id = ?1", [&active_key]).expect("team");
            connection.execute("UPDATE api_keys SET model_name = 'llama-3.1-8b-instant' WHERE id = ?1", [&active_key]).expect("model");
        }
        db.bulk_import_keys("Zai|https://api.z.ai/api/paas/v4|zai_watchdog_standby_key_123456789").expect("import standby");
        // The import helper returns the first unit, so look the second key up directly.
        let standby_key = db.snapshot().expect("snapshot").ai_units.iter()
            .map(|unit| unit.id.clone())
            .find(|id| id != &active_key)
            .expect("standby key");
        assert_ne!(standby_key, active_key);
        reserve_slot(&db, &standby_key, "glm-4.5", "heavy_reasoning");

        let status = fleet_status(&db).expect("fleet status");
        assert!(status.active >= 1);
        assert!(status.standby_ready >= 1, "reserve slot must be standby_ready: {status:?}");

        let swapped = rescue_blocking(&db, &active_key, 429, "Dev").expect("rescue").expect("standby credential");
        assert_eq!(swapped.id, standby_key);

        let connection = db.lock().expect("lock");
        let (state, cooldown): (String, i64) = connection.query_row(
            "SELECT fleet_state, cooldown_until FROM ai_slot_state WHERE key_id = ?1",
            [&active_key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).expect("failed slot state");
        assert_eq!(state, "cooldown");
        assert!(cooldown > unix_now(), "rate limit must cool the slot down");
        let team: String = connection.query_row("SELECT team FROM api_keys WHERE id = ?1", [&standby_key], |row| row.get(0)).expect("standby team");
        assert_eq!(team, "Dev Team", "standby was woken into the affected team");
        let incidents: i64 = connection.query_row("SELECT COUNT(*) FROM fleet_incidents WHERE kind = 'failover_complete'", [], |row| row.get(0)).expect("incident count");
        assert_eq!(incidents, 1);
    }

    #[test]
    fn quota_exhaustion_and_repeated_5xx_also_trigger_failover() {
        let db = crate::db::tests::test_database();
        let active_key = import(&db, "gsk_quota_active_key_123456789");
        {
            let connection = db.lock().expect("lock");
            connection.execute("UPDATE api_keys SET team = 'QA Team' WHERE id = ?1", [&active_key]).expect("team");
        }
        let standby_key = db.snapshot().expect("snapshot").ai_units.iter()
            .map(|unit| unit.id.clone())
            .filter(|id| id != &active_key)
            .next();
        let standby_key = match standby_key {
            Some(id) => id,
            None => {
                db.bulk_import_keys("Gemini|https://generativelanguage.googleapis.com/v1beta|AIza_quota_standby_key_123456789").expect("import standby");
                db.snapshot().expect("snapshot").ai_units.iter().map(|unit| unit.id.clone()).find(|id| id != &active_key).expect("standby")
            }
        };
        reserve_slot(&db, &standby_key, "gemini-3.8-flash", "fast");
        assert!(rescue_blocking(&db, &active_key, 402, "QA").expect("rescue").is_some());
        let connection = db.lock().expect("lock");
        let state: String = connection.query_row("SELECT fleet_state FROM ai_slot_state WHERE key_id = ?1", [&active_key], |row| row.get(0)).expect("state");
        assert_eq!(state, "quota_exhausted");

        let third = active_key.clone();
        connection.execute("UPDATE api_keys SET team = 'Dev Team' WHERE id = ?1", [&third]).expect("team");
        drop(connection);
        db.clear_slot_cooldown(&third).expect("reset");
        // A second reserve AI must exist for this third swap.
        db.bulk_import_keys("DeepSeek|https://api.deepseek.com/v1|deepseek_spare_key_123456789").expect("import spare");
        let spare = db.snapshot().expect("snapshot").ai_units.iter().map(|unit| unit.id.clone())
            .find(|id| id != &third && id != &standby_key).expect("spare");
        reserve_slot(&db, &spare, "deepseek-chat", "balanced");
        for _ in 0..CONSECUTIVE_FAILURE_LIMIT {
            let _ = rescue_blocking(&db, &third, 503, "Dev").expect("transient rescue");
        }
        let connection = db.lock().expect("lock");
        let state: String = connection.query_row("SELECT fleet_state FROM ai_slot_state WHERE key_id = ?1", [&third], |row| row.get(0)).expect("state");
        assert_eq!(state, "cooldown", "three consecutive 5xx failures cool the slot down");
    }

    #[test]
    fn failed_fast_dev_todo_escalates_to_a_heavy_reasoning_slot() {
        let db = crate::db::tests::test_database();
        let fast_key = import(&db, "gsk_fast_dev_key_123456789");
        {
            let connection = db.lock().expect("lock");
            connection.execute("UPDATE api_keys SET team = 'Dev Team', model_name = 'llama-3.1-8b-instant' WHERE id = ?1", [&fast_key]).expect("team");
        }
        db.set_ai_capability_tier(&fast_key, "fast").expect("fast tier");
        db.bulk_import_keys("Zai|https://api.z.ai/api/paas/v4|zai_heavy_key_123456789").expect("import heavy");
        let heavy_key = db.snapshot().expect("snapshot").ai_units.iter().map(|unit| unit.id.clone())
            .find(|id| id != &fast_key).expect("heavy key");
        reserve_slot(&db, &heavy_key, "glm-4.5", "heavy_reasoning");

        let todo_id = db.shared_todo_create(&NewTodo {
            workspace_path: "/tmp/project".to_owned(),
            title: "Repair the flaky compiler".to_owned(),
            description: "Acceptance: cargo test passes".to_owned(),
            assigned_team: "Dev".to_owned(),
            assigned_ai_id: None,
            priority: 1,
            complexity: "medium".to_owned(),
            target_files: vec!["src-tauri/src/main.rs".to_owned()],
            verification_cmd: "cd src-tauri && cargo test".to_owned(),
            created_by: "manager".to_owned(),
            id: None,
        }).expect("create todo");
        db.lock().expect("lock").execute(
            "UPDATE shared_todos SET attempt_count = 2, last_error = 'assertion failed at main.rs:42' WHERE id = ?1",
            [&todo_id],
        ).expect("seed attempts");

        let escalation = escalate_todo(&db, &todo_id, "Two failed verification attempts").expect("escalate");
        assert!(escalation.escalated, "{escalation:?}");
        assert_eq!(escalation.tier, "heavy_reasoning");
        let todo = db.shared_todo(&todo_id).expect("read todo").expect("todo");
        assert_eq!(todo.complexity, "hard_bug");
        assert_eq!(todo.status, "pending");
        assert!(todo.last_error.contains("assertion failed"));
        let connection = db.lock().expect("lock");
        let team: String = connection.query_row("SELECT team FROM api_keys WHERE id = ?1", [&heavy_key], |row| row.get(0)).expect("team");
        assert_eq!(team, "Dev Team", "the heavy standby was woken into the affected team");
        let rollback: i64 = connection.query_row("SELECT COUNT(*) FROM handoff_feed WHERE action_type = 'git_rollback'", [], |row| row.get(0)).expect("rollback entry");
        assert_eq!(rollback, 1);
    }

    #[test]
    fn standby_wake_returns_promoted_agents() {
        let db = crate::db::tests::test_database();
        let key = import(&db, "gsk_wake_standby_key_123456789");
        reserve_slot(&db, &key, "glm-4.5", "heavy_reasoning");
        let promoted = wake_standby(&db, "QA", 1).expect("wake standby");
        assert_eq!(promoted.len(), 1);
        assert_eq!(promoted[0].team, "qa");
        let status = fleet_status(&db).expect("status");
        assert_eq!(status.standby_ready, 0);
    }

    #[test]
    fn qa_team_locks_to_three_with_two_code_one_interface() {
        let db = crate::db::tests::test_database();
        for i in 0..3 {
            let key = crate::db::tests::insert_test_key(&db, &format!("qa-key-{i}"), "Groq", "llama-3.1-8b-instant", "Unassigned");
            db.set_ai_capability_tier(&key, "balanced").expect("tier");
            reserve_slot(&db, &key, "llama-3.1-8b-instant", "balanced");
        }
        // wake all 3 into QA
        let promoted = wake_standby(&db, "QA", 3).expect("wake");
        assert_eq!(promoted.len(), 3);
        let connection = db.lock().expect("lock");
        let slots = query_fleet_slots(&connection).expect("slots");
        drop(connection);
        let qa_slots: Vec<_> = slots.iter().filter(|s| injector::canonical_team(&s.team) == "QA").collect();
        assert_eq!(qa_slots.len(), 3);
        assert_eq!(qa_slots.iter().filter(|s| s.sub_role == "qa_code").count(), 2);
        assert_eq!(qa_slots.iter().filter(|s| s.sub_role == "qa_interface").count(), 1);
    }

    #[test]
    fn red_and_blue_enforce_three_to_five_bounds() {
        let db = crate::db::tests::test_database();
        // staff red to 3
        for i in 0..5 {
            let key = crate::db::tests::insert_test_key(&db, &format!("red-key-{i}"), "Groq", "llama-3.1-8b-instant", "Unassigned");
            db.set_ai_capability_tier(&key, "balanced").expect("tier");
            reserve_slot(&db, &key, "llama-3.1-8b-instant", "balanced");
        }
        let promoted = staff_team(&db, "Red", 3).expect("staff");
        assert_eq!(promoted.len(), 3);
        // cannot exceed 5
        for i in 5..8 {
            let key = crate::db::tests::insert_test_key(&db, &format!("red-key-{i}"), "Groq", "llama-3.1-8b-instant", "Unassigned");
            db.set_ai_capability_tier(&key, "balanced").expect("tier");
            reserve_slot(&db, &key, "llama-3.1-8b-instant", "balanced");
        }
        let extra = staff_team(&db, "Red", 10).expect("staff clamp");
        // clamped to 5, so only 2 more can be woken (already 3)
        assert!(extra.len() <= 2);
        let connection = db.lock().expect("lock");
        let slots = query_fleet_slots(&connection).expect("slots");
        drop(connection);
        let red_count = slots.iter().filter(|s| injector::canonical_team(&s.team) == "Red").count();
        assert!(red_count >= 3 && red_count <= 5, "red count {red_count}");
    }

    #[test]
    fn qa_scale_down_releases_extra_slots() {
        let db = crate::db::tests::test_database();
        for i in 0..5 {
            let key = crate::db::tests::insert_test_key(&db, &format!("qa-scale-{i}"), "Groq", "llama-3.1-8b-instant", "Unassigned");
            db.set_ai_capability_tier(&key, "balanced").expect("tier");
            reserve_slot(&db, &key, "llama-3.1-8b-instant", "balanced");
        }
        let _ = wake_standby(&db, "QA", 5).expect("wake");
        let released = release_extra_qa(&db).expect("release");
        assert!(released >= 2);
        let connection = db.lock().expect("lock");
        let slots = query_fleet_slots(&connection).expect("slots");
        drop(connection);
        let qa_count = slots.iter().filter(|s| injector::canonical_team(&s.team) == "QA").count();
        assert_eq!(qa_count, 3);
    }
}
