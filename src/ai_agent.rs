//! OpenAI-compatible in-app editing agent for Studio.

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use serde_json::{json, Value as J};

const DEFAULT_BASE_URL: &str = "https://openminds.one/v1";
const DEFAULT_MODEL: &str = "gpt-6.1-sol";
const MAX_AGENT_ROUNDS: u8 = 8;
const SYSTEM_PROMPT: &str = "You are the in-app Rustudio editor agent. Help create and modify Roblox place content: Luau scripts, models, animation, and VFX. Inspect the place before editing when useful. Use the available Studio tools for edits; explain what you changed. Never claim an edit succeeded unless the tool result confirms it. Do not open or save places, publish, commit Team Create drafts, or use external shell commands. Tool calls that change the place will be shown for operator approval before they run.";

const CORE_TOOLS: &[&str] = &[
    "get_tree",
    "get_properties",
    "get_source",
    "grep_scripts",
    "read_output",
    "get_selection",
    "get_camera",
    "run_luau",
    "set_source",
    "set_properties",
    "create_instance",
    "clone_instance",
    "delete_instances",
    "move_instance",
    "insert_model",
    "undo",
    "redo",
];
const VFX_TOOLS: &[&str] = &[
    "create_particle_emitter",
    "create_fire",
    "create_smoke",
    "create_sparkles",
    "create_beam",
    "create_trail",
];

/// Studio tools made available to the in-app agent. Intentionally excludes
/// place open/save, publication, Team Create commit, screenshots, and plugins.
pub fn allowed_tool_names() -> Vec<&'static str> {
    crate::mcp::tools::all_tools()
        .filter(|t| {
            CORE_TOOLS.contains(&t.name)
                || VFX_TOOLS.contains(&t.name)
                || t.name.starts_with("anim_") && t.name != "anim_publish_to_roblox"
                || t.name.starts_with("build_")
        })
        .map(|t| t.name)
        .collect()
}

fn openai_tools() -> Vec<J> {
    let allowed = allowed_tool_names();
    crate::mcp::tools::list()
        .into_iter()
        .filter(|tool| {
            allowed
                .iter()
                .any(|name| tool["name"].as_str() == Some(name))
        })
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": tool["name"],
                    "description": tool["description"],
                    "parameters": tool["inputSchema"],
                }
            })
        })
        .collect()
}

fn parse_completion(body: &J) -> Result<J, String> {
    body.pointer("/choices/0/message").cloned().ok_or_else(|| {
        body.pointer("/error/message")
            .and_then(J::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| "Provider response did not contain choices[0].message".into())
    })
}

fn limit_text(mut text: String, max_bytes: usize) -> String {
    if text.len() > max_bytes {
        text.truncate(text.floor_char_boundary(max_bytes));
        text.push_str("… (truncated)");
    }
    text
}

fn provider_url_is_allowed(base_url: &str) -> bool {
    let Some((scheme, rest)) = base_url.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = if authority.starts_with('[') {
        let Some(end) = authority.find(']') else {
            return false;
        };
        &authority[1..end]
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    match scheme {
        "https" => !host.is_empty(),
        "http" => {
            host.eq_ignore_ascii_case("localhost")
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|address| address.is_loopback())
        }
        _ => false,
    }
}

fn completion_request(
    base_url: &str,
    model: &str,
    api_key: &str,
    messages: &[J],
) -> Result<J, String> {
    let base_url = base_url.trim().trim_end_matches('/');
    if !provider_url_is_allowed(base_url) {
        return Err(
            "Provider URL must use HTTPS (HTTP is allowed only for loopback localhost)".into(),
        );
    }
    if model.trim().is_empty() {
        return Err("Choose a model before sending a prompt".into());
    }
    if api_key.trim().is_empty() {
        return Err("Enter and save an API key before sending a prompt".into());
    }
    let payload = json!({
        "model": model.trim(),
        "messages": messages,
        "tools": openai_tools(),
        "tool_choice": "auto",
        "parallel_tool_calls": false,
        "store": false,
    });
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(120)))
        .http_status_as_error(false)
        .build()
        .into();
    let endpoint = format!("{base_url}/chat/completions");
    let body = serde_json::to_string(&payload).map_err(|e| format!("Encode request: {e}"))?;
    let mut response = agent
        .post(&endpoint)
        .header("Authorization", &format!("Bearer {}", api_key.trim()))
        .header("Content-Type", "application/json")
        .send(body)
        .map_err(|e| format!("Provider request failed: {e}"))?;
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("Read provider response: {e}"))?;
    let value: J =
        serde_json::from_str(&text).map_err(|e| format!("Provider returned invalid JSON: {e}"))?;
    if !(200..300).contains(&status) {
        let detail = value
            .pointer("/error/message")
            .and_then(J::as_str)
            .unwrap_or("no error detail");
        return Err(format!("Provider returned HTTP {status}: {detail}"));
    }
    parse_completion(&value)
}

pub struct AgentState {
    pub open: bool,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub prompt: String,
    pub status: String,
    pub transcript: Vec<(String, String)>,
    messages: Vec<J>,
    pending_calls: Vec<J>,
    approved_calls: VecDeque<J>,
    worker: Option<Receiver<Result<J, String>>>,
    tool_worker: Option<Receiver<crate::mcp::server::ToolResult>>,
    tool_call_id: Option<String>,
    rounds: u8,
}

impl Default for AgentState {
    fn default() -> Self {
        Self {
            open: false,
            base_url: DEFAULT_BASE_URL.into(),
            model: DEFAULT_MODEL.into(),
            api_key: rustudio_account::AiProviderKeyStore::load()
                .ok()
                .flatten()
                .unwrap_or_default(),
            prompt: String::new(),
            status: "Enter your provider API key to begin. The key is stored in the OS keyring."
                .into(),
            transcript: Vec::new(),
            messages: vec![json!({ "role": "system", "content": SYSTEM_PROMPT })],
            pending_calls: Vec::new(),
            approved_calls: VecDeque::new(),
            worker: None,
            tool_worker: None,
            tool_call_id: None,
            rounds: 0,
        }
    }
}

impl AgentState {
    fn busy(&self) -> bool {
        self.worker.is_some() || self.tool_worker.is_some() || !self.approved_calls.is_empty()
    }

    fn send_request(&mut self) {
        if self.rounds >= MAX_AGENT_ROUNDS {
            self.status = format!(
                "Stopped after {MAX_AGENT_ROUNDS} agent steps. Start a new prompt to continue."
            );
            return;
        }
        let base_url = self.base_url.clone();
        let model = self.model.clone();
        let api_key = self.api_key.clone();
        let messages = self.messages.clone();
        let (tx, rx) = mpsc::channel();
        self.worker = Some(rx);
        self.status = "Waiting for the model…".into();
        std::thread::spawn(move || {
            let result = completion_request(&base_url, &model, &api_key, &messages);
            let _ = tx.send(result);
        });
    }

    fn start_prompt(&mut self) {
        let prompt = self.prompt.trim().to_string();
        if prompt.is_empty() || self.busy() || !self.pending_calls.is_empty() {
            return;
        }
        if self.api_key.trim().is_empty() {
            self.status = "Enter an API key first. It is never compiled into the APK.".into();
            return;
        }
        self.messages
            .push(json!({ "role": "user", "content": prompt }));
        self.transcript.push(("You".into(), prompt));
        self.prompt.clear();
        self.rounds = 0;
        self.send_request();
    }

    fn poll(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        match worker.try_recv() {
            Ok(Ok(message)) => {
                let text = message["content"].as_str().unwrap_or_default().to_string();
                self.messages.push(message.clone());
                if !text.trim().is_empty() {
                    self.transcript.push(("Agent".into(), text));
                }
                self.pending_calls = message["tool_calls"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                self.rounds = self.rounds.saturating_add(1);
                if self.pending_calls.is_empty() {
                    self.status = "Ready".into();
                } else {
                    self.status = format!(
                        "{} proposed Studio action(s); review them, then approve or reject.",
                        self.pending_calls.len()
                    );
                }
            }
            Ok(Err(error)) => self.status = error,
            Err(mpsc::TryRecvError::Empty) => self.worker = Some(worker),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.status = "Provider worker stopped without a response".into()
            }
        }
    }
}

impl crate::app::Editor {
    pub fn ai_agent_top_button(&mut self, ui: &mut egui::Ui) {
        let selected = self.ai_agent.open;
        let button =
            egui::Button::new(egui::RichText::new("AI Agent").strong()).fill(if selected {
                crate::studio_ui::theme::current().tab_active
            } else {
                egui::Color32::TRANSPARENT
            });
        if ui
            .add(button)
            .on_hover_text("Open the in-app AI Agent Console")
            .clicked()
        {
            self.ai_agent.open = !self.ai_agent.open;
        }
    }

    pub fn ai_agent_tick(&mut self, ctx: &egui::Context) {
        self.ai_agent.poll();
        if let Some(worker) = self.ai_agent.tool_worker.take() {
            match worker.try_recv() {
                Ok(result) => {
                    let id = self.ai_agent.tool_call_id.take().unwrap_or_default();
                    let text = limit_text(result.summary(), 16_000);
                    self.ai_agent
                        .transcript
                        .push(("Studio tool result".into(), text.clone()));
                    self.ai_agent
                        .messages
                        .push(json!({ "role": "tool", "tool_call_id": id, "content": text }));
                    self.ai_agent_start_next_tool();
                }
                Err(mpsc::TryRecvError::Empty) => self.ai_agent.tool_worker = Some(worker),
                Err(mpsc::TryRecvError::Disconnected) => {
                    let id = self.ai_agent.tool_call_id.take().unwrap_or_default();
                    let text = "Studio tool stopped without a result";
                    self.ai_agent
                        .transcript
                        .push(("Studio tool error".into(), text.into()));
                    self.ai_agent
                        .messages
                        .push(json!({ "role": "tool", "tool_call_id": id, "content": text }));
                    self.ai_agent_start_next_tool();
                }
            }
        }
        if self.ai_agent.busy() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    pub fn ai_agent_windows(&mut self, ctx: &egui::Context) {
        if !self.ai_agent.open {
            return;
        }
        let mut open = true;
        let mut send = false;
        let mut save_key = false;
        let mut clear_key = false;
        let mut apply = false;
        let mut reject = false;
        egui::Window::new("AI Agent Console")
            .id(egui::Id::new("rustudio_ai_agent_panel"))
            .open(&mut open)
            .default_width(540.0)
            .default_height(520.0)
            .resizable(true)
            .show(ctx, |ui| {
                ui.label("OpenAI-compatible agent · edits run in this Studio window, not through MCP");
                ui.collapsing("Provider", |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Base URL");
                        ui.text_edit_singleline(&mut self.ai_agent.base_url);
                    });
                    ui.horizontal(|ui| {
                        ui.label("Model");
                        ui.text_edit_singleline(&mut self.ai_agent.model);
                        egui::ComboBox::from_id_salt("rustudio_ai_models")
                            .selected_text("Models")
                            .show_ui(ui, |ui| {
                                for model in [
                                    "gpt-6.1-sol", "gpt-6.1-terra", "gpt-6.2-sol", "gpt-6.2-astra",
                                    "gpt-6.3-astra", "gpt-6-astra", "gpt-6", "gpt-6-sol", "gpt-6-luna",
                                    "gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna", "gpt-5.6", "gpt-5.5",
                                    "gpt-5.4", "gpt-5.4-mini", "gpt-5.3-codex-spark", "gpt-5.2", "codex-mini-latest",
                                ] {
                                    if ui.selectable_label(self.ai_agent.model == model, model).clicked() {
                                        self.ai_agent.model = model.into();
                                    }
                                }
                            });
                    });
                    ui.horizontal(|ui| {
                        ui.label("API key");
                        ui.add(egui::TextEdit::singleline(&mut self.ai_agent.api_key).password(true).desired_width(260.0));
                        save_key = ui.button("Save securely").clicked();
                        clear_key = ui.button("Forget").clicked();
                    });
                    ui.small("The key is kept in the platform keyring (Android Keystore on Android); it is not written to source or the place file.");
                });
                ui.separator();
                egui::ScrollArea::vertical().max_height(260.0).stick_to_bottom(true).show(ui, |ui| {
                    for (role, text) in &self.ai_agent.transcript {
                        ui.label(egui::RichText::new(role).strong());
                        ui.label(text);
                        ui.add_space(4.0);
                    }
                    if !self.ai_agent.pending_calls.is_empty() {
                        ui.separator();
                        ui.label(egui::RichText::new("Proposed tool calls").strong());
                        for call in &self.ai_agent.pending_calls {
                            ui.label(format!("{}({})", call.pointer("/function/name").and_then(J::as_str).unwrap_or("unknown"), call.pointer("/function/arguments").and_then(J::as_str).unwrap_or("{}")));
                        }
                        ui.horizontal(|ui| {
                            apply = ui.button("Approve & run these actions").clicked();
                            reject = ui.button("Reject").clicked();
                        });
                    }
                });
                ui.separator();
                ui.add(egui::TextEdit::multiline(&mut self.ai_agent.prompt).hint_text("Ask Rustudio to create a model, write a script, build an animation or VFX…").desired_rows(3));
                ui.horizontal(|ui| {
                    send = ui.add_enabled(!self.ai_agent.busy() && self.ai_agent.pending_calls.is_empty(), egui::Button::new("Send to agent")).clicked();
                    ui.label(&self.ai_agent.status);
                });
            });
        self.ai_agent.open = open;
        if save_key {
            self.ai_agent.status =
                match rustudio_account::AiProviderKeyStore::save(&self.ai_agent.api_key) {
                    Ok(()) => "API key saved securely".into(),
                    Err(error) => format!("Could not save API key: {error}"),
                };
        }
        if clear_key {
            let result = rustudio_account::AiProviderKeyStore::clear();
            self.ai_agent.api_key.clear();
            self.ai_agent.status = match result {
                Ok(()) => "Saved API key removed".into(),
                Err(error) => format!("Could not remove saved key: {error}"),
            };
        }
        if send {
            self.ai_agent.start_prompt();
        }
        if reject {
            let calls = std::mem::take(&mut self.ai_agent.pending_calls);
            for call in calls {
                let id = call["id"].as_str().unwrap_or_default();
                self.ai_agent.messages.push(json!({ "role": "tool", "tool_call_id": id, "content": "Operator rejected this action." }));
            }
            self.ai_agent.status =
                "Rejected proposed actions; asking the model to continue without them…".into();
            self.ai_agent.send_request();
        }
        if apply {
            self.ai_agent_apply_pending();
        }
    }

    fn ai_agent_apply_pending(&mut self) {
        let calls = std::mem::take(&mut self.ai_agent.pending_calls);
        self.ai_agent.approved_calls.extend(calls);
        self.ai_agent_start_next_tool();
    }

    fn ai_agent_start_next_tool(&mut self) {
        let Some(call) = self.ai_agent.approved_calls.pop_front() else {
            self.ai_agent.send_request();
            return;
        };
        let id = call["id"].as_str().unwrap_or_default().to_string();
        let name = call
            .pointer("/function/name")
            .and_then(J::as_str)
            .unwrap_or_default();
        let args_text = call
            .pointer("/function/arguments")
            .and_then(J::as_str)
            .unwrap_or("{}");
        if !allowed_tool_names().contains(&name) {
            let text = format!("Rejected: tool {name:?} is not in the in-app agent allowlist");
            self.ai_agent
                .transcript
                .push((format!("Studio · {name}"), text.clone()));
            self.ai_agent
                .messages
                .push(json!({ "role": "tool", "tool_call_id": id, "content": text }));
            self.ai_agent_start_next_tool();
            return;
        }
        let args = match serde_json::from_str::<J>(args_text) {
            Ok(args) => args,
            Err(error) => {
                let text = format!("Invalid tool arguments: {error}");
                self.ai_agent
                    .transcript
                    .push((format!("Studio · {name}"), text.clone()));
                self.ai_agent
                    .messages
                    .push(json!({ "role": "tool", "tool_call_id": id, "content": text }));
                self.ai_agent_start_next_tool();
                return;
            }
        };
        self.ai_agent.tool_call_id = Some(id);
        self.ai_agent.tool_worker = Some(self.mcp_submit_agent_call(name, args));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_tool_allowlist_covers_creative_work_without_external_side_effects() {
        let names = allowed_tool_names();
        for expected in [
            "get_tree",
            "get_source",
            "run_luau",
            "set_source",
            "create_instance",
            "set_properties",
            "create_particle_emitter",
            "anim_create",
            "build_house_basic",
        ] {
            assert!(
                names.iter().any(|name| name == &expected),
                "missing {expected}"
            );
        }
        for excluded in [
            "open_place",
            "save_place",
            "team_create_commit_drafts",
            "screenshot",
            "anim_publish_to_roblox",
        ] {
            assert!(
                !names.iter().any(|name| name == &excluded),
                "unexpected {excluded}"
            );
        }
    }

    #[test]
    fn openai_tool_schemas_use_function_calling_shape() {
        let tools = openai_tools();
        assert!(tools.len() > 20);
        let run_luau = tools
            .iter()
            .find(|tool| tool.pointer("/function/name").and_then(J::as_str) == Some("run_luau"))
            .expect("run_luau schema is exposed");
        assert_eq!(run_luau["type"], "function");
        assert_eq!(
            run_luau
                .pointer("/function/parameters/type")
                .and_then(J::as_str),
            Some("object")
        );
    }

    #[test]
    fn completion_parser_requires_a_chat_message() {
        assert_eq!(
            parse_completion(&json!({"choices":[{"message":{"role":"assistant","content":"ok"}}]}))
                .unwrap()["content"],
            "ok"
        );
        assert!(parse_completion(&json!({"choices":[]})).is_err());
    }

    #[test]
    fn completion_request_uses_openai_chat_completions_and_tool_calling() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local mock provider");
        let address = listener.local_addr().expect("mock provider address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept provider request");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("set local read timeout");
            let mut request = Vec::new();
            loop {
                let mut chunk = [0; 4096];
                let n = stream.read(&mut chunk).expect("read request");
                assert!(n > 0, "provider request ended before its body arrived");
                request.extend_from_slice(&chunk[..n]);
                let Some(header_end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&request[..header_end]);
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .expect("request content length");
                if request.len() >= header_end + 4 + content_length {
                    break;
                }
            }
            let request_text = String::from_utf8_lossy(&request);
            assert!(request_text.starts_with("POST /v1/chat/completions HTTP/1.1"));
            assert!(request_text
                .to_ascii_lowercase()
                .contains("authorization: bearer test-key"));
            assert!(request_text.contains("\"model\":\"gpt-6.1-sol\""));
            assert!(request_text.contains("\"store\":false"));
            assert!(request_text.contains("\"name\":\"run_luau\""));
            let body = r#"{"choices":[{"message":{"role":"assistant","content":"mock ok"}}]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .expect("send mock completion");
        });
        let message = completion_request(
            &format!("http://{address}/v1"),
            "gpt-6.1-sol",
            "test-key",
            &[json!({"role":"user","content":"hello"})],
        )
        .expect("receive mock completion");
        server.join().expect("mock provider thread");
        assert_eq!(message["content"], "mock ok");
    }

    #[test]
    fn completion_endpoint_rejects_insecure_non_local_urls() {
        let result =
            completion_request("http://example.invalid/v1", "gpt-6.1-sol", "test-key", &[]);
        assert!(result.unwrap_err().contains("HTTPS"));
        assert!(!provider_url_is_allowed(
            "http://localhost.attacker.invalid/v1"
        ));
        assert!(!provider_url_is_allowed(
            "http://127.0.0.1.attacker.invalid/v1"
        ));
        assert!(provider_url_is_allowed("http://localhost:3000/v1"));
        assert!(provider_url_is_allowed("http://[::1]:3000/v1"));
        assert!(provider_url_is_allowed("https://openminds.one/v1"));
    }
}
