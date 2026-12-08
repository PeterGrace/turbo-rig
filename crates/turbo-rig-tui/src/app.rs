//! Frontend state: focus, modal stack, hit map, scrolling, prompt buffer, and the rendered
//! view of runtime events. It performs no I/O; every user action becomes a [`RuntimeCommand`].

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use ratatui_turbovision::{HitMap, Theme};
use turbo_rig_core::{
    AppError, CallId, ModelSelection, ProviderName, RuntimeCommand, RuntimeEvent, ServerId,
    SessionId, SettingsAction, SettingsError, ToolStatus, TurnId, TurnOutcome,
    approval::{ApprovalAction, ApprovalMode, Decision, ToolProposal},
    auth::AuthEvent,
    config::ConfigSnapshot,
    mcp::McpState,
    providers::ModelInventory,
    sessions::{SessionSummary, VisibleEvent},
};

use crate::{
    clipboard::{self, Clipboard, NoClipboard},
    dialogs::{
        Act, Env,
        approval::{Confirm, ConfirmOutcome, Outcome, Pending, ProposalView},
        mcp::McpDialog,
        models::ModelPicker,
        oauth::{self, OAuthDialog},
        permissions::PermissionsDialog,
        settings::SettingsDialog,
    },
    input::Editor,
    layout::{self, Dock, InspectorLayout, InspectorMode, Layout},
    render::LineKind,
    text::{sanitize, truncate_bytes},
    ui_state::UiStateStore,
};

/// Bounds on what the view retains; older material is evicted.
const MAX_ENTRIES: usize = 2000;
const MAX_ENTRY_BYTES: usize = 64 * 1024;
// Leaves room for the markers appended to a cut-off or interrupted reply.
const MAX_STREAM_BYTES: usize = MAX_ENTRY_BYTES - 64;
const MAX_MODELS: usize = 512;
const MAX_TOTAL_BYTES: usize = 1024 * 1024;
const MAX_TOOLS: usize = 512;
const MAX_TOOL_OUTPUT: usize = 64 * 1024;
const MAX_PREVIEWS: usize = 32;
const MAX_APPROVALS: usize = 64;
const MAX_PROMPT_BYTES: usize = 64 * 1024;
/// Saved sessions offered as menu entries, per action.
const MENU_SESSIONS: usize = 6;
const MAX_SESSIONS: usize = 100;
const WHEEL_LINES: usize = 3;

/// Which area receives keyboard input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    /// The prompt editor.
    Prompt,
    /// The conversation pane.
    Conversation,
    /// The inspector pane.
    Inspector,
}

/// A pane selectable by tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    /// Conversation (tab mode only).
    Conversation,
    /// Proposed and applied changes.
    Changes,
    /// Tool call details.
    Tools,
}

/// What a mouse click on a registered region does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A menu bar heading.
    MenuHeader(usize),
    /// An item of the open popup menu.
    MenuItem(usize),
    /// The prompt window.
    Prompt,
    /// A pane body.
    Pane(Focus),
    /// A tab heading.
    Tab(Tab),
    /// A row of the tool list.
    ToolRow(usize),
    /// A tool call in the conversation; opens it in the inspector.
    ConversationTool(usize),
    /// The border the conversation and inspector share; drag to resize.
    Divider,
    /// Focus slot of the approval dialog (buttons and scope).
    ApprovalSlot(usize),
    /// Button of the dangerous confirmation.
    ConfirmSlot(usize),
    /// An entry of the key hint bar.
    Hint(usize),
    /// A selectable row of a management dialog.
    DialogRow(usize),
    /// A button of a management dialog; acts as pressing the key.
    DialogKey(char),
}

pub(crate) enum EntryKind {
    User,
    Assistant,
    Note,
    Error,
    Tool(CallId),
}

pub(crate) struct Entry {
    pub kind: EntryKind,
    pub text: String,
    pub cache: Option<(usize, Vec<String>)>,
}

pub(crate) struct Streaming {
    pub text: String,
    pub cache: Option<(usize, Vec<String>)>,
}

pub(crate) struct ToolEntry {
    pub call: CallId,
    pub name: String,
    pub status: Option<ToolStatus>,
    pub started: bool,
    pub decision: Option<String>,
    pub output: String,
    pub truncated: bool,
    pub preview: Option<String>,
    /// The change (preview) was shown, or arrived while the inspector was visible.
    pub viewed: bool,
}

pub(crate) enum Modal {
    Help,
    Menu(MenuState),
    Confirm(Confirm),
    OAuth(OAuthDialog),
    Models(ModelPicker),
    Mcp(McpDialog),
    Settings(SettingsDialog),
    Permissions(PermissionsDialog),
}

#[derive(Clone, Copy)]
pub(crate) struct MenuState {
    pub menu: usize,
    pub item: usize,
    /// First drawn entry; the renderer keeps `item` inside the drawn window.
    pub top: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MenuAction {
    Reload,
    NewSession,
    CancelTurn,
    Exit,
    Model(ModelSelection),
    Help,
    BrowseModels,
    ManageServers,
    EditSettings,
    Permissions,
    SignIn(ServerId),
    SignOut(ServerId),
    ResumeSession(SessionId),
    DeleteSession(SessionId),
    ToggleInspector,
    Dock(Dock),
    ResizeSplit,
    ResetSplit,
}

pub(crate) struct MenuEntry {
    pub label: String,
    pub shortcut: &'static str,
    pub enabled: bool,
    pub action: Option<MenuAction>,
}

/// Menu titles with `~` marking the mnemonic.
pub(crate) const MENUS: [&str; 7] = [
    "~Project",
    "~Session",
    "~Model",
    "M~CP",
    "Se~ttings",
    "~Window",
    "~Help",
];
const MENU_KEYS: [char; 7] = ['p', 's', 'm', 'c', 't', 'w', 'h'];
const MODEL_MENU: usize = 2;
const WINDOW_MENU: usize = 5;
/// Cells a Shift+arrow moves the divider in resize mode.
const BIG_STEP: i32 = 5;

/// A mouse drag of the divider: the layout to restore if it is abandoned, and where in the
/// border the pointer grabbed it.
#[derive(Clone, Copy)]
struct Drag {
    original: InspectorLayout,
    grab: i32,
}

enum Top {
    OAuth,
    Confirm,
    Approval,
    Help,
    Menu,
    Manage,
    None,
}

/// The terminal frontend. Drive it with [`TuiApp::update`] for runtime events and
/// [`TuiApp::handle`] for terminal input, and draw it with [`TuiApp::render`].
pub struct TuiApp {
    pub(crate) theme: Theme,
    pub(crate) project_root: PathBuf,
    pub(crate) project_name: String,
    pub(crate) models: Vec<ModelSelection>,
    pub(crate) model: Option<ModelSelection>,
    pub(crate) mode: ApprovalMode,
    pub(crate) dangerous: bool,
    pub(crate) turn_active: bool,
    pub(crate) queued: usize,
    pub(crate) last_turn: u64,
    pub(crate) needs_new_session: bool,
    /// The session being saved, and the saved ones of this project, from runtime events.
    session: Option<SessionId>,
    sessions: Vec<SessionSummary>,
    pub(crate) entries: VecDeque<Entry>,
    entry_bytes: usize,
    pub(crate) streaming: Option<Streaming>,
    pub(crate) tools: Vec<ToolEntry>,
    pub(crate) approvals: VecDeque<Pending>,
    pub(crate) modals: Vec<Modal>,
    /// The runtime's settings as last reported, and the generation to name in a change.
    pub(crate) snapshot: ConfigSnapshot,
    generation: u64,
    /// A configuration change was sent and its result has not arrived.
    saving: bool,
    /// Changes waiting for the previous one to succeed.
    chain: VecDeque<RuntimeCommand>,
    /// The action of the configuration change awaiting its `SettingsResult`.
    inflight: Option<SettingsAction>,
    inventories: BTreeMap<ProviderName, ModelInventory>,
    auto_reasons: BTreeMap<CallId, String>,
    /// Last known state of each MCP server, from runtime events.
    mcp_states: BTreeMap<ServerId, McpState>,
    /// Servers that asked for sign-in or were signed in: they offer sign-out.
    /// Servers configured for OAuth, and whether credentials are stored for each.
    oauth_servers: BTreeMap<ServerId, bool>,
    pub(crate) focus: Focus,
    pub(crate) tab: Tab,
    pub(crate) inspector_tab: Tab,
    pub(crate) editor: Editor,
    pub(crate) conv_scroll: usize,
    pub(crate) conv_total: usize,
    pub(crate) conv_page: usize,
    pub(crate) insp_top: usize,
    pub(crate) insp_page: usize,
    pub(crate) selected_tool: Option<usize>,
    pub(crate) selected_seen: Option<usize>,
    pub(crate) hits: HitMap<Target>,
    pub(crate) size: Rect,
    commands: Vec<RuntimeCommand>,
    clipboard: Box<dyn Clipboard>,
    /// Terminal escapes for the loop to write through the backend, in order.
    terminal_output: Vec<u8>,
    quit: bool,
    pub(crate) activity: crate::activity::Activity,
    /// What the user chose for the inspector; the effective layout is derived from it.
    pub(crate) inspector: InspectorLayout,
    /// The preference last written (or loaded), to write only real changes.
    saved_layout: InspectorLayout,
    ui_store: Option<UiStateStore>,
    /// A fixed message for the status row about the saved layout.
    pub(crate) ui_warning: Option<String>,
    /// Keyboard resize mode, holding the layout to restore on Esc.
    pub(crate) resize: Option<InspectorLayout>,
    drag: Option<Drag>,
    /// The mode at the last `sync_layout`, to tell a change of mode from a steady one.
    last_mode: Option<InspectorMode>,
}

impl TuiApp {
    /// Keep the inspector layout in this store: load it now, save it on each committed change.
    /// Without a store the layout lives only for this run.
    #[must_use]
    pub fn with_ui_state(mut self, store: UiStateStore) -> Self {
        let loaded = store.load();
        self.inspector = loaded.layout;
        self.saved_layout = loaded.layout;
        self.ui_warning = loaded.warning.map(str::to_string);
        self.ui_store = Some(store);
        self
    }

    /// The inspector layout the user chose (what is saved), not what fits right now.
    #[must_use]
    pub fn inspector_layout(&self) -> InspectorLayout {
        self.inspector
    }

    /// True while a drag or keyboard resize holds a split size not yet committed.
    #[doc(hidden)]
    #[must_use]
    pub fn is_adjusting(&self) -> bool {
        self.resize.is_some() || self.drag.is_some()
    }

    /// A cell on the drawn divider, when the layout is split.
    #[doc(hidden)]
    #[must_use]
    pub fn divider_cell(&self) -> Option<(u16, u16)> {
        let d = self.layout(self.size).divider?;
        Some((d.x, d.y + d.height / 2))
    }

    /// How the inspector is arranged at the current terminal size.
    #[must_use]
    pub fn inspector_mode(&self) -> InspectorMode {
        self.layout(self.size).mode
    }

    /// Use this system clipboard for copy actions (the default has none).
    #[must_use]
    pub fn with_clipboard(mut self, clipboard: Box<dyn Clipboard>) -> Self {
        self.clipboard = clipboard;
        self
    }

    /// Escape sequences the interface wants written to the terminal, such as OSC 52. The loop
    /// writes them through the backend; nothing here writes to a terminal.
    pub fn take_terminal_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.terminal_output)
    }

    /// A frontend for the loaded settings. Starts with a 80x24 assumption until the first
    /// resize or render.
    #[must_use]
    pub fn new(snapshot: ConfigSnapshot) -> Self {
        let settings = &snapshot.settings;
        let project_root = PathBuf::from(&snapshot.project_id.0);
        let project_name = project_root.file_name().map_or_else(
            || snapshot.project_id.0.clone(),
            |n| n.to_string_lossy().into_owned(),
        );
        let models = settings
            .providers
            .iter()
            .flat_map(|(name, provider)| {
                provider.models.iter().map(|m| ModelSelection {
                    provider: name.clone(),
                    model: m.clone(),
                })
            })
            .collect();
        let size = Rect::new(0, 0, 80, 24);
        let mut app = Self {
            theme: Theme::default(),
            project_name: sanitize(&project_name),
            project_root,
            models,
            model: settings.selected_model.clone(),
            mode: settings.approval_mode,
            dangerous: settings.permissions.dangerous
                || settings.approval_mode == ApprovalMode::Dangerous,
            turn_active: false,
            queued: 0,
            last_turn: 0,
            needs_new_session: false,
            session: None,
            sessions: Vec::new(),
            entries: VecDeque::new(),
            entry_bytes: 0,
            streaming: None,
            tools: Vec::new(),
            approvals: VecDeque::new(),
            modals: Vec::new(),
            generation: snapshot.generation,
            snapshot: snapshot.clone(),
            saving: false,
            chain: VecDeque::new(),
            inflight: None,
            inventories: BTreeMap::new(),
            auto_reasons: BTreeMap::new(),
            mcp_states: BTreeMap::new(),
            oauth_servers: BTreeMap::new(),
            focus: Focus::Prompt,
            tab: Tab::Conversation,
            inspector_tab: Tab::Tools,
            editor: Editor::new(MAX_PROMPT_BYTES),
            conv_scroll: 0,
            conv_total: 0,
            conv_page: 10,
            insp_top: 0,
            insp_page: 10,
            selected_tool: None,
            selected_seen: None,
            hits: HitMap::new(size),
            size,
            commands: Vec::new(),
            clipboard: Box::new(NoClipboard),
            terminal_output: Vec::new(),
            quit: false,
            activity: crate::activity::Activity::default(),
            inspector: InspectorLayout::default(),
            saved_layout: InspectorLayout::default(),
            ui_store: None,
            ui_warning: None,
            resize: None,
            drag: None,
            last_mode: None,
        };
        app.note("turbo-rig ready. Type a request and press Enter; F1 shows the keys.");
        if snapshot.unapplied_project.is_some() {
            app.note(
                "Project settings are untrusted and were not applied; review them before relying on them.",
            );
        }
        if app.model.is_none() {
            app.note("No model is selected; choose one from the Model menu (F2).");
        }
        app
    }

    /// The settings last reported by the runtime.
    #[must_use]
    pub fn snapshot(&self) -> &ConfigSnapshot {
        &self.snapshot
    }

    /// The model the next turn uses.
    #[must_use]
    pub fn selected_model(&self) -> Option<&ModelSelection> {
        self.model.as_ref()
    }

    /// True once the user chose to exit.
    #[must_use]
    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// Drain commands queued outside a [`TuiApp::handle`] call.
    pub fn take_commands(&mut self) -> Vec<RuntimeCommand> {
        std::mem::take(&mut self.commands)
    }

    /// The current prompt text.
    #[must_use]
    pub fn prompt(&self) -> &str {
        self.editor.text()
    }

    /// True while a turn runs or a submission is waiting to start.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.turn_active || self.queued > 0
    }

    /// Text for the approval-mode indicator: `Ask`, `Auto`, or `ALL`.
    #[must_use]
    pub fn mode_label(&self) -> &'static str {
        if self.dangerous || self.mode == ApprovalMode::Dangerous {
            "ALL"
        } else if self.mode == ApprovalMode::Auto {
            "Auto"
        } else {
            "Ask"
        }
    }

    // ---- conversation ---------------------------------------------------------------

    fn push(&mut self, kind: EntryKind, text: &str) {
        let mut clean = sanitize(truncate_bytes(text, MAX_ENTRY_BYTES));
        if text.len() > MAX_ENTRY_BYTES {
            clean.push_str(" [truncated]");
        }
        self.entry_bytes += clean.len();
        self.entries.push_back(Entry {
            kind,
            text: clean,
            cache: None,
        });
        while self.entries.len() > MAX_ENTRIES || self.entry_bytes > MAX_TOTAL_BYTES {
            let Some(old) = self.entries.pop_front() else {
                break;
            };
            self.entry_bytes = self.entry_bytes.saturating_sub(old.text.len());
        }
    }

    fn note(&mut self, text: &str) {
        self.push(EntryKind::Note, text);
    }

    pub(crate) fn tool_index(&self, call: &CallId) -> Option<usize> {
        self.tools.iter().rposition(|t| &t.call == call)
    }

    fn tool_mut(&mut self, call: &CallId) -> Option<&mut ToolEntry> {
        let index = self.tool_index(call)?;
        self.tools.get_mut(index)
    }

    // ---- runtime events -------------------------------------------------------------

    /// Apply one runtime event. Never blocks; cheap enough to run for every delta.
    ///
    /// # Errors
    /// Currently infallible; the signature leaves room for events that cannot be applied.
    #[allow(clippy::too_many_lines, clippy::unnecessary_wraps)]
    pub fn update(&mut self, event: RuntimeEvent) -> Result<(), AppError> {
        let result = self.apply_event(event);
        self.sync_activity();
        result
    }

    #[allow(clippy::too_many_lines, clippy::unnecessary_wraps)]
    fn apply_event(&mut self, event: RuntimeEvent) -> Result<(), AppError> {
        match event {
            RuntimeEvent::ApprovalRequested(call) => self.request_approval(call),
            RuntimeEvent::ApprovalAttemptRejected { id, record } => {
                let line = format!(
                    "Approval attempt for {} rejected: {}",
                    id.0,
                    record.reason()
                );
                self.note(&line);
            }
            RuntimeEvent::ApprovalDecision { id, record } => {
                if record.decision == Decision::Ask {
                    // Only Auto's own verdicts carry provenance; the reason is its text.
                    if record.provenance().is_some() {
                        self.auto_reason(&id, record.reason());
                    }
                } else {
                    let line = format!("{}: {:?} ({})", id.0, record.decision, record.reason());
                    if let Some(tool) = self.tool_mut(&id) {
                        tool.decision = Some(sanitize(&line));
                    }
                    self.note(&format!("Approval {line}"));
                    self.approvals.retain(|p| p.call != id);
                    self.reconcile();
                }
            }
            RuntimeEvent::ApprovalMode { mode, dangerous } => {
                self.mode = mode;
                self.dangerous = dangerous || mode == ApprovalMode::Dangerous;
            }
            RuntimeEvent::Error(message) => {
                self.push(EntryKind::Error, &message);
                for pending in &mut self.approvals {
                    pending.submitted = false;
                }
                if !self.turn_active {
                    self.queued = 0;
                }
            }
            RuntimeEvent::TurnStarted(TurnId(n)) => {
                self.turn_active = true;
                self.last_turn = n;
                self.queued = self.queued.saturating_sub(1);
            }
            RuntimeEvent::TextDelta { text, .. } => {
                let stream = self.streaming.get_or_insert(Streaming {
                    text: String::new(),
                    cache: None,
                });
                if stream.text.len() < MAX_STREAM_BYTES {
                    let room = MAX_STREAM_BYTES - stream.text.len();
                    stream.text.push_str(&sanitize(truncate_bytes(&text, room)));
                    stream.cache = None;
                }
            }
            RuntimeEvent::AssistantMessage { text, .. } => {
                self.streaming = None;
                self.push(EntryKind::Assistant, &text);
            }
            RuntimeEvent::ToolProposed { call, tool, .. } => {
                if self.tools.len() >= MAX_TOOLS {
                    self.tools.remove(0);
                    self.selected_tool = self.selected_tool.and_then(|i| i.checked_sub(1));
                }
                // Retained previews are bounded to the most recent calls.
                if let Some(old) = self.tools.len().checked_sub(MAX_PREVIEWS) {
                    self.tools[old].preview = None;
                }
                self.tools.push(ToolEntry {
                    call: call.clone(),
                    name: sanitize(&tool),
                    status: None,
                    started: false,
                    decision: None,
                    output: String::new(),
                    truncated: false,
                    preview: None,
                    viewed: false,
                });
                if self.selected_tool.is_none() {
                    self.selected_tool = Some(self.tools.len() - 1);
                }
                self.push(EntryKind::Tool(call), "");
            }
            RuntimeEvent::ToolStarted(call) => {
                if let Some(tool) = self.tool_mut(&call) {
                    tool.started = true;
                }
            }
            RuntimeEvent::ToolOutput { call, text, .. } => {
                if let Some(tool) = self.tool_mut(&call) {
                    if tool.output.len() >= MAX_TOOL_OUTPUT {
                        tool.truncated = true;
                    } else {
                        let room = MAX_TOOL_OUTPUT - tool.output.len();
                        tool.output.push_str(&sanitize(truncate_bytes(&text, room)));
                    }
                }
            }
            RuntimeEvent::ToolFinished {
                call,
                status,
                content,
                ..
            } => {
                if let Some(tool) = self.tool_mut(&call) {
                    tool.status = Some(status);
                    tool.output = sanitize(truncate_bytes(&content, MAX_TOOL_OUTPUT));
                    tool.truncated = content.len() > MAX_TOOL_OUTPUT;
                }
            }
            RuntimeEvent::TurnFinished { turn, outcome } => {
                self.turn_active = false;
                if let Some(partial) = self.streaming.take()
                    && !partial.text.is_empty()
                {
                    self.push(
                        EntryKind::Assistant,
                        &format!("{} [interrupted]", partial.text),
                    );
                }
                self.approvals.clear();
                self.auto_reasons.clear();
                self.reconcile();
                let label = match outcome {
                    TurnOutcome::Completed => "completed",
                    TurnOutcome::Cancelled => "cancelled",
                    TurnOutcome::Failed => "failed",
                    TurnOutcome::ToolBudgetExceeded => "stopped: tool call budget exceeded",
                    TurnOutcome::ContextExhausted => "stopped: session window full",
                    TurnOutcome::UnsupportedContent => "stopped: unsupported model content",
                };
                self.note(&format!("-- turn {} {label} --", turn.0));
            }
            RuntimeEvent::ModelSelected(selection) => {
                self.note(&format!(
                    "Model: {}/{}",
                    selection.provider.0, selection.model
                ));
                self.model = Some(selection);
            }
            RuntimeEvent::QueueDropped(n) => {
                self.queued = self.queued.saturating_sub(n);
                self.note(&format!("{n} queued message(s) dropped"));
            }
            RuntimeEvent::ModelsChanged { models, selected } => {
                // Bounded: the list comes from settings files.
                self.models = models.into_iter().take(MAX_MODELS).collect();
                self.model = selected;
            }
            RuntimeEvent::ModelInventory(inventory) => {
                if self.inventories.len() < MAX_MODELS
                    || self.inventories.contains_key(&inventory.provider)
                {
                    self.inventories
                        .insert(inventory.provider.clone(), inventory);
                }
            }
            RuntimeEvent::SettingsResult { action, outcome } => {
                self.settings_result(action, outcome);
            }
            RuntimeEvent::ConfigReloaded { generation } => {
                self.generation = generation;
                self.note(&format!("Settings reloaded (generation {generation})"));
            }
            RuntimeEvent::NewSessionRequired => {
                self.needs_new_session = true;
                self.note("This conversation cannot continue; choose Session > New session.");
            }
            RuntimeEvent::McpStatus { server, status } => {
                if status.state == McpState::AuthenticationRequired {
                    self.set_oauth(&server, false);
                }
                if self.mcp_states.len() < MAX_MODELS || self.mcp_states.contains_key(&server) {
                    self.mcp_states.insert(server, status.state);
                }
            }
            RuntimeEvent::SessionReset => {
                self.clear_view();
                self.note("New session started.");
            }
            RuntimeEvent::SessionActive(id) => {
                self.note(&format!(
                    "Session {} is saved after each turn.",
                    sanitize(&id.0)
                ));
                self.session = Some(id);
            }
            RuntimeEvent::SessionsListed(list) => {
                self.sessions = list.into_iter().take(MAX_SESSIONS).collect();
            }
            RuntimeEvent::SessionResumed {
                session,
                model,
                events,
                total_events,
                uncertain_calls,
                interrupted_turn,
            } => {
                self.clear_view();
                self.model = model;
                if total_events > events.len() {
                    self.note(&format!(
                        "Showing the last {} of {total_events} transcript items.",
                        events.len()
                    ));
                }
                for event in events {
                    self.replay(event);
                }
                self.note(&format!("Resumed session {}.", sanitize(&session.0)));
                if uncertain_calls > 0 {
                    self.push(
                        EntryKind::Error,
                        &format!(
                            "{uncertain_calls} tool call(s) were interrupted. They are marked uncertain and were not run again; check the current state before repeating them."
                        ),
                    );
                }
                if interrupted_turn {
                    self.note(
                        "The last turn was cut off before it replied; nothing was run again.",
                    );
                }
                self.session = Some(session);
            }
            RuntimeEvent::SessionResumeFailed { session, reason } => {
                self.push(
                    EntryKind::Error,
                    &format!(
                        "Could not resume session {}: {}. The current session is unchanged; Session > New session starts a clean one.",
                        sanitize(&session.0),
                        reason.text()
                    ),
                );
            }
            RuntimeEvent::SessionDeleted(id) => {
                self.sessions.retain(|s| s.session != id);
                self.note(&format!("Deleted session {}.", sanitize(&id.0)));
            }
            _ => {}
        }
        Ok(())
    }

    /// Remember why Auto asked, for the call's approval dialog. Bounded and sanitized: it is
    /// model output.
    fn auto_reason(&mut self, call: &CallId, reason: &str) {
        let clean: String = sanitize(truncate_bytes(reason, 400))
            .chars()
            .map(|c| if c == '\n' { ' ' } else { c })
            .take(160)
            .collect();
        if let Some(p) = self.approvals.iter_mut().find(|p| &p.call == call) {
            p.auto_reason = Some(clean);
        } else {
            if self.auto_reasons.len() >= MAX_APPROVALS {
                self.auto_reasons.pop_first();
            }
            self.auto_reasons.insert(call.clone(), clean);
        }
    }

    /// Forget the visible conversation, as for a new or resumed session.
    fn clear_view(&mut self) {
        self.entries.clear();
        self.entry_bytes = 0;
        self.streaming = None;
        self.tools.clear();
        self.selected_tool = None;
        self.approvals.clear();
        self.reconcile();
        self.needs_new_session = false;
        self.turn_active = false;
        self.queued = 0;
        self.conv_scroll = 0;
    }

    /// Show one saved transcript item. Tool entries are display only: no approval or output
    /// stream is attached to them.
    fn replay(&mut self, event: VisibleEvent) {
        match event {
            VisibleEvent::User { text } => self.push(EntryKind::User, &text),
            VisibleEvent::Assistant { text } => self.push(EntryKind::Assistant, &text),
            VisibleEvent::Tool {
                call,
                name,
                status,
                content,
            } => {
                if self.tools.len() >= MAX_TOOLS {
                    self.tools.remove(0);
                    self.selected_tool = self.selected_tool.and_then(|i| i.checked_sub(1));
                }
                self.tools.push(ToolEntry {
                    call: call.clone(),
                    name: sanitize(&name),
                    status: Some(status),
                    started: true,
                    decision: None,
                    output: sanitize(truncate_bytes(&content, MAX_TOOL_OUTPUT)),
                    truncated: content.len() > MAX_TOOL_OUTPUT,
                    preview: None,
                    viewed: false,
                });
                self.push(EntryKind::Tool(call), "");
            }
        }
    }

    fn request_approval(&mut self, call: CallId) {
        if self.approvals.iter().any(|p| p.call == call) {
            return;
        }
        if self.approvals.len() >= MAX_APPROVALS {
            self.note("Too many pending approvals; denying the newest.");
            self.commands.push(RuntimeCommand::ResolveApproval {
                call,
                action: ApprovalAction::Deny,
                confirmation: false,
            });
            return;
        }
        // A resize in progress must not be left holding the keyboard under a dialog.
        self.cancel_adjust();
        // A menu or help window must not sit under (or be mistaken for) the dialog.
        self.modals
            .retain(|m| matches!(m, Modal::Confirm(_) | Modal::OAuth(_)));
        // Configuration changes in flight finish on their own; the dialog is gone.
        self.chain.clear();
        let reason = self.auto_reasons.remove(&call);
        let mut pending = Pending::new(call, self.snapshot.project_trusted);
        pending.auto_reason = reason;
        self.approvals.push_back(pending);
    }

    /// Supply the exact proposal for an approval, fetched through the runtime inspector.
    /// `None` means the call is no longer pending, which dismisses its dialog.
    pub fn set_proposal(&mut self, call: &CallId, proposal: Option<&ToolProposal>) {
        let Some(proposal) = proposal else {
            self.approvals.retain(|p| &p.call != call);
            self.reconcile();
            return;
        };
        let view = ProposalView::new(proposal, &self.project_root);
        let seen = self.inspector.visible;
        if let Some(preview) = view.preview.clone()
            && let Some(tool) = self.tool_mut(call)
        {
            tool.preview = Some(preview);
            tool.viewed = seen;
        }
        if let Some(pending) = self.approvals.iter_mut().find(|p| &p.call == call) {
            pending.view = Some(view);
        }
    }

    /// The proposal could not be fetched: fail closed by denying the call.
    pub fn proposal_unavailable(&mut self, call: &CallId) {
        if self.approvals.iter().any(|p| &p.call == call) {
            self.approvals.retain(|p| &p.call != call);
            self.commands.push(RuntimeCommand::ResolveApproval {
                call: call.clone(),
                action: ApprovalAction::Deny,
                confirmation: false,
            });
            self.push(
                EntryKind::Error,
                "Could not load a tool call's details; it was denied.",
            );
            self.reconcile();
        }
    }

    /// Drop a confirmation whose call is no longer the front pending approval.
    fn reconcile(&mut self) {
        let front = self
            .approvals
            .front()
            .filter(|p| !p.submitted)
            .map(|p| p.call.clone());
        self.modals.retain(|m| match m {
            Modal::Confirm(c) => front.as_ref() == Some(&c.call),
            _ => true,
        });
    }

    // ---- input ----------------------------------------------------------------------

    /// Handle one terminal event, returning the runtime commands it caused.
    pub fn handle(&mut self, event: Event) -> Vec<RuntimeCommand> {
        match event {
            Event::Key(key) => self.key(key),
            Event::Paste(text) => self.paste(&text),
            Event::Mouse(mouse) => self.mouse(mouse),
            Event::Resize(w, h) => self.resize(w, h),
            _ => {}
        }
        std::mem::take(&mut self.commands)
    }

    /// True while the terminal is below the minimum size: every dialog is hidden then, so none
    /// may accept input. Only exit and cancel stay available.
    fn hidden(&self) -> bool {
        self.size.width < layout::MIN_WIDTH || self.size.height < layout::MIN_HEIGHT
    }

    fn resize(&mut self, w: u16, h: u16) {
        self.size = Rect::new(0, 0, w, h);
        self.sync_layout();
        // Stale regions must not receive clicks before the next render rebuilds them.
        self.hits.clear(self.size);
    }

    fn top(&self) -> Top {
        if matches!(self.modals.last(), Some(Modal::OAuth(_))) {
            Top::OAuth
        } else if matches!(self.modals.last(), Some(Modal::Confirm(_))) {
            Top::Confirm
        } else if !self.approvals.is_empty() {
            Top::Approval
        } else {
            match self.modals.last() {
                Some(Modal::Help) => Top::Help,
                Some(Modal::Menu(_)) => Top::Menu,
                Some(
                    Modal::Models(_) | Modal::Mcp(_) | Modal::Settings(_) | Modal::Permissions(_),
                ) => Top::Manage,
                _ => Top::None,
            }
        }
    }

    fn exit(&mut self) {
        self.quit = true;
        self.commands.push(RuntimeCommand::Shutdown);
    }

    fn cancel_turn(&mut self) {
        self.queued = 0;
        self.commands.push(RuntimeCommand::Cancel);
    }

    fn key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'q'))
        {
            self.exit();
            return;
        }
        if self.hidden() {
            if key.code == KeyCode::Esc && key.kind == KeyEventKind::Press {
                self.cancel_turn();
            }
            return;
        }
        self.sync_layout();
        if self.resize.is_some() {
            self.resize_key(key);
            return;
        }
        match self.top() {
            Top::OAuth => self.oauth_key(key),
            Top::Confirm => self.confirm_key(key),
            Top::Approval => self.approval_key(key),
            Top::Help => {
                if key.kind == KeyEventKind::Press
                    && matches!(
                        key.code,
                        KeyCode::Esc | KeyCode::Enter | KeyCode::F(1) | KeyCode::Char('q')
                    )
                {
                    self.modals.pop();
                }
            }
            Top::Menu => self.menu_key(key),
            Top::Manage => self.manage_key(key),
            Top::None => self.main_key(key),
        }
    }

    fn oauth_key(&mut self, key: KeyEvent) {
        let Some(Modal::OAuth(dialog)) = self.modals.last_mut() else {
            return;
        };
        let (server, flow) = (dialog.server.clone(), dialog.flow.clone());
        match dialog.key(key) {
            oauth::Outcome::None => {}
            oauth::Outcome::Submit(callback) => {
                self.commands.push(RuntimeCommand::CompleteSignIn {
                    server,
                    flow,
                    callback,
                });
            }
            oauth::Outcome::Cancel => {
                self.modals.pop();
                self.commands.push(RuntimeCommand::CancelSignIn(flow));
            }
            oauth::Outcome::Copy(address) => {
                let native = self.clipboard.set_text(&address).is_ok();
                let osc = clipboard::osc52(&address);
                let sent = osc.is_some();
                self.terminal_output.extend(osc.unwrap_or_default());
                if let Some(Modal::OAuth(dialog)) = self.modals.last_mut() {
                    dialog.copied(native, sent);
                }
            }
        }
    }

    fn set_oauth(&mut self, server: &ServerId, signed_in: bool) {
        if self.oauth_servers.len() < MAX_MODELS || self.oauth_servers.contains_key(server) {
            self.oauth_servers.insert(server.clone(), signed_in);
        }
    }

    /// Apply an auth-only event. These never pass through [`TuiApp::update`] or the entries.
    pub fn auth_event(&mut self, event: AuthEvent) {
        match event {
            AuthEvent::SignInReady { server, pending } => {
                self.cancel_adjust();
                self.set_oauth(&server, false);
                self.modals.retain(|m| !matches!(m, Modal::OAuth(_)));
                self.modals
                    .push(Modal::OAuth(OAuthDialog::new(server, pending)));
            }
            AuthEvent::SignedIn(server) => {
                self.modals.retain(|m| !matches!(m, Modal::OAuth(d) if d.server == server));
                self.set_oauth(&server, true);
                self.note(&format!("Signed in to {}.", sanitize(&server.0)));
            }
            AuthEvent::SignedOut(server) => {
                self.set_oauth(&server, false);
                self.note(&format!("Signed out of {}.", sanitize(&server.0)));
            }
            AuthEvent::Failed { server, error } => {
                let message = error.message();
                let mut shown = false;
                for modal in &mut self.modals {
                    if let Modal::OAuth(d) = modal
                        && d.server == server
                    {
                        d.failed(message);
                        shown = true;
                    }
                }
                if !shown {
                    self.push(
                        EntryKind::Error,
                        &format!("Sign-in for {}: {message}", sanitize(&server.0)),
                    );
                }
            }
            AuthEvent::Capability { server, signed_in } => self.set_oauth(&server, signed_in),
            AuthEvent::SessionOnly => self.note(
                "The OS credential store is unavailable: sign-ins are kept in memory only and are lost when turbo-rig exits.",
            ),
            _ => {}
        }
    }

    fn approval_key(&mut self, key: KeyEvent) {
        let Some(pending) = self.approvals.front_mut() else {
            return;
        };
        let outcome = pending.key(key, self.size);
        self.apply_outcome(outcome);
    }

    fn apply_outcome(&mut self, outcome: Outcome) {
        let Some(pending) = self.approvals.front_mut() else {
            return;
        };
        let call = pending.call.clone();
        match outcome {
            Outcome::None => {}
            Outcome::CancelTurn => self.cancel_turn(),
            Outcome::Resolve(action) => {
                pending.submitted = true;
                self.commands.push(RuntimeCommand::ResolveApproval {
                    call,
                    action,
                    confirmation: false,
                });
                self.reconcile();
            }
            Outcome::ConfirmEverything => {
                let scope = pending.scope;
                self.modals.push(Modal::Confirm(Confirm::new(call, scope)));
            }
        }
    }

    fn confirm_key(&mut self, key: KeyEvent) {
        let Some(Modal::Confirm(confirm)) = self.modals.last_mut() else {
            return;
        };
        let outcome = confirm.key(key, self.size);
        self.apply_confirm(outcome);
    }

    fn apply_confirm(&mut self, outcome: ConfirmOutcome) {
        match outcome {
            ConfirmOutcome::None => {}
            ConfirmOutcome::Cancel => {
                self.modals.pop();
            }
            ConfirmOutcome::Confirm => {
                if let Some(Modal::Confirm(confirm)) = self.modals.pop()
                    && let Some(pending) = self
                        .approvals
                        .iter_mut()
                        .find(|p| p.call == confirm.call && !p.submitted)
                {
                    pending.submitted = true;
                    self.commands.push(RuntimeCommand::ResolveApproval {
                        call: confirm.call,
                        action: ApprovalAction::AllowEverything(confirm.scope),
                        confirmation: true,
                    });
                }
            }
        }
    }

    // ---- menus ----------------------------------------------------------------------

    pub(crate) fn menu_entries(&self, menu: usize) -> Vec<MenuEntry> {
        let entry = |label: &str, shortcut: &'static str, enabled: bool, action| MenuEntry {
            label: label.to_string(),
            shortcut,
            enabled,
            action: Some(action),
        };
        let disabled = |label: &str| MenuEntry {
            label: label.to_string(),
            shortcut: "",
            enabled: false,
            action: None,
        };
        match menu {
            0 => vec![entry("~Reload settings", "", true, MenuAction::Reload)],
            1 => vec![
                entry("~New session", "", !self.busy(), MenuAction::NewSession),
                entry("~Cancel turn", "Esc", self.busy(), MenuAction::CancelTurn),
            ]
            .into_iter()
            .chain(self.session_entries())
            .chain([
                MenuEntry {
                    label: String::new(),
                    shortcut: "",
                    enabled: false,
                    action: None,
                },
                entry("E~xit", "^Q", true, MenuAction::Exit),
            ])
            .collect(),
            MODEL_MENU => {
                let mut items = Vec::new();
                if self.models.is_empty() {
                    items.push(disabled("No models configured"));
                } else {
                    items.extend(self.models.iter().map(|m| {
                        MenuEntry {
                            // `~` is mnemonic markup in the widget; models are external text.
                            label: sanitize(&format!("{}/{}", m.provider.0, m.model))
                                .replace('~', "\u{223C}"),
                            shortcut: if self.model.as_ref() == Some(m) {
                                "*"
                            } else {
                                ""
                            },
                            enabled: true,
                            action: Some(MenuAction::Model(m.clone())),
                        }
                    }));
                }
                // F2 again opens it too.
                items.push(entry(
                    "~Browse models...",
                    "F2",
                    true,
                    MenuAction::BrowseModels,
                ));
                items
            }
            3 => {
                let mut items = Vec::new();
                let servers: BTreeSet<&ServerId> = self
                    .mcp_states
                    .keys()
                    .chain(self.oauth_servers.keys())
                    .collect();
                for server in servers {
                    let Some(&signed_in) = self.oauth_servers.get(server) else {
                        continue;
                    };
                    let name = sanitize(&server.0).replace('~', "\u{223C}");
                    let rejected =
                        self.mcp_states.get(server) == Some(&McpState::AuthenticationRequired);
                    if !signed_in || rejected {
                        items.push(entry(
                            &format!("Sign ~in: {name}"),
                            "",
                            true,
                            MenuAction::SignIn(server.clone()),
                        ));
                    }
                    if signed_in {
                        items.push(entry(
                            &format!("Sign ~out: {name}"),
                            "",
                            true,
                            MenuAction::SignOut(server.clone()),
                        ));
                    }
                }
                items.push(entry(
                    "~Manage servers...",
                    "F3",
                    true,
                    MenuAction::ManageServers,
                ));
                items
            }
            4 => vec![
                entry("~Edit settings...", "", true, MenuAction::EditSettings),
                entry("~Permissions...", "F4", true, MenuAction::Permissions),
            ],
            WINDOW_MENU => {
                let mode = self.layout(self.size).mode;
                let (visible, dock) = (self.inspector.visible, self.inspector.dock);
                let radio = |on: bool| if on { '\u{2022}' } else { '\u{25cb}' };
                vec![
                    entry(
                        &format!(
                            "{} ~Changes / Tool details",
                            if visible { '\u{221a}' } else { ' ' }
                        ),
                        "F6",
                        true,
                        MenuAction::ToggleInspector,
                    ),
                    entry(
                        &format!("{} Dock ~right", radio(dock == Dock::Right)),
                        "",
                        true,
                        MenuAction::Dock(Dock::Right),
                    ),
                    entry(
                        &format!("{} Dock ~bottom", radio(dock == Dock::Bottom)),
                        "",
                        true,
                        MenuAction::Dock(Dock::Bottom),
                    ),
                    entry(
                        "  Re~size split...",
                        "Ctrl+F5",
                        mode.is_split(),
                        MenuAction::ResizeSplit,
                    ),
                    entry("  R~eset split size", "", true, MenuAction::ResetSplit),
                ]
            }
            _ => vec![entry("~Keys", "F1", true, MenuAction::Help)],
        }
    }

    /// Resume and delete entries for the saved sessions other than the active one. Titles are
    /// the user's own first message; they are sanitised like any external text.
    fn session_entries(&self) -> Vec<MenuEntry> {
        let others: Vec<&SessionSummary> = self
            .sessions
            .iter()
            .filter(|s| self.session.as_ref() != Some(&s.session))
            .take(MENU_SESSIONS)
            .collect();
        let label = |s: &SessionSummary| {
            let title = if s.title.is_empty() {
                s.session.0.chars().take(8).collect()
            } else {
                s.title.chars().take(36).collect::<String>()
            };
            sanitize(&title).replace('~', "\u{223C}")
        };
        let separator = || MenuEntry {
            label: String::new(),
            shortcut: "",
            enabled: false,
            action: None,
        };
        if others.is_empty() {
            return vec![
                separator(),
                MenuEntry {
                    label: "No other saved sessions".to_string(),
                    shortcut: "",
                    enabled: false,
                    action: None,
                },
            ];
        }
        let mut items = vec![separator()];
        items.extend(others.iter().map(|s| MenuEntry {
            label: format!("Resume: {}", label(s)),
            shortcut: "",
            enabled: !self.busy(),
            action: Some(MenuAction::ResumeSession(s.session.clone())),
        }));
        items.extend(others.iter().map(|s| MenuEntry {
            label: format!("Delete: {}", label(s)),
            shortcut: "",
            enabled: true,
            action: Some(MenuAction::DeleteSession(s.session.clone())),
        }));
        items
    }

    fn open_menu(&mut self, menu: usize) {
        let entries = self.menu_entries(menu);
        let item = entries.iter().position(|e| e.enabled).unwrap_or(0);
        self.modals.retain(|m| !matches!(m, Modal::Menu(_)));
        self.modals
            .push(Modal::Menu(MenuState { menu, item, top: 0 }));
    }

    fn close_menu(&mut self) {
        self.modals.retain(|m| !matches!(m, Modal::Menu(_)));
    }

    fn menu_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        let state = match self.modals.last() {
            Some(Modal::Menu(state)) => *state,
            _ => return,
        };
        let entries = self.menu_entries(state.menu);
        let step = |from: usize, forward: bool| -> usize {
            let n = entries.len();
            let mut i = from;
            for _ in 0..n {
                i = if forward {
                    (i + 1) % n
                } else {
                    (i + n - 1) % n
                };
                if entries[i].enabled {
                    return i;
                }
            }
            from
        };
        let set = |app: &mut Self, menu: usize, item: usize| {
            app.close_menu();
            app.modals.push(Modal::Menu(MenuState {
                menu,
                item,
                top: state.top,
            }));
        };
        match key.code {
            KeyCode::Esc | KeyCode::F(10) => self.close_menu(),
            KeyCode::F(2) if state.menu == MODEL_MENU => self.open_models(),
            KeyCode::Down => set(self, state.menu, step(state.item, true)),
            KeyCode::Up => set(self, state.menu, step(state.item, false)),
            KeyCode::Left => self.open_menu((state.menu + MENUS.len() - 1) % MENUS.len()),
            KeyCode::Right => self.open_menu((state.menu + 1) % MENUS.len()),
            KeyCode::Enter => self.activate_menu_item(state.menu, state.item),
            KeyCode::Char(c) => {
                let c = c.to_ascii_lowercase();
                if key.modifiers.contains(KeyModifiers::ALT)
                    && let Some(menu) = MENU_KEYS.iter().position(|k| *k == c)
                {
                    self.open_menu(menu);
                    return;
                }
                let hit = entries.iter().position(|e| {
                    e.enabled
                        && e.label
                            .split_once('~')
                            .and_then(|(_, rest)| rest.chars().next())
                            .is_some_and(|m| m.to_ascii_lowercase() == c)
                });
                if let Some(item) = hit {
                    self.activate_menu_item(state.menu, item);
                }
            }
            _ => {}
        }
    }

    fn activate_menu_item(&mut self, menu: usize, item: usize) {
        let Some(entry) = self.menu_entries(menu).into_iter().nth(item) else {
            return;
        };
        if !entry.enabled {
            return;
        }
        self.close_menu();
        match entry.action {
            Some(MenuAction::Reload) => self.commands.push(RuntimeCommand::ReloadConfig),
            Some(MenuAction::NewSession) => self.commands.push(RuntimeCommand::NewSession),
            Some(MenuAction::CancelTurn) => self.cancel_turn(),
            Some(MenuAction::Exit) => self.exit(),
            Some(MenuAction::Model(selection)) => {
                self.commands.push(RuntimeCommand::SelectModel(selection));
            }
            Some(MenuAction::Help) => self.modals.push(Modal::Help),
            Some(MenuAction::BrowseModels) => self.open_models(),
            Some(MenuAction::ManageServers) => self.open_mcp(),
            Some(MenuAction::EditSettings) => self.open_settings(),
            Some(MenuAction::Permissions) => self.open_permissions(),
            Some(MenuAction::SignIn(server)) => {
                self.commands.push(RuntimeCommand::BeginSignIn(server));
            }
            Some(MenuAction::SignOut(server)) => {
                self.commands.push(RuntimeCommand::SignOut(server));
            }
            Some(MenuAction::ResumeSession(session)) => {
                self.commands.push(RuntimeCommand::ResumeSession(session));
            }
            Some(MenuAction::DeleteSession(session)) => {
                self.commands.push(RuntimeCommand::DeleteSession(session));
            }
            Some(MenuAction::ToggleInspector) => self.set_visible(!self.inspector.visible),
            Some(MenuAction::Dock(dock)) => {
                self.cancel_adjust();
                self.inspector.dock = dock;
                self.commit_layout();
                self.sync_layout();
            }
            Some(MenuAction::ResizeSplit) => self.start_resize(),
            Some(MenuAction::ResetSplit) => {
                let dock = match self.layout(self.size).mode {
                    InspectorMode::Right => Dock::Right,
                    InspectorMode::Bottom => Dock::Bottom,
                    _ => self.inspector.dock,
                };
                self.cancel_adjust();
                self.inspector.reset_split(dock);
                self.commit_layout();
            }
            None => {}
        }
    }

    // ---- management dialogs ---------------------------------------------------------

    pub(crate) fn env(&self) -> Env<'_> {
        Env {
            snapshot: &self.snapshot,
            generation: self.generation,
            saving: self.saving,
            busy: self.busy(),
            mcp: &self.mcp_states,
            oauth: &self.oauth_servers,
            inventories: &self.inventories,
            model: self.model.as_ref(),
        }
    }

    fn open_manage(&mut self, modal: Modal) {
        self.modals.retain(|m| {
            !matches!(
                m,
                Modal::Menu(_)
                    | Modal::Models(_)
                    | Modal::Mcp(_)
                    | Modal::Settings(_)
                    | Modal::Permissions(_)
            )
        });
        self.modals.push(modal);
    }

    fn open_models(&mut self) {
        let (picker, commands) = ModelPicker::open(&self.env());
        self.open_manage(Modal::Models(picker));
        self.send_changes(commands);
    }

    fn open_mcp(&mut self) {
        self.open_manage(Modal::Mcp(McpDialog::new()));
    }

    fn open_settings(&mut self) {
        let dialog = SettingsDialog::new(&self.env());
        self.open_manage(Modal::Settings(dialog));
    }

    fn open_permissions(&mut self) {
        self.open_manage(Modal::Permissions(PermissionsDialog::new()));
    }

    /// Run `f` on the open management dialog with a read-only view of the app. The dialog is
    /// taken out of the stack meanwhile, so the view borrows nothing it holds.
    fn with_manage(&mut self, f: impl FnOnce(&mut Modal, &Env<'_>) -> Act) {
        let Some(mut modal) = self.modals.pop() else {
            return;
        };
        let act = f(&mut modal, &self.env());
        if !act.close {
            self.modals.push(modal);
        }
        self.send_changes(act.commands);
    }

    fn manage_key(&mut self, key: KeyEvent) {
        self.with_manage(|modal, env| match modal {
            Modal::Models(d) => d.key(key, env),
            Modal::Mcp(d) => d.key(key, env),
            Modal::Settings(d) => d.key(key, env),
            Modal::Permissions(d) => d.key(key, env),
            _ => Act::none(),
        });
    }

    fn manage_paste(&mut self, text: &str) {
        match self.modals.last_mut() {
            Some(Modal::Models(d)) => d.paste(text),
            Some(Modal::Mcp(d)) => d.paste(text),
            Some(Modal::Settings(d)) => d.paste(text),
            _ => {}
        }
    }

    fn manage_select(&mut self, slot: usize) {
        match self.modals.last_mut() {
            Some(Modal::Models(d)) => d.select(slot),
            Some(Modal::Mcp(d)) => d.select(slot),
            Some(Modal::Settings(d)) => d.select(slot),
            Some(Modal::Permissions(d)) => d.select(slot),
            _ => {}
        }
    }

    pub(crate) fn is_change(command: &RuntimeCommand) -> bool {
        matches!(
            command,
            RuntimeCommand::SaveSettings { .. }
                | RuntimeCommand::RevokeGrant { .. }
                | RuntimeCommand::SetMode { .. }
                | RuntimeCommand::ApproveProject { .. }
        )
    }

    /// Queue commands from a dialog. Once a configuration change is in flight, everything
    /// after it waits for its success, so a later step never runs against a failed earlier one.
    fn send_changes(&mut self, commands: Vec<RuntimeCommand>) {
        for command in commands {
            if self.saving {
                if self.chain.len() < 8 {
                    self.chain.push_back(command);
                }
            } else {
                self.saving = Self::is_change(&command);
                self.inflight = Self::action_of(&command);
                self.commands.push(command);
            }
        }
    }

    fn action_of(command: &RuntimeCommand) -> Option<SettingsAction> {
        match command {
            RuntimeCommand::SaveSettings { scope, .. } => Some(SettingsAction::Save(*scope)),
            RuntimeCommand::RevokeGrant { scope, .. } => Some(SettingsAction::RevokeGrant(*scope)),
            RuntimeCommand::SetMode { scope, .. } => Some(SettingsAction::SetMode(*scope)),
            RuntimeCommand::ApproveProject { .. } => Some(SettingsAction::ApproveProject),
            _ => None,
        }
    }

    /// A configuration change could not be handed to the runtime: no result will ever come, so
    /// release the latch, abandon the rest of the chain and let the dialog show the failure
    /// with the user's edits intact.
    pub fn change_not_delivered(&mut self) {
        if self.saving
            && let Some(action) = self.inflight
        {
            self.settings_result(action, Err(SettingsError::NotDelivered));
        }
    }

    fn with_generation(mut command: RuntimeCommand, generation: u64) -> RuntimeCommand {
        match &mut command {
            RuntimeCommand::SaveSettings {
                expected_generation,
                ..
            }
            | RuntimeCommand::RevokeGrant {
                expected_generation,
                ..
            }
            | RuntimeCommand::SetMode {
                expected_generation,
                ..
            } => *expected_generation = generation,
            _ => {}
        }
        command
    }

    fn settings_result(&mut self, action: SettingsAction, outcome: Result<u64, SettingsError>) {
        if let Ok(generation) = outcome {
            self.generation = generation;
            // The next step of a chain goes out only after this one succeeded.
            let mut waiting = false;
            while let Some(next) = self.chain.pop_front() {
                let change = Self::is_change(&next);
                if change {
                    self.inflight = Self::action_of(&next);
                }
                self.commands.push(Self::with_generation(next, generation));
                if change {
                    waiting = true;
                    break;
                }
            }
            if waiting {
                return;
            }
        } else {
            self.chain.clear();
        }
        self.saving = false;
        self.inflight = None;
        match self.modals.last_mut() {
            Some(Modal::Mcp(d)) => d.result(action, outcome),
            Some(Modal::Settings(d)) => d.result(action, outcome),
            Some(Modal::Permissions(d)) => d.result(action, outcome),
            _ => match outcome {
                Ok(_) => {}
                Err(error) => self.push(
                    EntryKind::Error,
                    &format!("Settings not changed: {}", error.message()),
                ),
            },
        }
    }

    /// Adopt the runtime's current settings (after a save, approval or reload).
    pub fn set_snapshot(&mut self, snapshot: ConfigSnapshot) {
        // Fetches run independently, so an older reply can arrive after a newer result.
        if snapshot.generation < self.generation {
            return;
        }
        self.generation = snapshot.generation;
        self.snapshot = snapshot;
    }

    // ---- main keys ------------------------------------------------------------------

    fn cycle_focus(&mut self, forward: bool) {
        let order: Vec<Focus> = match self.layout(self.size).mode {
            InspectorMode::Hidden => vec![Focus::Prompt, Focus::Conversation],
            InspectorMode::Tabs => vec![
                Focus::Prompt,
                if self.tab == Tab::Conversation {
                    Focus::Conversation
                } else {
                    Focus::Inspector
                },
            ],
            _ => vec![Focus::Prompt, Focus::Conversation, Focus::Inspector],
        };
        let at = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        let n = order.len();
        self.focus = order[if forward {
            (at + 1) % n
        } else {
            (at + n - 1) % n
        }];
    }

    fn select_tab(&mut self, tab: Tab) {
        if tab == Tab::Conversation {
            self.tab = tab;
            self.focus = Focus::Conversation;
        } else {
            self.set_visible(true);
            self.inspector_tab = tab;
            self.insp_top = 0;
            if self.layout(self.size).mode == InspectorMode::Tabs {
                self.tab = tab;
            }
            self.focus = Focus::Inspector;
        }
    }

    // ---- inspector layout -----------------------------------------------------------

    /// Show or hide the inspector. Nothing is discarded; hiding moves focus off it, showing
    /// counts every change as seen.
    fn set_visible(&mut self, visible: bool) {
        self.cancel_adjust();
        self.inspector.visible = visible;
        if visible {
            for tool in &mut self.tools {
                tool.viewed = true;
            }
        } else if self.focus == Focus::Inspector {
            self.focus = Focus::Conversation;
        }
        self.commit_layout();
        self.sync_layout();
    }

    /// Changes proposed or applied that were never on screen, counted while hidden.
    pub(crate) fn unviewed_changes(&self) -> usize {
        if self.inspector.visible {
            return 0;
        }
        self.tools
            .iter()
            .filter(|t| t.preview.is_some() && !t.viewed)
            .count()
    }

    /// Write the preference if it differs from what is saved. A failed write is reported in
    /// the status row and never blocks anything.
    fn commit_layout(&mut self) {
        if self.inspector == self.saved_layout {
            return;
        }
        self.saved_layout = self.inspector;
        if let Some(store) = &self.ui_store {
            self.ui_warning = match store.save(&self.inspector) {
                Ok(()) => None,
                Err(e) => Some(format!("layout not saved: {}", e.kind())),
            };
        }
    }

    /// Bring state in line with the effective mode, whatever changed it (a dock change, F6, a
    /// terminal resize). A resize or drag is abandoned when the layout can no longer be split,
    /// and keyboard focus is kept on a pane that is displayed. The prompt always is.
    pub(crate) fn sync_layout(&mut self) {
        let mode = self.layout(self.size).mode;
        if (self.resize.is_some() || self.drag.is_some()) && !mode.is_split() {
            self.cancel_adjust();
        }
        match mode {
            InspectorMode::Hidden => {
                if self.focus == Focus::Inspector {
                    self.focus = Focus::Conversation;
                }
            }
            InspectorMode::Tabs if self.focus != Focus::Prompt => {
                if self.last_mode == Some(InspectorMode::Hidden) && self.tab != Tab::Conversation {
                    // Shown again: the tab that was selected is what appears, so focus follows it.
                    self.focus = Focus::Inspector;
                } else if self.focus == Focus::Inspector {
                    self.tab = if self.inspector_tab == Tab::Changes {
                        Tab::Changes
                    } else {
                        Tab::Tools
                    };
                } else {
                    self.tab = Tab::Conversation;
                }
            }
            _ => {}
        }
        self.last_mode = Some(mode);
    }

    /// True when keyboard focus is on a pane that is displayed.
    #[doc(hidden)]
    #[must_use]
    pub fn focus_is_displayed(&self) -> bool {
        match (self.layout(self.size).mode, self.focus) {
            (_, Focus::Prompt) => true,
            (InspectorMode::Hidden, f) => f == Focus::Conversation,
            (InspectorMode::Tabs, Focus::Conversation) => self.tab == Tab::Conversation,
            (InspectorMode::Tabs, Focus::Inspector) => self.tab != Tab::Conversation,
            _ => true,
        }
    }

    /// End keyboard resize or a drag, restoring only the split sizes it began with. Visibility
    /// and dock are never touched here: a layout change must call this first, then apply itself.
    fn cancel_adjust(&mut self) {
        let resize = self.resize.take();
        let drag = self.drag.take();
        if let Some(original) = resize.or(drag.map(|d| d.original)) {
            self.inspector.right_fraction = original.right_fraction;
            self.inspector.bottom_fraction = original.bottom_fraction;
        }
    }

    pub(crate) fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    fn start_resize(&mut self) {
        if self.layout(self.size).mode.is_split() {
            self.resize = Some(self.inspector);
        }
    }

    /// Move the divider so the conversation has `delta` more cells (or fewer).
    fn nudge_split(&mut self, delta: i32) {
        let lay = self.layout(self.size);
        let (dock, total, conv) = match lay.mode {
            InspectorMode::Right => (Dock::Right, lay.body.width, lay.left.width),
            InspectorMode::Bottom => (Dock::Bottom, lay.body.height, lay.left.height),
            _ => return,
        };
        self.inspector
            .set_cells(dock, total, i32::from(conv) + delta);
    }

    fn resize_key(&mut self, key: KeyEvent) {
        let step = if key.modifiers.contains(KeyModifiers::SHIFT) {
            BIG_STEP
        } else {
            1
        };
        let right = self.layout(self.size).mode == InspectorMode::Right;
        match key.code {
            KeyCode::Enter if key.kind == KeyEventKind::Press => {
                self.resize = None;
                self.commit_layout();
            }
            KeyCode::Esc if key.kind == KeyEventKind::Press => self.cancel_adjust(),
            KeyCode::Left if right => self.nudge_split(-step),
            KeyCode::Right if right => self.nudge_split(step),
            KeyCode::Up if !right => self.nudge_split(-step),
            KeyCode::Down if !right => self.nudge_split(step),
            _ => {}
        }
    }

    fn begin_drag(&mut self, at: Position) {
        let lay = self.layout(self.size);
        let (Some(inspector), true) = (lay.inspector, lay.mode.is_split()) else {
            return;
        };
        let (pointer, boundary) = if lay.mode == InspectorMode::Right {
            (at.x, inspector.x)
        } else {
            (at.y, inspector.y)
        };
        self.drag = Some(Drag {
            original: self.inspector,
            grab: i32::from(pointer) - i32::from(boundary),
        });
    }

    fn drag_to(&mut self, drag: Drag, at: Position) {
        let lay = self.layout(self.size);
        let (dock, total, pointer, origin) = match lay.mode {
            InspectorMode::Right => (Dock::Right, lay.body.width, at.x, lay.body.x),
            InspectorMode::Bottom => (Dock::Bottom, lay.body.height, at.y, lay.body.y),
            _ => return,
        };
        let cells = i32::from(pointer) - drag.grab - i32::from(origin);
        self.inspector.set_cells(dock, total, cells);
    }

    fn scroll_conversation(&mut self, up: bool, lines: usize) {
        self.conv_scroll = if up {
            self.conv_scroll.saturating_add(lines)
        } else {
            self.conv_scroll.saturating_sub(lines)
        };
    }

    fn scroll_inspector(&mut self, up: bool, lines: usize) {
        self.insp_top = if up {
            self.insp_top.saturating_sub(lines)
        } else {
            self.insp_top.saturating_add(lines)
        };
    }

    fn select_tool(&mut self, delta: isize) {
        if self.tools.is_empty() {
            return;
        }
        let at = self.selected_tool.unwrap_or(0);
        self.selected_tool = Some(
            at.saturating_add_signed(delta)
                .min(self.tools.len().saturating_sub(1)),
        );
    }

    fn main_key(&mut self, key: KeyEvent) {
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let page = self.conv_page.max(2) - 1;
        match key.code {
            KeyCode::F(1) => self.modals.push(Modal::Help),
            KeyCode::F(2) => self.open_menu(MODEL_MENU),
            KeyCode::F(3) => self.open_mcp(),
            KeyCode::F(4) => self.open_permissions(),
            KeyCode::F(5) if ctrl => self.start_resize(),
            KeyCode::F(6) => self.set_visible(!self.inspector.visible),
            KeyCode::F(10) => self.open_menu(0),
            KeyCode::Esc => {
                if self.busy() {
                    self.cancel_turn();
                }
            }
            KeyCode::Tab => self.cycle_focus(true),
            KeyCode::BackTab => self.cycle_focus(false),
            KeyCode::Char(c) if alt && !ctrl => {
                let c = c.to_ascii_lowercase();
                if let Some(menu) = MENU_KEYS.iter().position(|k| *k == c) {
                    self.open_menu(menu);
                } else {
                    match c {
                        '1' => self.select_tab(Tab::Conversation),
                        '2' => self.select_tab(Tab::Changes),
                        '3' => self.select_tab(Tab::Tools),
                        _ => {}
                    }
                }
            }
            KeyCode::PageUp if self.focus == Focus::Inspector => {
                self.scroll_inspector(true, self.insp_page.max(2) - 1);
            }
            KeyCode::PageDown if self.focus == Focus::Inspector => {
                self.scroll_inspector(false, self.insp_page.max(2) - 1);
            }
            KeyCode::PageUp => self.scroll_conversation(true, page),
            KeyCode::PageDown => self.scroll_conversation(false, page),
            _ => match self.focus {
                Focus::Prompt => self.prompt_key(key),
                Focus::Conversation => self.conversation_key(key),
                Focus::Inspector => self.inspector_key(key),
            },
        }
    }

    fn prompt_key(&mut self, key: KeyEvent) {
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Enter if alt || key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.editor.newline();
            }
            KeyCode::Enter => {
                if key.kind == KeyEventKind::Press {
                    self.submit();
                }
            }
            KeyCode::Char('j') if ctrl => self.editor.newline(),
            KeyCode::Char(c) if !ctrl && !alt => self.editor.insert_str(c.encode_utf8(&mut [0; 4])),
            KeyCode::Backspace => self.editor.backspace(),
            KeyCode::Delete => self.editor.delete(),
            KeyCode::Left => self.editor.left(),
            KeyCode::Right => self.editor.right(),
            KeyCode::Up => self.editor.up(),
            KeyCode::Down => self.editor.down(),
            KeyCode::Home => self.editor.home(),
            KeyCode::End => self.editor.end(),
            _ => {}
        }
    }

    fn type_into_prompt(&mut self, key: KeyEvent) -> bool {
        if let KeyCode::Char(c) = key.code
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            self.focus = Focus::Prompt;
            self.editor.insert_str(c.encode_utf8(&mut [0; 4]));
            return true;
        }
        if key.code == KeyCode::Enter {
            self.focus = Focus::Prompt;
            return true;
        }
        false
    }

    fn conversation_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up => self.scroll_conversation(true, 1),
            KeyCode::Down => self.scroll_conversation(false, 1),
            KeyCode::Home => self.conv_scroll = usize::MAX / 2,
            KeyCode::End => self.conv_scroll = 0,
            _ => {
                self.type_into_prompt(key);
            }
        }
    }

    fn inspector_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Left | KeyCode::Right => {
                let next = if self.inspector_tab == Tab::Tools {
                    Tab::Changes
                } else {
                    Tab::Tools
                };
                self.select_tab(next);
            }
            KeyCode::Up if self.inspector_tab == Tab::Tools => self.select_tool(-1),
            KeyCode::Down if self.inspector_tab == Tab::Tools => self.select_tool(1),
            KeyCode::Up => self.scroll_inspector(true, 1),
            KeyCode::Down => self.scroll_inspector(false, 1),
            KeyCode::Home => self.insp_top = 0,
            KeyCode::End => self.insp_top = usize::MAX / 2,
            _ => {
                self.type_into_prompt(key);
            }
        }
    }

    fn submit(&mut self) {
        if self.editor.text().trim().is_empty() {
            return;
        }
        if self.needs_new_session {
            self.note("Choose Session > New session before sending another message.");
            return;
        }
        let text = self.editor.take();
        let text = text.trim_end().to_string();
        self.push(EntryKind::User, &text);
        self.queued += 1;
        self.conv_scroll = 0;
        self.commands.push(RuntimeCommand::Submit(text));
    }

    fn paste(&mut self, text: &str) {
        // Modals own the keyboard; a paste must never type into the hidden prompt or act as a
        // confirmation.
        if self.hidden() || self.resize.is_some() {
            return;
        }
        match self.top() {
            Top::None => {
                self.focus = Focus::Prompt;
                self.editor.insert_str(text);
            }
            // The sign-in dialog has its own hidden buffer; the prompt never sees the paste.
            Top::OAuth => {
                if let Some(Modal::OAuth(dialog)) = self.modals.last_mut() {
                    dialog.paste(text);
                }
            }
            Top::Manage => self.manage_paste(text),
            _ => {}
        }
    }

    // ---- mouse ----------------------------------------------------------------------

    fn mouse(&mut self, mouse: MouseEvent) {
        if self.hidden() {
            return;
        }
        self.sync_layout();
        if self.resize.is_some() {
            return;
        }
        let position = Position::new(mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(target) = self.hits.hit(position).copied() {
                    if target == Target::Divider {
                        if matches!(self.top(), Top::None) {
                            self.begin_drag(position);
                        }
                    } else {
                        self.activate_target(target);
                    }
                } else if matches!(self.top(), Top::Menu) {
                    self.close_menu();
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(drag) = self.drag {
                    self.drag_to(drag, position);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if self.drag.take().is_some() {
                    self.commit_layout();
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = mouse.kind == MouseEventKind::ScrollUp;
                match self.top() {
                    Top::Approval => {
                        if let Some(p) = self.approvals.front_mut() {
                            p.scroll = if up {
                                p.scroll.saturating_sub(WHEEL_LINES)
                            } else {
                                p.scroll.saturating_add(WHEEL_LINES)
                            };
                        }
                    }
                    Top::None => match self.hits.hit(position).copied() {
                        Some(Target::Pane(Focus::Inspector) | Target::ToolRow(_)) => {
                            self.scroll_inspector(up, WHEEL_LINES);
                        }
                        Some(Target::Pane(Focus::Conversation) | Target::ConversationTool(_)) => {
                            self.scroll_conversation(up, WHEEL_LINES);
                        }
                        // The shared border belongs to both panes: scroll the one it is in.
                        Some(Target::Divider) => {
                            if self
                                .layout(self.size)
                                .inspector
                                .is_some_and(|r| r.contains(position))
                            {
                                self.scroll_inspector(up, WHEEL_LINES);
                            } else {
                                self.scroll_conversation(up, WHEEL_LINES);
                            }
                        }
                        _ => {}
                    },
                    Top::Manage if matches!(self.modals.last(), Some(Modal::Permissions(_))) => {
                        // The wheel moves the cursor, which the sheet keeps in view.
                        let code = if up { KeyCode::Up } else { KeyCode::Down };
                        for _ in 0..WHEEL_LINES {
                            self.manage_key(KeyEvent::new(code, KeyModifiers::NONE));
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn activate_target(&mut self, target: Target) {
        match (self.top(), target) {
            (Top::Confirm, Target::ConfirmSlot(slot)) => {
                if let Some(Modal::Confirm(confirm)) = self.modals.last_mut() {
                    confirm.focus = slot;
                    let outcome = confirm.activate(slot, self.size);
                    self.apply_confirm(outcome);
                }
            }
            (Top::Approval, Target::ApprovalSlot(slot)) => {
                if let Some(pending) = self.approvals.front_mut()
                    && !pending.submitted
                    && pending.view.is_some()
                {
                    pending.focus = slot;
                    let outcome = pending.activate(slot, self.size);
                    self.apply_outcome(outcome);
                }
            }
            (Top::Manage, Target::DialogRow(slot)) => self.manage_select(slot),
            (Top::Manage, Target::DialogKey(c)) => {
                let code = match c {
                    '\n' => KeyCode::Enter,
                    '\u{1b}' => KeyCode::Esc,
                    other => KeyCode::Char(other),
                };
                let modifiers = match c {
                    '\u{13}' | '\u{12}' => KeyModifiers::CONTROL,
                    _ => KeyModifiers::NONE,
                };
                let code = match c {
                    '\u{13}' => KeyCode::Char('s'),
                    '\u{12}' => KeyCode::Char('r'),
                    _ => code,
                };
                self.manage_key(KeyEvent::new(code, modifiers));
            }
            (Top::Menu, Target::MenuHeader(menu)) => self.open_menu(menu),
            (Top::Menu, Target::MenuItem(item)) => {
                if let Some(Modal::Menu(state)) = self.modals.last() {
                    let menu = state.menu;
                    self.activate_menu_item(menu, item);
                }
            }
            (Top::None, Target::MenuHeader(menu)) => self.open_menu(menu),
            (Top::None, Target::Prompt) => self.focus = Focus::Prompt,
            (Top::None, Target::Pane(focus)) => self.focus = focus,
            (Top::None, Target::Tab(tab)) => self.select_tab(tab),
            (Top::None, Target::ToolRow(i)) => {
                self.selected_tool = Some(i);
                self.inspector_tab = Tab::Tools;
                self.focus = Focus::Inspector;
            }
            (Top::None, Target::ConversationTool(i)) => {
                self.set_visible(true);
                self.selected_tool = Some(i);
                self.inspector_tab = Tab::Tools;
                if self.layout(self.size).mode == InspectorMode::Tabs {
                    self.tab = Tab::Tools;
                }
                self.focus = Focus::Inspector;
            }
            (Top::None, Target::Hint(i)) => match i {
                0 => self.modals.push(Modal::Help),
                1 => self.open_menu(MODEL_MENU),
                2 => self.open_mcp(),
                3 => self.open_permissions(),
                4 => {
                    if self.busy() {
                        self.cancel_turn();
                    }
                }
                _ => self.exit(),
            },
            _ => {}
        }
    }

    // ---- drawing --------------------------------------------------------------------

    /// Compute the layout for the current size.
    #[must_use]
    pub(crate) fn layout(&self, area: Rect) -> Layout {
        // The prompt spans the full width.
        let rows = self
            .editor
            .rows(crate::render::prompt_text_width(area.width, self.theme))
            .len();
        layout::compute(area, self.dangerous, rows, &self.inspector)
    }

    /// Conversation rows for an entry's `Tool` summary.
    pub(crate) fn tool_summary(&self, call: &CallId) -> (String, LineKind) {
        let Some(tool) = self.tools.iter().rev().find(|t| &t.call == call) else {
            return (
                format!("[tool] {} (details evicted)", call.0),
                LineKind::Dim,
            );
        };
        let state = match (tool.status, tool.started) {
            (Some(ToolStatus::Success), _) => "ok",
            (Some(ToolStatus::Error), _) => "error",
            (Some(ToolStatus::Denied), _) => "denied",
            (Some(ToolStatus::Cancelled), _) => "cancelled",
            (Some(ToolStatus::TimedOut), _) => "timed out",
            (Some(ToolStatus::Uncertain), _) => "UNCERTAIN: may have run",
            (Some(ToolStatus::NotExecuted), _) => "not run",
            (None, true) => "running",
            (None, false) => "waiting",
        };
        let kind = match tool.status {
            Some(ToolStatus::Success) => LineKind::Add,
            Some(ToolStatus::Error | ToolStatus::Uncertain) => LineKind::Error,
            Some(_) => LineKind::Dim,
            None => LineKind::Tool,
        };
        (
            format!("[tool] {} {} - {state}", tool.name, tool.call.0),
            kind,
        )
    }
}

impl std::fmt::Debug for TuiApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TuiApp")
    }
}
