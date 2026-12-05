use crate::{db::{Agent, Database, Task, WorkspaceSnapshot, AGENT_PRESETS}, router::{chat_context, ChatMessage, ProviderRouter}};
use eframe::egui::{self, Align, Color32, Layout, RichText, Stroke, TextEdit, Vec2};
use std::{collections::HashMap, sync::{mpsc, Arc}, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};
use tokio::runtime::Runtime;

const BLACK: Color32 = Color32::from_rgb(0, 0, 0);
const OBSIDIAN: Color32 = Color32::from_rgb(11, 12, 14);
const PANEL: Color32 = Color32::from_rgb(18, 19, 22);
const RAISED: Color32 = Color32::from_rgb(24, 26, 31);
const BORDER: Color32 = Color32::from_rgb(36, 39, 45);
const BONE: Color32 = Color32::from_rgb(239, 236, 230);
const MUTED: Color32 = Color32::from_rgb(138, 143, 152);
const BLUE: Color32 = Color32::from_rgb(142, 168, 206);
const BLUE_DEEP: Color32 = Color32::from_rgb(76, 109, 158);
const RED: Color32 = Color32::from_rgb(196, 91, 91);
const OCHRE: Color32 = Color32::from_rgb(207, 160, 82);
const SAGE: Color32 = Color32::from_rgb(94, 158, 126);
const PROVIDERS: [&str; 8] = ["Gemini", "Groq", "Cloudflare", "Z.ai", "OpenRouter", "NVIDIA NIM", "SambaNova", "Freebuff CLI"];
const STAGES: [&str; 6] = ["plan", "dev", "qa", "red-team", "blue-team", "shipped"];

#[derive(Clone)]
pub struct AppContext {
    pub db: Database,
    pub router: Arc<ProviderRouter>,
    pub runtime: Arc<Runtime>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Board,
    Tasks,
    Agents,
    Telemetry,
    Red,
    Blue,
    Runs,
    Settings,
}

#[derive(Clone, Copy)]
enum UiIcon {
    Brand,
    Board,
    Tasks,
    Agent,
    Pulse,
    Sword,
    Shield,
    Clock,
    Gear,
    Save,
    Play,
    Pause,
    Send,
    ChevronLeft,
    ChevronRight,
}

struct UiEvent {
    message: String,
    error: bool,
}

pub struct MissionControlApp {
    context: AppContext,
    snapshot: WorkspaceSnapshot,
    view: View,
    account_username: String,
    account_username_edit: String,
    account_has_passcode: bool,
    account_setup_required: bool,
    account_authenticated: bool,
    setup_passcode: String,
    login_passcode: String,
    profile_passcode: String,
    remove_profile_passcode: bool,
    reset_profile_open: bool,
    events_tx: mpsc::Sender<UiEvent>,
    events_rx: mpsc::Receiver<UiEvent>,
    last_refresh: Instant,
    toast: Option<(String, bool, Instant)>,
    dock_collapsed: bool,
    priority_interrupt: bool,
    chat_draft: String,
    project_path_edit: String,
    target_url_edit: String,
    new_agent_open: bool,
    agent_name: String,
    agent_role: String,
    agent_provider: String,
    agent_model: String,
    agent_key: String,
    prompt_drafts: HashMap<String, String>,
    new_task_open: bool,
    task_title: String,
    task_description: String,
    task_files: String,
    task_assignee: String,
    task_stage: String,
    task_priority: String,
}

impl MissionControlApp {
    pub fn new(cc: &eframe::CreationContext<'_>, context: AppContext) -> Self {
        apply_theme(&cc.egui_ctx);
        let (events_tx, events_rx) = mpsc::channel();
        let snapshot = context.db.snapshot().unwrap_or_default();
        let account = context.db.user_account().ok().flatten();
        let account_username = account.as_ref().map(|account| account.username.clone()).unwrap_or_default();
        let account_has_passcode = account.as_ref().map(|account| account.has_passcode).unwrap_or(false);
        let account_setup_required = account.is_none();
        let account_authenticated = account.is_some() && !account_has_passcode;
        let project_path_edit = snapshot.project_path.clone();
        let target_url_edit = snapshot.target_url.clone();
        let mut prompt_drafts = HashMap::new();
        for agent in &snapshot.agents { prompt_drafts.insert(agent.id.clone(), agent.prompt.clone()); }
        Self {
            context, snapshot, view: View::Board,
            account_username: account_username.clone(), account_username_edit: account_username,
            account_has_passcode, account_setup_required, account_authenticated,
            setup_passcode: String::new(), login_passcode: String::new(), profile_passcode: String::new(),
            remove_profile_passcode: false, reset_profile_open: false,
            events_tx, events_rx,
            last_refresh: Instant::now(), toast: None, dock_collapsed: false,
            priority_interrupt: false, chat_draft: String::new(),
            project_path_edit, target_url_edit, new_agent_open: false,
            agent_name: String::new(), agent_role: String::new(), agent_provider: "Groq".to_owned(),
            agent_model: "llama-3.3-70b-versatile".to_owned(), agent_key: String::new(),
            prompt_drafts, new_task_open: false, task_title: String::new(), task_description: String::new(),
            task_files: String::new(), task_assignee: String::new(), task_stage: "dev".to_owned(), task_priority: "P2".to_owned(),
        }
    }

    fn refresh(&mut self) {
        match self.context.db.snapshot() {
            Ok(snapshot) => {
                for agent in &snapshot.agents {
                    self.prompt_drafts.entry(agent.id.clone()).or_insert_with(|| agent.prompt.clone());
                }
                self.snapshot = snapshot;
            }
            Err(error) => self.set_toast(format!("SQLite: {error}"), true),
        }
        self.last_refresh = Instant::now();
    }

    fn set_toast(&mut self, message: impl Into<String>, error: bool) {
        self.toast = Some((message.into(), error, Instant::now()));
    }

    fn save_account_setup(&mut self) {
        let username = self.account_username_edit.trim().to_owned();
        let passcode = self.setup_passcode.clone();
        let passcode_option = if passcode.is_empty() { None } else { Some(passcode.as_str()) };
        match self.context.db.save_user_account(&username, passcode_option, false) {
            Ok(()) => {
                self.account_username = username.clone();
                self.account_username_edit = username;
                self.account_has_passcode = passcode_option.is_some();
                self.account_setup_required = false;
                self.account_authenticated = true;
                self.setup_passcode.clear();
                self.set_toast("Profile created", false);
            }
            Err(error) => self.set_toast(format!("Profile setup failed: {error}"), true),
        }
    }

    fn login_account(&mut self) {
        match self.context.db.verify_user_passcode(&self.login_passcode) {
            Ok(true) => {
                self.login_passcode.clear();
                self.account_authenticated = true;
                self.set_toast("Signed in", false);
            }
            Ok(false) => self.set_toast("Passcode did not match", true),
            Err(error) => self.set_toast(format!("Sign in failed: {error}"), true),
        }
    }

    fn save_profile(&mut self) {
        let username = self.account_username_edit.trim().to_owned();
        let passcode = if self.profile_passcode.is_empty() { None } else { Some(self.profile_passcode.as_str()) };
        match self.context.db.save_user_account(&username, passcode, self.remove_profile_passcode) {
            Ok(()) => {
                self.account_username = username.clone();
                self.account_username_edit = username;
                self.account_has_passcode = if self.remove_profile_passcode { false } else { passcode.is_some() || self.account_has_passcode };
                self.profile_passcode.clear();
                self.remove_profile_passcode = false;
                self.refresh();
                self.set_toast("Profile updated", false);
            }
            Err(error) => self.set_toast(format!("Profile update failed: {error}"), true),
        }
    }

    fn reset_profile(&mut self) {
        match self.context.db.reset_user_account() {
            Ok(()) => {
                self.account_username.clear();
                self.account_username_edit.clear();
                self.account_has_passcode = false;
                self.account_setup_required = true;
                self.account_authenticated = false;
                self.profile_passcode.clear();
                self.remove_profile_passcode = false;
                self.reset_profile_open = false;
                self.set_toast("Profile reset", false);
            }
            Err(error) => self.set_toast(format!("Profile reset failed: {error}"), true),
        }
    }

    fn poll_events(&mut self) {
        let mut changed = false;
        while let Ok(event) = self.events_rx.try_recv() {
            self.set_toast(event.message, event.error);
            changed = true;
        }
        if changed { self.refresh(); }
    }

    fn set_running(&mut self) {
        let next = !self.snapshot.is_running;
        if next && self.snapshot.project_path.trim().is_empty() {
            self.set_toast("Save a project path before Run", true);
            return;
        }
        let project_path = std::path::Path::new(&self.snapshot.project_path);
        if next && (!project_path.is_dir() || project_path.parent().is_none()) {
            self.set_toast("Project path is not an available project directory", true);
            return;
        }
        match self.context.db.set_running(next) {
            Ok(()) => { self.refresh(); self.set_toast(if next { "Run started" } else { "Run paused" }, false); }
            Err(error) => self.set_toast(format!("SQLite: {error}"), true),
        }
    }

    fn save_project(&mut self) {
        let project_input = self.project_path_edit.trim().to_owned();
        let target = self.target_url_edit.trim().to_owned();
        if project_input.is_empty() { self.set_toast("Project path is required", true); return; }
        let project = match std::fs::canonicalize(&project_input) {
            Ok(path) if path.is_dir() => path.to_string_lossy().into_owned(),
            Ok(_) => { self.set_toast("Project path must be a directory", true); return; }
            Err(error) => { self.set_toast(format!("Project path: {error}"), true); return; }
        };
        self.project_path_edit = project.clone();
        match self.context.db.set_project(&project, &target) {
            Ok(()) => { self.refresh(); self.set_toast("Workspace saved", false); }
            Err(error) => self.set_toast(format!("SQLite: {error}"), true),
        }
    }

    fn add_agent(&mut self) {
        let name = self.agent_name.trim().to_owned();
        let role = self.agent_role.trim().to_owned();
        let key = self.agent_key.trim().to_owned();
        let model = self.agent_model.trim().to_owned();
        if name.is_empty() || role.is_empty() || model.is_empty() || key.len() < 8 {
            self.set_toast("Name, role, model, and a valid API key are required", true);
            return;
        }
        match self.context.db.add_agent(&name, &role, &self.agent_provider, &model, &key) {
            Ok(_) => {
                self.agent_key.clear();
                self.agent_name.clear();
                self.agent_role.clear();
                self.new_agent_open = false;
                self.refresh();
                self.set_toast("Agent and key saved to SQLite", false);
            }
            Err(error) => self.set_toast(format!("Save failed: {error}"), true),
        }
    }

    fn remove_agent(&mut self, id: &str) {
        match self.context.db.remove_agent(id) {
            Ok(()) => { self.prompt_drafts.remove(id); self.refresh(); self.set_toast("Agent removed", false); }
            Err(error) => self.set_toast(format!("Remove failed: {error}"), true),
        }
    }

    fn test_agent(&mut self, id: String, name: String) {
        let router = self.context.router.clone();
        let tx = self.events_tx.clone();
        self.context.runtime.spawn(async move {
            let result = router.test_agent(&id).await;
            let event = match result {
                Ok(result) => UiEvent { message: format!("{name}: {}  /  {:.0} ms", result.provider, result.response_ms), error: false },
                Err(error) => UiEvent { message: format!("API test failed: {error:#}"), error: true },
            };
            let _ = tx.send(event);
        });
        self.set_toast("API request sent", false);
    }

    fn save_prompt(&mut self, id: &str) {
        let prompt = self.prompt_drafts.get(id).cloned().unwrap_or_default();
        match self.context.db.set_agent_prompt(id, &prompt) {
            Ok(()) => { self.refresh(); self.set_toast("Prompt saved", false); }
            Err(error) => self.set_toast(format!("Prompt save failed: {error}"), true),
        }
    }

    fn create_task(&mut self) {
        let title = self.task_title.trim().to_owned();
        if title.is_empty() { self.set_toast("Task title is required", true); return; }
        let files: Vec<String> = self.task_files.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect();
        let assignee = if self.task_assignee.is_empty() { None } else { Some(self.task_assignee.as_str()) };
        match self.context.db.create_task(&title, self.task_description.trim(), assignee, &self.task_stage, &self.task_priority, &files) {
            Ok(_) => {
                self.task_title.clear(); self.task_description.clear(); self.task_files.clear(); self.new_task_open = false;
                self.refresh(); self.set_toast("Task saved", false);
            }
            Err(error) => self.set_toast(format!("Task save failed: {error}"), true),
        }
    }

    fn delete_task(&mut self, id: &str) {
        match self.context.db.delete_task(id) {
            Ok(()) => { self.refresh(); self.set_toast("Task removed", false); }
            Err(error) => self.set_toast(format!("Task remove failed: {error}"), true),
        }
    }

    fn retry_task(&mut self, id: &str) {
        match self.context.db.retry_task(id) {
            Ok(()) => { self.refresh(); self.set_toast("Task queued", false); }
            Err(error) => self.set_toast(format!("Retry failed: {error}"), true),
        }
    }

    fn assign_task(&mut self, task_id: &str, agent_id: Option<&str>) {
        match self.context.db.assign_task(task_id, agent_id) {
            Ok(()) => self.refresh(),
            Err(error) => self.set_toast(format!("Assignment failed: {error}"), true),
        }
    }

    fn submit_chat(&mut self) {
        let message = self.chat_draft.trim().to_owned();
        if message.is_empty() { return; }
        self.chat_draft.clear();
        let db = self.context.db.clone();
        let router = self.context.router.clone();
        let tx = self.events_tx.clone();
        let priority = self.priority_interrupt;
        self.context.runtime.spawn(async move {
            if priority {
                let result = db.append_priority_interrupt(&message);
                let event = match result {
                    Ok(task_id) => UiEvent { message: format!("Queued  /  {}", &task_id[..task_id.len().min(8)]), error: false },
                    Err(error) => UiEvent { message: format!("Queue failed: {error:#}"), error: true },
                };
                let _ = tx.send(event);
                return;
            }
            if let Err(error) = db.add_chat("ceo", &message, false, "sent") {
                let _ = tx.send(UiEvent { message: format!("Chat save failed: {error:#}"), error: true });
                return;
            }
            let snapshot = match db.snapshot() {
                Ok(snapshot) => snapshot,
                Err(error) => { let _ = tx.send(UiEvent { message: format!("SQLite: {error:#}"), error: true }); return; }
            };
            let Some(agent) = snapshot.agents.iter().find(|agent| {
                agent.api_key_id.is_some() && is_ops_manager(agent)
            }).cloned() else {
                let _ = tx.send(UiEvent { message: "No Ops Manager API configured".to_owned(), error: true });
                return;
            };
            let mut messages = vec![ChatMessage { role: "system".to_owned(), content: agent.prompt.clone() }];
            messages.extend(chat_context(&snapshot.chat));
            match router.complete_agent(&agent.id, messages).await {
                Ok(completion) => {
                    let save = db.add_chat("ops", &completion.content, false, "complete");
                    if save.is_ok() { let _ = db.add_memory(&agent.id, "", "chat", &completion.content); }
                    let _ = tx.send(UiEvent { message: if save.is_ok() { "Ops Manager replied".to_owned() } else { "Reply received; SQLite save failed".to_owned() }, error: save.is_err() });
                }
                Err(error) => { let _ = tx.send(UiEvent { message: format!("Ops Manager failed: {error:#}"), error: true }); }
            }
        });
    }

    fn render_account_gate(&mut self, ctx: &egui::Context) {
        let mut submit = false;
        egui::CentralPanel::default()
            .frame(egui::Frame::default().fill(OBSIDIAN))
            .show(ctx, |ui| {
                let vertical_padding = (ui.available_height() - 360.0_f32).max(0.0_f32) * 0.5_f32;
                ui.add_space(vertical_padding);
                ui.vertical_centered(|ui| {
                    egui::Frame::default()
                        .fill(PANEL)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .corner_radius(egui::CornerRadius::same(12))
                        .inner_margin(22.0_f32)
                        .show(ui, |ui| {
                            ui.set_min_width(340.0_f32);
                            ui.horizontal(|ui| {
                                icon_widget(ui, UiIcon::Brand, BLUE, 22.0_f32);
                                ui.heading(RichText::new("Ascension Dreams").color(BONE).size(17.0_f32));
                            });
                            ui.add_space(14.0_f32);
                            if self.account_setup_required {
                                ui.label(RichText::new("Create your profile").color(BONE).strong());
                                ui.add_space(8.0_f32);
                                field_label(ui, "Username");
                                let username = ui.add(TextEdit::singleline(&mut self.account_username_edit)
                                    .hint_text("Your name").desired_width(320.0_f32));
                                ui.add_space(8.0_f32);
                                field_label(ui, "Optional passcode");
                                let passcode = ui.add(TextEdit::singleline(&mut self.setup_passcode)
                                    .password(true).hint_text("At least 4 characters")
                                    .desired_width(320.0_f32));
                                submit = ui.add(primary_button("Create profile")).clicked()
                                    || ((username.has_focus() || passcode.has_focus())
                                        && ui.input(|input| input.key_pressed(egui::Key::Enter)));
                            } else {
                                ui.label(RichText::new("Sign in").color(BONE).strong());
                                ui.add_space(8.0_f32);
                                field_label(ui, "Username");
                                ui.label(RichText::new(&self.account_username).color(MUTED));
                                ui.add_space(8.0_f32);
                                field_label(ui, "Passcode");
                                let passcode = ui.add(TextEdit::singleline(&mut self.login_passcode)
                                    .password(true).hint_text("Enter your passcode")
                                    .desired_width(320.0_f32));
                                submit = ui.add(primary_button("Sign in")).clicked()
                                    || (passcode.has_focus()
                                        && ui.input(|input| input.key_pressed(egui::Key::Enter)));
                            }
                        });
                });
            });
        if submit {
            if self.account_setup_required { self.save_account_setup(); } else { self.login_account(); }
        }
    }

    fn render_add_agent(&mut self, ctx: &egui::Context) {
        if !self.new_agent_open { return; }
        let mut open = self.new_agent_open;
        let mut submit = false;
        let mut window_open = open;
        egui::Window::new("Add agent")
            .open(&mut window_open)
            .collapsible(false)
            .resizable(false)
            .default_width(420.0_f32)
            .show(ctx, |ui| {
                ui.set_min_width(380.0_f32);
                field_label(ui, "Name");
                let width = bounded_text_width(ui, 360.0_f32);
                ui.add(TextEdit::singleline(&mut self.agent_name).hint_text("Agent name").desired_width(width));
                ui.add_space(8.0_f32);
                field_label(ui, "Role preset");
                let selected_role = if self.agent_role.is_empty() { "Select role" } else { &self.agent_role };
                egui::ComboBox::from_id_salt("agent_role")
                    .selected_text(selected_role)
                    .width(250.0_f32)
                    .show_ui(ui, |ui| {
                        for preset in AGENT_PRESETS {
                            ui.selectable_value(&mut self.agent_role, preset.role.to_owned(), preset.role);
                        }
                    });
                ui.add_space(8.0_f32);
                field_label(ui, "API provider");
                let previous_provider = self.agent_provider.clone();
                egui::ComboBox::from_id_salt("agent_provider")
                    .selected_text(&self.agent_provider)
                    .width(180.0_f32)
                    .show_ui(ui, |ui| {
                        for provider in PROVIDERS { ui.selectable_value(&mut self.agent_provider, provider.to_owned(), provider); }
                    });
                if self.agent_provider != previous_provider { self.agent_model = provider_model(&self.agent_provider).to_owned(); }
                ui.horizontal(|ui| {
                    ui.add(TextEdit::singleline(&mut self.agent_model).hint_text("Model").desired_width(145.0_f32));
                    ui.add(TextEdit::singleline(&mut self.agent_key).password(true).hint_text("API key").desired_width(205.0_f32));
                });
                ui.add_space(12.0_f32);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(primary_button("Save agent")).clicked() { submit = true; }
                    if ui.button("Cancel").clicked() { open = false; }
                });
            });
            open &= window_open;
        self.new_agent_open = open;
        if submit { self.add_agent(); }
    }

    fn render_new_task(&mut self, ctx: &egui::Context) {
        if !self.new_task_open { return; }
        let mut open = self.new_task_open;
        let mut submit = false;
        let mut window_open = open;
        egui::Window::new("New task")
            .open(&mut window_open)
            .collapsible(false)
            .resizable(true)
            .default_width(480.0_f32)
            .show(ctx, |ui| {
                ui.set_min_width(440.0_f32);
                field_label(ui, "Title");
                let title_width = bounded_text_width(ui, 440.0_f32);
                ui.add(TextEdit::singleline(&mut self.task_title).hint_text("Work item").desired_width(title_width));
                ui.add_space(6.0_f32);
                field_label(ui, "Description");
                let description_width = bounded_text_width(ui, 440.0_f32);
                ui.add(TextEdit::multiline(&mut self.task_description).desired_rows(3).hint_text("Acceptance criteria and context").desired_width(description_width));
                ui.add_space(6.0_f32);
                field_label(ui, "Agent");
                let selected = self.snapshot.agents.iter().find(|agent| agent.id == self.task_assignee).map(|agent| agent.name.as_str()).unwrap_or("Unassigned");
                egui::ComboBox::from_id_salt("task_assignee").selected_text(selected).show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.task_assignee, String::new(), "Unassigned");
                    for agent in &self.snapshot.agents {
                        let text = if agent.api_key_id.is_some() { agent.name.as_str() } else { "No API" };
                        ui.selectable_value(&mut self.task_assignee, agent.id.clone(), format!("{}  /  {}", agent.name, text));
                    }
                });
                ui.horizontal(|ui| {
                    field_label(ui, "Stage");
                    egui::ComboBox::from_id_salt("task_stage").selected_text(&self.task_stage).show_ui(ui, |ui| {
                        for stage in STAGES { ui.selectable_value(&mut self.task_stage, stage.to_owned(), stage); }
                    });
                    field_label(ui, "Priority");
                    egui::ComboBox::from_id_salt("task_priority").selected_text(&self.task_priority).show_ui(ui, |ui| {
                        for priority in ["P0", "P1", "P2", "P3"] { ui.selectable_value(&mut self.task_priority, priority.to_owned(), priority); }
                    });
                });
                ui.add_space(6.0_f32);
                field_label(ui, "Write paths - one relative path per line");
                let files_width = bounded_text_width(ui, 440.0_f32);
                ui.add(TextEdit::multiline(&mut self.task_files).desired_rows(3).hint_text("src/file.rs").desired_width(files_width));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(primary_button("+ Add task")).clicked() { submit = true; }
                    if ui.button("Cancel").clicked() { open = false; }
                });
            });
            open &= window_open;
        self.new_task_open = open;
        if submit { self.create_task(); }
    }

    fn render_topbar(&mut self, ctx: &egui::Context) {
        let mut save_project = false;
        egui::TopBottomPanel::top("command_bar")
            .exact_height(48.0_f32)
            .frame(egui::Frame::default().fill(OBSIDIAN).stroke(Stroke::new(1.0_f32, BORDER)))
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.add_space(5.0_f32);
                    icon_widget(ui, UiIcon::Brand, BONE, 18.0_f32);
                    ui.label(RichText::new("Ascension Dreams").color(BONE).strong());
                    ui.separator();
                    ui.add(TextEdit::singleline(&mut self.project_path_edit).hint_text("Project path").desired_width(210.0_f32));
                    if icon_button(ui, UiIcon::Save, MUTED, Vec2::new(26.0_f32, 26.0_f32))
                        .on_hover_text("Save project path").clicked() { save_project = true; }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (run_label, run_icon) = if self.snapshot.is_running { ("Pause", UiIcon::Pause) } else { ("Run", UiIcon::Play) };
                        ui.horizontal(|ui| {
                            icon_widget(ui, run_icon, if self.snapshot.is_running { OCHRE } else { SAGE }, 14.0_f32);
                            if ui.add(primary_button(run_label)).clicked() { self.set_running(); }
                        });
                        ui.add_space(7.0_f32);
                        ui.label(RichText::new("SQLite WAL").color(MUTED).size(10.0_f32));
                        ui.separator();
                        ui.label(RichText::new(&self.account_username).color(BONE).strong());
                        ui.add_space(7.0_f32);
                    });
                });
            });
        if save_project { self.save_project(); }
    }

    fn render_rail(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("icon_rail")
            .exact_width(58.0_f32)
            .frame(egui::Frame::default().fill(OBSIDIAN).stroke(Stroke::new(1.0_f32, BORDER)).inner_margin(5.0_f32))
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(5.0_f32);
                    for (view, icon, hint) in [
                        (View::Board, UiIcon::Board, "Board"), (View::Tasks, UiIcon::Tasks, "Tasks"),
                        (View::Agents, UiIcon::Agent, "Agents"), (View::Telemetry, UiIcon::Pulse, "Telemetry"),
                        (View::Red, UiIcon::Sword, "Red Team"), (View::Blue, UiIcon::Shield, "Blue Team"),
                        (View::Runs, UiIcon::Clock, "Runs"), (View::Settings, UiIcon::Gear, "Settings"),
                    ] {
                        let selected = self.view == view;
                        let color = if selected { BLUE } else { MUTED };
                        if icon_button(ui, icon, color, Vec2::new(44.0_f32, 40.0_f32))
                            .on_hover_text(hint).clicked() { self.view = view; }
                    }
                    ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
                        ui.add_space(7.0_f32);
                        ui.label(RichText::new("AD").color(MUTED).monospace().size(9.0_f32));
                    });
                });
            });
    }

    fn render_manager_dock(&mut self, ctx: &egui::Context) {
        let width = if self.dock_collapsed { 44.0_f32 } else { 294.0_f32 };
        egui::SidePanel::right("ops_dock")
            .exact_width(width)
            .resizable(false)
            .frame(egui::Frame::default().fill(OBSIDIAN).stroke(Stroke::new(1.0_f32, BORDER)).inner_margin(10.0_f32))
            .show(ctx, |ui| {
                if self.dock_collapsed {
                    if icon_button(ui, UiIcon::ChevronLeft, MUTED, Vec2::new(28.0_f32, 32.0_f32))
                        .on_hover_text("Open Ops Manager").clicked() { self.dock_collapsed = false; }
                    return;
                }
                ui.horizontal(|ui| {
                    icon_widget(ui, UiIcon::Agent, BLUE, 17.0_f32);
                    ui.heading(RichText::new("Ops Manager").color(BONE).size(14.0_f32));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, UiIcon::ChevronRight, MUTED, Vec2::new(24.0_f32, 24.0_f32))
                            .on_hover_text("Collapse dock").clicked() { self.dock_collapsed = true; }
                        ui.label(RichText::new(if self.snapshot.is_running { "RUNNING" } else { "PAUSED" })
                            .color(if self.snapshot.is_running { BLUE } else { MUTED }).monospace().size(8.0_f32));
                    });
                });
                ui.separator();
                let chat_height = (ui.available_height() - 120.0_f32).max(80.0_f32);
                egui::ScrollArea::vertical().id_salt("manager_chat_scroll").stick_to_bottom(true).max_height(chat_height).show(ui, |ui| {
                    if self.snapshot.chat.is_empty() {
                        ui.colored_label(MUTED, "No messages");
                    } else {
                        for entry in &self.snapshot.chat {
                            let color = if entry.role == "ceo" { BLUE } else if entry.role == "ops" { BONE } else { MUTED };
                            ui.horizontal(|ui| {
                                let label = if entry.role == "ceo" { "YOU" } else if entry.role == "ops" { "OPS" } else { "SYS" };
                                ui.label(RichText::new(label).color(color).monospace().size(9.0_f32).strong());
                                if entry.priority_interrupt { ui.label(RichText::new("P0").color(OCHRE).monospace().size(9.0_f32)); }
                            });
                            egui::Frame::default().fill(if entry.role == "ceo" { RAISED } else { PANEL })
                                .stroke(Stroke::new(1.0_f32, BORDER)).corner_radius(egui::CornerRadius::same(8))
                                .inner_margin(8.0_f32).show(ui, |ui| {
                                    ui.label(RichText::new(&entry.message).color(BONE).size(10.0_f32));
                                });
                            ui.add_space(7.0_f32);
                        }
                    }
                });
                ui.separator();
                ui.checkbox(&mut self.priority_interrupt, "Priority interrupt");
                ui.horizontal(|ui| {
                    let input_width = (bounded_text_width(ui, 240.0_f32) - 42.0_f32).max(1.0_f32);
                    let input = ui.add(TextEdit::multiline(&mut self.chat_draft).desired_rows(2)
                        .hint_text("Message").desired_width(input_width));
                    let send = icon_button(ui, UiIcon::Send, BLUE, Vec2::new(32.0_f32, 34.0_f32))
                        .on_hover_text("Send or queue");
                    if send.clicked() || (input.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && i.modifiers.command)) { self.submit_chat(); }
                });
            });
    }

    fn render_main(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::default().fill(OBSIDIAN).inner_margin(7.0_f32))
            .show(ctx, |ui| {
                egui::Frame::default()
                    .fill(PANEL)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .corner_radius(egui::CornerRadius::same(12))
                    .inner_margin(12.0_f32)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                            match self.view {
                                View::Board => self.view_board(ui),
                                View::Tasks => self.view_tasks(ui),
                                View::Agents => self.view_agents(ui),
                                View::Telemetry => self.view_telemetry(ui),
                                View::Red => self.view_security(ui, true),
                                View::Blue => self.view_security(ui, false),
                                View::Runs => self.view_runs(ui),
                                View::Settings => self.view_settings(ui),
                            }
                        });
                    });
            });
    }

    fn view_board(&mut self, ui: &mut egui::Ui) {
        ui.heading(RichText::new("CEO Board").color(BONE).size(18.0_f32));
        ui.add_space(10.0_f32);
        ui.horizontal_wrapped(|ui| {
            metric(ui, UiIcon::Agent, self.snapshot.agents.len().to_string(), "Agents", BLUE);
            metric(ui, UiIcon::Tasks, self.snapshot.tasks.iter().filter(|task| task.status == "queued" || task.status == "in_progress").count().to_string(), "Open tasks", OCHRE);
            metric(ui, UiIcon::Shield, self.snapshot.threats.iter().filter(|threat| threat.state == "open").count().to_string(), "Findings", RED);
            metric(ui, UiIcon::Clock, self.snapshot.runs.len().to_string(), "Runs", SAGE);
        });
        ui.add_space(10.0_f32);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Pipeline").color(BONE).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("+ Task").clicked() { self.new_task_open = true; self.view = View::Tasks; }
                });
            });
            ui.separator();
            egui::ScrollArea::horizontal().show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    for stage in STAGES {
                        egui::Frame::default().fill(OBSIDIAN).stroke(Stroke::new(1.0_f32, BORDER))
                            .corner_radius(egui::CornerRadius::same(8)).inner_margin(7.0_f32).show(ui, |ui| {
                            ui.set_min_width(140.0_f32);
                            let count = self.snapshot.tasks.iter().filter(|task| task.stage == stage).count();
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(stage_label(stage)).color(stage_color(stage)).strong());
                                ui.label(RichText::new(count.to_string()).color(MUTED).monospace());
                            });
                            ui.add_space(5.0_f32);
                            let tasks: Vec<Task> = self.snapshot.tasks.iter().filter(|task| task.stage == stage).cloned().collect();
                            if tasks.is_empty() { ui.colored_label(MUTED, "No items"); }
                            for task in tasks { self.task_card(ui, &task); }
                        });
                        ui.add_space(6.0_f32);
                    }
                });
            });
        });
        ui.add_space(10.0_f32);
        ui.horizontal_top(|ui| {
            card_sized(ui, 1, |ui| {
                ui.label(RichText::new("Agents").color(BONE).strong()); ui.separator();
                for agent in self.snapshot.agents.iter().filter(|agent| agent.state == "busy" || agent.state == "ready").take(7) {
                    ui.horizontal(|ui| {
                        let state_color = if agent.state == "busy" { BLUE } else { SAGE };
                        ui.label(RichText::new(&agent.name).color(BONE));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(agent.state.to_ascii_uppercase()).color(state_color).monospace().size(9.0_f32));
                        });
                    });
                }
                if !self.snapshot.agents.iter().any(|agent| agent.state == "busy" || agent.state == "ready") { ui.colored_label(MUTED, "No active agents"); }
            });
            ui.add_space(8.0_f32);
            card_sized(ui, 1, |ui| {
                ui.label(RichText::new("Findings").color(BONE).strong()); ui.separator();
                if self.snapshot.threats.is_empty() { ui.colored_label(MUTED, "No findings"); }
                for threat in self.snapshot.threats.iter().take(6) {
                    ui.horizontal(|ui| {
                        ui.colored_label(severity_color(&threat.severity), threat.severity.to_ascii_uppercase());
                        ui.label(RichText::new(&threat.title).color(BONE));
                    });
                }
            });
        });
    }

    fn task_card(&mut self, ui: &mut egui::Ui, task: &Task) {
        egui::Frame::default().fill(PANEL).stroke(Stroke::new(1.0_f32, BORDER))
            .corner_radius(egui::CornerRadius::same(8)).inner_margin(7.0_f32).show(ui, |ui| {
            ui.set_min_width(124.0_f32);
            ui.horizontal(|ui| {
                ui.label(RichText::new(&task.priority).color(priority_color(&task.priority)).monospace().size(9.0_f32));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("Remove").on_hover_text("Remove task").clicked() { self.delete_task(&task.id); }
                });
            });
            ui.label(RichText::new(&task.title).color(BONE).strong().size(10.0_f32));
            if !task.description.is_empty() { ui.label(RichText::new(&task.description).color(MUTED).size(9.0_f32)); }
            ui.horizontal(|ui| {
                icon_widget(ui, UiIcon::Agent, MUTED, 12.0_f32);
                ui.label(RichText::new(if task.assignee.is_empty() { "Unassigned" } else { task.assignee.as_str() }).color(MUTED).size(9.0_f32));
                if !task.locked_files.is_empty() { ui.label(RichText::new(format!("{} locked", task.locked_files.len())).color(OCHRE).size(9.0_f32)); }
            });
            if task.status == "failed" {
                if ui.small_button("Retry").clicked() { self.retry_task(&task.id); }
            } else if task.status == "queued" {
                ui.label(RichText::new("QUEUED").color(if self.snapshot.is_running { BLUE } else { MUTED }).monospace().size(8.0_f32));
            } else if task.status == "in_progress" {
                ui.label(RichText::new("RUNNING").color(BLUE).monospace().size(8.0_f32));
            }
        });
    }

    fn view_tasks(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Tasks").color(BONE).size(18.0_f32));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(primary_button("+ Add")).clicked() { self.new_task_open = true; }
            });
        });
        ui.add_space(9.0_f32);
        let tasks = self.snapshot.tasks.clone();
        let agents = self.snapshot.agents.clone();
        for task in &tasks {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(priority_color(&task.priority), &task.priority);
                    ui.label(RichText::new(&task.title).color(BONE).strong());
                    ui.label(RichText::new(stage_label(&task.stage)).color(BLUE).monospace().size(9.0_f32));
                    ui.label(RichText::new(&task.status).color(if task.status == "failed" { RED } else { MUTED }).monospace().size(9.0_f32));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Remove").on_hover_text("Remove").clicked() { self.delete_task(&task.id); }
                        if task.status == "failed" && ui.small_button("Retry").clicked() { self.retry_task(&task.id); }
                        if let Some(index) = STAGES.iter().position(|stage| *stage == task.stage.as_str()) {
                            if index + 1 < STAGES.len() && ui.small_button("Next").on_hover_text("Advance stage").clicked() {
                                let _ = self.context.db.move_task(&task.id, STAGES[index + 1]); self.refresh();
                            }
                            if index > 0 && ui.small_button("Back").on_hover_text("Move back").clicked() {
                                let _ = self.context.db.move_task(&task.id, STAGES[index - 1]); self.refresh();
                            }
                        }
                    });
                });
                if !task.description.is_empty() { ui.label(RichText::new(&task.description).color(MUTED).size(10.0_f32)); }
                ui.horizontal_wrapped(|ui| {
                    let current_assignee = task.assignee_id.clone().unwrap_or_default();
                    let mut selected_assignee = current_assignee.clone();
                    let selected_name = agents.iter().find(|agent| agent.id == selected_assignee).map(|agent| agent.name.as_str()).unwrap_or("Unassigned");
                    ui.add_enabled_ui(task.status != "in_progress", |ui| {
                        egui::ComboBox::from_id_salt(("task_agent", &task.id))
                            .selected_text(selected_name)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut selected_assignee, String::new(), "Unassigned");
                                for agent in &agents {
                                    let suffix = if agent.api_key_id.is_some() { "" } else { " - No API" };
                                    ui.selectable_value(&mut selected_assignee, agent.id.clone(), format!("{}{}", agent.name, suffix));
                                }
                            });
                    });
                    if selected_assignee != current_assignee {
                        self.assign_task(&task.id, if selected_assignee.is_empty() { None } else { Some(&selected_assignee) });
                    }
                    for path in &task.allowed_files { ui.label(RichText::new(format!("ALLOW {path}")).color(OCHRE).monospace().size(9.0_f32)); }
                    for path in &task.locked_files { ui.label(RichText::new(format!("LOCK {path}")).color(BLUE).monospace().size(9.0_f32)); }
                });
                if !task.result.is_empty() { ui.label(RichText::new(&task.result).color(MUTED).size(9.0_f32)); }
            });
            ui.add_space(6.0_f32);
        }
        if self.snapshot.tasks.is_empty() { card(ui, |ui| { ui.colored_label(MUTED, "No tasks"); }); }
    }

    fn view_agents(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Agents").color(BONE).size(18.0_f32));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(primary_button("+ Add agent")).clicked() { self.new_agent_open = true; }
            });
        });
        ui.add_space(9.0_f32);
        let agents = self.snapshot.agents.clone();
        if agents.is_empty() {
            card(ui, |ui| { ui.colored_label(MUTED, "No agents"); });
        } else {
            egui::Grid::new("agent_grid").num_columns(2).spacing(Vec2::new(9.0_f32, 9.0_f32)).show(ui, |ui| {
                for (index, agent) in agents.iter().enumerate() {
                    self.agent_card(ui, agent);
                    if index % 2 == 1 { ui.end_row(); }
                }
            });
        }
        self.render_add_agent(ui.ctx());
    }

    fn agent_card(&mut self, ui: &mut egui::Ui, agent: &Agent) {
        let key_mask = agent.api_key_id.as_ref().and_then(|id| self.snapshot.keys.iter().find(|key| &key.id == id)).map(|key| key.masked.clone()).unwrap_or_default();
        card_sized(ui, 1, |ui| {
            ui.set_min_width(270.0_f32);
            ui.horizontal(|ui| {
                icon_widget(ui, UiIcon::Agent, BLUE, 16.0_f32);
                ui.vertical(|ui| {
                    ui.label(RichText::new(&agent.name).color(BONE).strong());
                    ui.label(RichText::new(&agent.role).color(MUTED).size(9.0_f32));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("Remove").on_hover_text("Remove agent and unshared key").clicked() { self.remove_agent(&agent.id); }
                    if agent.api_key_id.is_some() && ui.small_button("Test").on_hover_text("Send a provider request").clicked() { self.test_agent(agent.id.clone(), agent.name.clone()); }
                });
            });
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                if agent.api_key_id.is_some() {
                    ui.colored_label(SAGE, "READY");
                    ui.label(RichText::new(format!("{} / {}", agent.provider, agent.model)).color(MUTED).monospace().size(9.0_f32));
                    if !key_mask.is_empty() { ui.label(RichText::new(key_mask).color(MUTED).monospace().size(9.0_f32)); }
                } else {
                    ui.colored_label(MUTED, "NO API");
                }
            });
            egui::CollapsingHeader::new("Prompt").id_salt(format!("prompt_{}", agent.id)).show(ui, |ui| {
                let value = self.prompt_drafts.entry(agent.id.clone()).or_insert_with(|| agent.prompt.clone());
                let width = bounded_text_width(ui, 300.0_f32);
                ui.add(TextEdit::multiline(value).desired_rows(3).desired_width(width));
                if ui.small_button("Save").clicked() { self.save_prompt(&agent.id); }
            });
        });
    }

    fn view_telemetry(&self, ui: &mut egui::Ui) {
        ui.heading(RichText::new("Telemetry").color(BONE).size(18.0_f32));
        ui.add_space(9.0_f32);
        card(ui, |ui| {
            ui.label(RichText::new("Provider / model state").color(BONE).strong());
            ui.separator();
            if self.snapshot.provider_states.is_empty() {
                ui.colored_label(MUTED, "No provider responses");
            } else {
                for state in &self.snapshot.provider_states {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{}  /  {}", state.provider, state.model)).color(BONE));
                        if state.cooldown_until > unix_now() {
                            ui.colored_label(OCHRE, format!("{}s cooldown", state.cooldown_until - unix_now()));
                        } else if let Some(status) = state.last_status {
                            ui.colored_label(if status >= 400 { RED } else { SAGE }, format!("HTTP {status}"));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if let Some(value) = state.requests_remaining { ui.label(RichText::new(format!("{value} req left")).color(MUTED).monospace().size(9.0_f32)); }
                        });
                    });
                }
            }
        });
        ui.add_space(8.0_f32);
        card(ui, |ui| {
            ui.label(RichText::new("Observed usage").color(BONE).strong()); ui.separator();
            if self.snapshot.telemetry.is_empty() {
                ui.colored_label(MUTED, "No telemetry recorded");
            } else {
                for item in self.snapshot.telemetry.iter().take(100) {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&item.metric).color(BLUE).monospace().size(9.0_f32));
                        ui.label(RichText::new(format!("{}  /  {}", item.provider, item.model)).color(BONE));
                        if let Some(value) = item.value { ui.label(RichText::new(format!("{value:.1} {}", item.unit)).color(MUTED).monospace().size(9.0_f32)); }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| { ui.label(RichText::new(&item.sampled_at).color(MUTED).monospace().size(8.0_f32)); });
                    });
                    ui.separator();
                }
            }
        });
    }

    fn view_security(&self, ui: &mut egui::Ui, red: bool) {
        let title = if red { "Red POV" } else { "Blue POV" };
        ui.heading(RichText::new(title).color(BONE).size(18.0_f32));
        ui.add_space(9.0_f32);
        let team = if red { "red" } else { "blue" };
        let logs: Vec<_> = self.snapshot.logs.iter().filter(|log| log.team == team).collect();
        card(ui, |ui| {
            ui.label(RichText::new(if red { "Activity" } else { "Defense" }).color(BONE).strong()); ui.separator();
            if logs.is_empty() { ui.colored_label(MUTED, "No recorded events"); }
            for log in logs {
                    ui.horizontal(|ui| {
                        let level_color = if log.level == "error" { RED } else if log.level == "warning" { OCHRE } else { BLUE };
                        ui.colored_label(level_color, log.level.to_ascii_uppercase());
                        ui.label(RichText::new(&log.actor).color(BONE).strong());
                    ui.label(RichText::new(&log.stream).color(MUTED).monospace().size(9.0_f32));
                    ui.label(RichText::new(&log.message).color(BONE));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| { ui.label(RichText::new(&log.created_at).color(MUTED).monospace().size(8.0_f32)); });
                });
                ui.separator();
            }
        });
        ui.add_space(8.0_f32);
        card(ui, |ui| {
            ui.label(RichText::new("Findings").color(BONE).strong()); ui.separator();
            let threats: Vec<_> = self.snapshot.threats.iter().filter(|threat| {
                let source = threat.source.to_ascii_lowercase();
                if red { source.starts_with("red") } else { source.starts_with("blue") }
            }).collect();
            if threats.is_empty() { ui.colored_label(MUTED, "No findings"); }
            for threat in threats {
                ui.horizontal(|ui| {
                    ui.colored_label(severity_color(&threat.severity), threat.severity.to_ascii_uppercase());
                    ui.label(RichText::new(&threat.title).color(BONE).strong());
                });
                ui.label(RichText::new(format!("{} / {}", threat.target, threat.description)).color(MUTED).size(9.0_f32));
            }
        });
    }

    fn view_runs(&self, ui: &mut egui::Ui) {
        ui.heading(RichText::new("Run history").color(BONE).size(18.0_f32));
        ui.add_space(9.0_f32);
        card(ui, |ui| {
            if self.snapshot.runs.is_empty() { ui.colored_label(MUTED, "No runs recorded"); }
            for run in &self.snapshot.runs {
                ui.horizontal(|ui| {
                    let state_color = if run.state == "done" { SAGE } else if run.state == "running" { BLUE } else { RED };
                    ui.label(RichText::new(run.state.to_ascii_uppercase()).color(state_color).monospace().size(9.0_f32));
                    ui.label(RichText::new(&run.agent_id).color(MUTED));
                    ui.label(RichText::new(&run.task_id).color(MUTED).monospace().size(8.0_f32));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| { ui.label(RichText::new(&run.started_at).color(MUTED).monospace().size(8.0_f32)); });
                });
                if !run.summary.is_empty() { ui.label(RichText::new(&run.summary).color(BONE).size(9.0_f32)); }
                if !run.error.is_empty() { ui.label(RichText::new(&run.error).color(RED).size(9.0_f32)); }
                ui.separator();
            }
        });
    }

    fn view_settings(&mut self, ui: &mut egui::Ui) {
        ui.heading(RichText::new("Settings").color(BONE).size(18.0_f32));
        ui.add_space(9.0_f32);
        let mut save_profile = false;
        let mut request_reset = false;
        let account_has_passcode = self.account_has_passcode;
        card(ui, |ui| {
            ui.label(RichText::new("Profile").color(BONE).strong());
            ui.separator();
            field_label(ui, "Username");
            let username_width = bounded_text_width(ui, 480.0_f32);
            ui.add(TextEdit::singleline(&mut self.account_username_edit).desired_width(username_width));
            ui.add_space(6.0_f32);
            field_label(ui, "New passcode");
            let passcode_width = bounded_text_width(ui, 480.0_f32);
            ui.add(TextEdit::singleline(&mut self.profile_passcode).password(true)
                .hint_text("Leave blank to keep the current passcode").desired_width(passcode_width));
            if account_has_passcode {
                ui.checkbox(&mut self.remove_profile_passcode, "Remove passcode and enable automatic sign-in");
            }
            ui.horizontal(|ui| {
                if ui.add(primary_button("Save profile")).clicked() { save_profile = true; }
                if ui.button("Reset profile").clicked() { request_reset = true; }
            });
        });
        if save_profile { self.save_profile(); }
        if request_reset { self.reset_profile_open = true; }

        ui.add_space(8.0_f32);
        card(ui, |ui| {
            field_label(ui, "Project path");
            ui.horizontal(|ui| {
                let width = (bounded_text_width(ui, 520.0_f32) - 52.0_f32).max(1.0_f32);
                ui.add(TextEdit::singleline(&mut self.project_path_edit).desired_width(width));
                if ui.button("Save").clicked() { self.save_project(); }
            });
            ui.add_space(8.0_f32);
            field_label(ui, "Local target URL - loopback HEAD only");
            ui.horizontal(|ui| {
                let width = (bounded_text_width(ui, 520.0_f32) - 52.0_f32).max(1.0_f32);
                ui.add(TextEdit::singleline(&mut self.target_url_edit).hint_text("http://127.0.0.1:3000").desired_width(width));
                if ui.button("Save").clicked() { self.save_project(); }
            });
            ui.add_space(8.0_f32);
            ui.label(RichText::new(format!("SQLite / {}", self.context.db.path().display())).color(MUTED).monospace().size(9.0_f32));
            ui.label(RichText::new("WAL / synchronous NORMAL / API keys stored locally, not encrypted at rest").color(OCHRE).size(9.0_f32));
        });
        ui.add_space(8.0_f32);
        card(ui, |ui| {
            ui.label(RichText::new("Memory").color(BONE).strong()); ui.separator();
            if self.snapshot.memories.is_empty() { ui.colored_label(MUTED, "No memory notes"); }
            for note in self.snapshot.memories.iter().take(30) {
                let name = self.snapshot.agents.iter().find(|agent| agent.id == note.agent_id).map(|agent| agent.name.as_str()).unwrap_or("Removed agent");
                ui.horizontal(|ui| { ui.label(RichText::new(name).color(BLUE)); ui.label(RichText::new(&note.kind).color(MUTED).monospace().size(9.0_f32)); });
                ui.label(RichText::new(&note.content).color(BONE).size(9.0_f32));
            }
        });
    }

    fn render_reset_profile(&mut self, ctx: &egui::Context) {
        if !self.reset_profile_open { return; }
        let mut open = self.reset_profile_open;
        let mut confirm = false;
        let mut window_open = open;
        egui::Window::new("Reset profile")
            .open(&mut window_open)
            .collapsible(false)
            .resizable(false)
            .default_width(330.0_f32)
            .show(ctx, |ui| {
                ui.label(RichText::new("This removes the local username and passcode. Workspace data will be kept.").color(MUTED));
                ui.add_space(12.0_f32);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(primary_button("Reset profile")).clicked() { confirm = true; open = false; }
                    if ui.button("Cancel").clicked() { open = false; }
                });
            });
            open &= window_open;
        self.reset_profile_open = open;
        if confirm { self.reset_profile(); }
    }

    fn render_toast(&self, ctx: &egui::Context) {
        if let Some((message, is_error, created)) = &self.toast {
            if created.elapsed() < Duration::from_secs(4) {
                egui::Area::new("toast_area".into()).anchor(egui::Align2::RIGHT_BOTTOM, [-16.0_f32, -16.0_f32]).show(ctx, |ui| {
                    egui::Frame::default().fill(RAISED)
                        .stroke(Stroke::new(1.0_f32, if *is_error { RED } else { BORDER }))
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(10.0_f32)
                        .show(ui, |ui| {
                            ui.colored_label(if *is_error { RED } else { BONE }, message);
                        });
                });
            }
        }
    }
}

impl eframe::App for MissionControlApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events();
        if !self.account_authenticated {
            self.render_account_gate(ctx);
            self.render_toast(ctx);
            ctx.request_repaint_after(Duration::from_millis(500));
            return;
        }
        if self.last_refresh.elapsed() >= Duration::from_millis(900) { self.refresh(); }
        self.render_topbar(ctx);
        self.render_rail(ctx);
        self.render_manager_dock(ctx);
        self.render_main(ctx);
        self.render_new_task(ctx);
        self.render_reset_profile(ctx);
        self.render_toast(ctx);
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}

fn apply_theme(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(7.0_f32, 7.0_f32);
    style.spacing.button_padding = Vec2::new(8.0_f32, 5.0_f32);
    style.visuals = egui::Visuals::dark();
    style.visuals.window_fill = PANEL;
    style.visuals.panel_fill = OBSIDIAN;
    style.visuals.extreme_bg_color = BLACK;
    style.visuals.faint_bg_color = RAISED;
    style.visuals.selection.bg_fill = BLUE_DEEP;
    style.visuals.selection.stroke = Stroke::new(1.0_f32, BLUE);
    style.visuals.widgets.noninteractive.bg_fill = PANEL;
    style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, BONE);
    style.visuals.widgets.inactive.bg_fill = RAISED;
    style.visuals.widgets.inactive.weak_bg_fill = PANEL;
    style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, MUTED);
    style.visuals.widgets.hovered.bg_fill = BORDER;
    style.visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, BONE);
    style.visuals.widgets.active.bg_fill = BLUE_DEEP;
    style.visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, BONE);
    style.visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::same(8);
    style.visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(8);
    style.visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(8);
    style.visuals.widgets.active.corner_radius = egui::CornerRadius::same(8);
    style.visuals.widgets.open.corner_radius = egui::CornerRadius::same(8);
    style.visuals.window_corner_radius = egui::CornerRadius::same(12);
    style.visuals.menu_corner_radius = egui::CornerRadius::same(8);
    style.visuals.window_stroke = Stroke::new(1.0_f32, BORDER);
    ctx.set_style(style);
}

fn finite_dimension(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value > 0.0_f32 {
        value.min(640.0_f32).max(1.0_f32)
    } else if fallback.is_finite() && fallback > 0.0_f32 {
        fallback.min(640.0_f32).max(1.0_f32)
    } else {
        320.0_f32
    }
}

fn bounded_text_width(ui: &egui::Ui, fallback: f32) -> f32 {
    finite_dimension(ui.available_width(), fallback)
}

fn icon_widget(ui: &mut egui::Ui, icon: UiIcon, color: Color32, size: f32) -> egui::Response {
    let size = finite_dimension(size, 16.0_f32);
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    let inset = (size * 0.08_f32).min(2.0_f32);
    paint_icon(ui.painter(), rect.shrink(inset), icon, color);
    response
}

fn icon_button(ui: &mut egui::Ui, icon: UiIcon, color: Color32, size: Vec2) -> egui::Response {
    let size = Vec2::new(finite_dimension(size.x, 32.0_f32), finite_dimension(size.y, 32.0_f32));
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(rect, egui::CornerRadius::same(6), RAISED);
    }
    let icon_size = finite_dimension(size.x.min(size.y) * 0.58_f32, 16.0_f32);
    let icon_rect = egui::Rect::from_center_size(rect.center(), Vec2::splat(icon_size));
    paint_icon(ui.painter(), icon_rect, icon, color);
    response
}

fn paint_icon(painter: &egui::Painter, rect: egui::Rect, icon: UiIcon, color: Color32) {
    let width = finite_dimension(rect.width(), 16.0_f32);
    let height = finite_dimension(rect.height(), 16.0_f32);
    let stroke = Stroke::new((width.min(height) * 0.085_f32).max(1.2_f32), color);
    let point = |x: f32, y: f32| egui::Pos2::new(rect.left() + width * x, rect.top() + height * y);
    let line = |from: egui::Pos2, to: egui::Pos2| painter.line_segment([from, to], stroke);
    let line_path = |points: &[(f32, f32)]| {
        for pair in points.windows(2) { line(point(pair[0].0, pair[0].1), point(pair[1].0, pair[1].1)); }
    };
    match icon {
        UiIcon::Brand => {
            line_path(&[(0.5_f32, 0.08_f32), (0.9_f32, 0.5_f32), (0.5_f32, 0.92_f32), (0.1_f32, 0.5_f32), (0.5_f32, 0.08_f32)]);
            line_path(&[(0.5_f32, 0.28_f32), (0.72_f32, 0.5_f32), (0.5_f32, 0.72_f32), (0.28_f32, 0.5_f32), (0.5_f32, 0.28_f32)]);
        }
        UiIcon::Board => {
            for (left, top, right, bottom) in [(0.13_f32, 0.13_f32, 0.43_f32, 0.43_f32), (0.57_f32, 0.13_f32, 0.87_f32, 0.43_f32), (0.13_f32, 0.57_f32, 0.43_f32, 0.87_f32), (0.57_f32, 0.57_f32, 0.87_f32, 0.87_f32)] {
                line_path(&[(left, top), (right, top), (right, bottom), (left, bottom), (left, top)]);
            }
        }
        UiIcon::Tasks => {
            for y in [0.25_f32, 0.5_f32, 0.75_f32] {
                painter.circle_filled(point(0.2_f32, y), width.min(height) * 0.055_f32, color);
                line(point(0.36_f32, y), point(0.84_f32, y));
            }
        }
        UiIcon::Agent => {
            painter.circle_stroke(point(0.5_f32, 0.31_f32), width.min(height) * 0.15_f32, stroke);
            line_path(&[(0.2_f32, 0.86_f32), (0.25_f32, 0.68_f32), (0.38_f32, 0.57_f32), (0.5_f32, 0.54_f32), (0.62_f32, 0.57_f32), (0.75_f32, 0.68_f32), (0.8_f32, 0.86_f32)]);
        }
        UiIcon::Pulse => line_path(&[(0.08_f32, 0.52_f32), (0.28_f32, 0.52_f32), (0.4_f32, 0.25_f32), (0.56_f32, 0.78_f32), (0.68_f32, 0.46_f32), (0.92_f32, 0.46_f32)]),
        UiIcon::Sword => {
            line_path(&[(0.72_f32, 0.16_f32), (0.31_f32, 0.69_f32), (0.23_f32, 0.79_f32)]);
            line_path(&[(0.62_f32, 0.23_f32), (0.78_f32, 0.35_f32)]);
            line_path(&[(0.19_f32, 0.64_f32), (0.39_f32, 0.8_f32)]);
            line_path(&[(0.18_f32, 0.81_f32), (0.28_f32, 0.9_f32)]);
        }
        UiIcon::Shield => line_path(&[(0.2_f32, 0.16_f32), (0.8_f32, 0.16_f32), (0.77_f32, 0.57_f32), (0.67_f32, 0.73_f32), (0.5_f32, 0.88_f32), (0.33_f32, 0.73_f32), (0.23_f32, 0.57_f32), (0.2_f32, 0.16_f32)]),
        UiIcon::Clock => {
            painter.circle_stroke(point(0.5_f32, 0.5_f32), width.min(height) * 0.37_f32, stroke);
            line_path(&[(0.5_f32, 0.27_f32), (0.5_f32, 0.51_f32), (0.69_f32, 0.62_f32)]);
        }
        UiIcon::Gear => {
            painter.circle_stroke(point(0.5_f32, 0.5_f32), width.min(height) * 0.22_f32, stroke);
            painter.circle_stroke(point(0.5_f32, 0.5_f32), width.min(height) * 0.08_f32, stroke);
            for angle in 0..8 {
                let radians = (angle as f32) * std::f32::consts::FRAC_PI_4;
                let (sin, cos) = radians.sin_cos();
                line(point(0.5_f32 + cos * 0.29_f32, 0.5_f32 + sin * 0.29_f32), point(0.5_f32 + cos * 0.43_f32, 0.5_f32 + sin * 0.43_f32));
            }
        }
        UiIcon::Save => {
            line_path(&[(0.2_f32, 0.12_f32), (0.8_f32, 0.12_f32), (0.8_f32, 0.88_f32), (0.2_f32, 0.88_f32), (0.2_f32, 0.12_f32)]);
            line_path(&[(0.33_f32, 0.16_f32), (0.33_f32, 0.43_f32), (0.67_f32, 0.43_f32), (0.67_f32, 0.16_f32)]);
            line_path(&[(0.35_f32, 0.67_f32), (0.47_f32, 0.79_f32), (0.7_f32, 0.57_f32)]);
        }
        UiIcon::Play => line_path(&[(0.34_f32, 0.2_f32), (0.76_f32, 0.5_f32), (0.34_f32, 0.8_f32), (0.34_f32, 0.2_f32)]),
        UiIcon::Pause => {
            let bar_width = width * 0.2_f32;
            painter.rect_filled(egui::Rect::from_min_max(point(0.25_f32, 0.2_f32), point(0.25_f32 + bar_width / width, 0.8_f32)), egui::CornerRadius::same(1), color);
            painter.rect_filled(egui::Rect::from_min_max(point(0.55_f32, 0.2_f32), point(0.55_f32 + bar_width / width, 0.8_f32)), egui::CornerRadius::same(1), color);
        }
        UiIcon::Send => line_path(&[(0.12_f32, 0.48_f32), (0.88_f32, 0.12_f32), (0.62_f32, 0.88_f32), (0.48_f32, 0.57_f32), (0.12_f32, 0.48_f32), (0.48_f32, 0.57_f32), (0.88_f32, 0.12_f32)]),
        UiIcon::ChevronLeft => line_path(&[(0.64_f32, 0.18_f32), (0.32_f32, 0.5_f32), (0.64_f32, 0.82_f32)]),
        UiIcon::ChevronRight => line_path(&[(0.36_f32, 0.18_f32), (0.68_f32, 0.5_f32), (0.36_f32, 0.82_f32)]),
    }
}

fn card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::default().fill(PANEL).stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(egui::CornerRadius::same(10)).inner_margin(10.0_f32).show(ui, add_contents);
}

fn card_sized(ui: &mut egui::Ui, _weight: usize, add_contents: impl FnOnce(&mut egui::Ui)) {
    let width = (bounded_text_width(ui, 440.0_f32) - 10.0_f32).max(2.0_f32) / 2.0_f32;
    egui::Frame::default().fill(PANEL).stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(egui::CornerRadius::same(10)).inner_margin(10.0_f32).show(ui, |ui| {
            ui.set_min_width(width);
            add_contents(ui);
        });
}

fn metric(ui: &mut egui::Ui, icon: UiIcon, value: String, label: &str, color: Color32) {
    egui::Frame::default().fill(PANEL).stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(egui::CornerRadius::same(10)).inner_margin(9.0_f32).show(ui, |ui| {
            ui.set_min_width(130.0_f32);
            ui.horizontal(|ui| {
                icon_widget(ui, icon, color, 17.0_f32);
                ui.vertical(|ui| {
                    ui.label(RichText::new(value).color(BONE).strong().size(14.0_f32));
                    ui.label(RichText::new(label).color(MUTED).size(9.0_f32));
                });
            });
        });
}

fn field_label(ui: &mut egui::Ui, value: &str) {
    ui.label(RichText::new(value).color(MUTED).size(9.0_f32));
}

fn primary_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).color(BLACK).strong()).fill(BLUE).stroke(Stroke::new(1.0_f32, BLUE))
}

fn is_ops_manager(agent: &Agent) -> bool {
    let role = agent.role.to_ascii_lowercase();
    let name = agent.name.to_ascii_lowercase();
    agent.id == "ops_manager"
        || ["ops manager", "operations manager"].iter().any(|term| role.contains(term) || name.contains(term))
}

fn stage_label(stage: &str) -> &'static str {
    match stage { "plan" => "Plan", "dev" => "Dev", "qa" => "QA", "red-team" => "Red", "blue-team" => "Blue", "shipped" => "Shipped", _ => "Other" }
}

fn stage_color(stage: &str) -> Color32 {
    match stage { "dev" => BLUE, "qa" => OCHRE, "red-team" => RED, "blue-team" => SAGE, "shipped" => MUTED, _ => MUTED }
}

fn priority_color(priority: &str) -> Color32 {
    match priority { "P0" | "P1" => RED, "P2" => OCHRE, _ => MUTED }
}

fn severity_color(severity: &str) -> Color32 {
    match severity { "critical" | "high" => RED, "medium" => OCHRE, "low" => BLUE, _ => MUTED }
}

fn provider_model(provider: &str) -> &'static str {
    match provider {
        "Gemini" => "gemini-2.0-flash",
        "Groq" => "llama-3.3-70b-versatile",
        "Cloudflare" => "@cf/meta/llama-3.1-8b-instruct",
        "Z.ai" => "glm-4.5-flash",
        "OpenRouter" => "openai/gpt-4o-mini",
        "NVIDIA NIM" => "meta/llama-3.1-8b-instruct",
        "SambaNova" => "Meta-Llama-3.3-70B-Instruct",
        "Freebuff CLI" => "local-model",
        _ => "",
    }
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64
}
