use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use chrono::{Local, Utc};
use eframe::egui::{self, Align, Color32, Layout, RichText};
use streammind_core::manager::bot_manager::BotManager;
use streammind_events::{BotState, BotStatus, StreamEvent};
use streammind_llm::usage::Usage;
use streammind_voice::microphone::MicState;
use tokio::{
    sync::{
        broadcast::{self, error::TryRecvError},
        mpsc, watch,
    },
    time::{Instant, MissedTickBehavior, interval},
};

use crate::{connections::Connections, hub::Hub, voice::Mic};

const MAX_LINES: usize = 200;
const REFRESH: Duration = Duration::from_millis(200);
const SAVE_METRICS_EVERY: Duration = Duration::from_secs(10);

pub const GREEN: Color32 = Color32::from_rgb(70, 170, 110);
pub const AMBER: Color32 = Color32::from_rgb(214, 150, 40);
const BLUE: Color32 = Color32::from_rgb(80, 150, 230);
pub const RED: Color32 = Color32::from_rgb(210, 80, 80);

type Statuses = Arc<Mutex<Vec<BotStatus>>>;

/// Consulta el estado de los bots en segundo plano para que la ventana nunca espere al motor.
/// Si recibe una base de datos y el id de la sesión, guarda también las métricas.
pub fn spawn_status_updates(
    manager: Arc<BotManager>,
    pool: Option<(sqlx::MySqlPool, String)>,
    ctx: egui::Context,
) -> Statuses {
    let statuses = Statuses::default();
    let shared = statuses.clone();
    tokio::spawn(async move {
        let mut tick = interval(REFRESH);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut last_save = Instant::now();
        while !manager.event_sender().is_closed() {
            tick.tick().await;
            let new = manager.get_all_statuses().await;
            *shared.lock().unwrap_or_else(PoisonError::into_inner) = new;
            ctx.request_repaint();

            if let Some((pool, session)) = &pool
                && last_save.elapsed() >= SAVE_METRICS_EVERY
            {
                last_save = Instant::now();
                if let Err(e) = manager.save_metrics(pool, Some(session)).await {
                    tracing::warn!("no se guardaron las métricas: {e:#}");
                }
            }
        }
    });
    statuses
}

struct Line {
    time: String,
    author: String,
    color: Color32,
    text: String,
    /// Qué modelo lo escribió, si fue un bot
    model: Option<String>,
}

pub struct Panel {
    events: mpsc::Sender<StreamEvent>,
    bus: broadcast::Receiver<StreamEvent>,
    statuses: Statuses,
    lines: VecDeque<Line>,
    input: String,
    as_streamer: bool,
    storage: &'static str,
    hub: Arc<Hub>,
    connections: Connections,
    show_connections: bool,
    usage: watch::Receiver<Usage>,
    mic: Option<Mic>,
    problems: Vec<String>,
    error: Option<String>,
}

impl Panel {
    pub fn new(
        manager: &BotManager,
        statuses: Statuses,
        storage: &'static str,
        hub: Arc<Hub>,
        connections: Connections,
        usage: watch::Receiver<Usage>,
        mic: Option<Mic>,
        problems: Vec<String>,
    ) -> Self {
        Self {
            events: manager.event_sender(),
            bus: manager.subscribe(),
            statuses,
            lines: VecDeque::new(),
            input: String::new(),
            as_streamer: true,
            storage,
            show_connections: !hub.is_connected(),
            hub,
            connections,
            usage,
            mic,
            problems,
            error: None,
        }
    }

    fn read_bus(&mut self) {
        loop {
            match self.bus.try_recv() {
                Ok(event) => self.add_line(event),
                Err(TryRecvError::Lagged(n)) => {
                    tracing::warn!("el panel se saltó {n} mensajes");
                }
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
    }

    fn add_line(&mut self, event: StreamEvent) {
        let mut model = None;
        let (author, color, text) = match event {
            StreamEvent::ChatMessage {
                user_name, content, ..
            } => (format!("{user_name} (chat)"), Color32::GRAY, content),
            StreamEvent::StreamerVoice { content, .. } => ("Streamer".to_string(), BLUE, content),
            StreamEvent::BotMessage {
                bot_name,
                content,
                model: used,
                reply_to,
                ..
            } => {
                model = Some(used);
                (addressed(&bot_name, reply_to.as_deref()), GREEN, content)
            }
            StreamEvent::StreamInfo { key, value } => {
                ("Info".to_string(), AMBER, format!("{key}: {value}"))
            }
            StreamEvent::Shutdown => return,
        };
        if self.lines.len() == MAX_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(Line {
            time: Local::now().format("%H:%M:%S").to_string(),
            author,
            color,
            text,
            model,
        });
    }

    fn send(&mut self, event: StreamEvent) -> bool {
        // try_send: la ventana no puede quedarse esperando al motor
        self.error = self
            .events
            .try_send(event)
            .err()
            .map(|_| "El motor no pudo recibir el mensaje".to_string());
        self.error.is_none()
    }

    fn send_input(&mut self) {
        let content = self.input.trim().to_string();
        if content.is_empty() {
            return;
        }
        let event = if self.as_streamer {
            StreamEvent::StreamerVoice {
                content,
                timestamp: Utc::now(),
            }
        } else {
            chat("Espectador", &content)
        };
        if self.send(event) {
            self.input.clear();
        }
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("StreamMind");
            ui.separator();
            ui.selectable_value(&mut self.show_connections, false, "Conversación");
            ui.selectable_value(&mut self.show_connections, true, "Conexiones");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.hub.is_demo() {
                    ui.colored_label(AMBER, "Modo demo: respuestas de prueba");
                } else {
                    ui.weak(self.storage);
                }
                ui.separator();
                let usage = *self.usage.borrow();
                ui.weak(format!(
                    "PC: procesador {}%, memoria {}%",
                    usage.cpu_percent, usage.memory_percent
                ));
                if self.hub.is_loading() {
                    ui.separator();
                    ui.colored_label(AMBER, "Cargando el modelo local...");
                }
                if let Some(budget) = self.hub.budget() {
                    ui.separator();
                    let (spent, limit) = (budget.spent(), budget.limit());
                    let color = if spent >= limit * 0.8 { AMBER } else { GREEN };
                    ui.colored_label(color, format!("Claude: ${spent:.4} de ${limit:.2}"));
                }
            });
        });
    }

    fn bot_list(&self, ui: &mut egui::Ui) {
        let statuses = self.statuses.lock().unwrap_or_else(PoisonError::into_inner);
        ui.add_space(6.0);
        ui.strong(format!("Bots ({})", statuses.len()));
        ui.add_space(4.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            for s in statuses.iter() {
                let (label, color) = match s.state {
                    BotState::Idle => ("En espera", Color32::GRAY),
                    BotState::Thinking => ("Pensando", AMBER),
                    BotState::Speaking => ("Hablando", GREEN),
                    BotState::Blocked => ("Bloqueado", RED),
                };
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&s.bot_name).strong().size(16.0));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.colored_label(color, label);
                            let (rect, _) = ui
                                .allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                            ui.painter().circle_filled(rect.center(), 5.0, color);
                        });
                    });
                    ui.label(format!("Respuestas: {}", s.responses_generated));
                    ui.weak(format!(
                        "Mensajes: {} recibidos, {} ignorados",
                        s.messages_received, s.messages_rejected
                    ));
                    if let Some(memories) = s.memories {
                        ui.weak(format!("Recuerdos: {memories}"));
                    }
                    if let Some(error) = &s.last_error {
                        ui.colored_label(RED, error);
                    }
                });
                ui.add_space(4.0);
            }
        });
    }

    fn conversation(&self, ui: &mut egui::Ui) {
        let speaking: Vec<Line> = {
            let statuses = self.statuses.lock().unwrap_or_else(PoisonError::into_inner);
            let line = |s: &BotStatus| {
                let saying = s.saying.as_ref()?;
                Some(Line {
                    time: "Hablando".to_string(),
                    author: addressed(&s.bot_name, saying.reply_to.as_deref()),
                    color: GREEN,
                    text: saying.text.clone(),
                    model: Some(saying.model.clone()),
                })
            };
            statuses.iter().filter_map(line).collect()
        };
        if self.lines.is_empty() && speaking.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.weak("Escribe un mensaje abajo para que los bots respondan");
            });
            return;
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for line in self.lines.iter().chain(&speaking) {
                    ui.horizontal_wrapped(|ui| {
                        ui.weak(&line.time);
                        ui.label(RichText::new(&line.author).color(line.color).strong());
                        ui.label(&line.text);
                        if let Some(model) = &line.model {
                            ui.weak(RichText::new(model).small());
                        }
                    });
                }
            });
    }

    fn mic_button(&self, ui: &mut egui::Ui) {
        let Some(mic) = &self.mic else {
            return;
        };
        let on = *mic.enabled.borrow();
        let state = mic.state.borrow().clone();
        let (text, color) = match &state {
            _ if !on => ("Micrófono apagado", Color32::GRAY),
            MicState::Off => ("Abriendo micrófono", AMBER),
            MicState::Listening => ("Escuchando", GREEN),
            MicState::Transcribing => ("Entendiendo", AMBER),
            MicState::Failed(_) => ("Micrófono no disponible", RED),
        };
        let help = match &state {
            MicState::Failed(reason) if on => reason.as_str(),
            _ if on => "Pulsa para apagar el micrófono",
            _ => "Pulsa para que los bots te escuchen",
        };
        let button =
            egui::Button::new(RichText::new(text).color(color)).min_size(egui::vec2(150.0, 0.0));
        if ui.add(button).on_hover_text(help).clicked() {
            mic.enabled.send_replace(!on);
        }
        ui.separator();
    }

    fn composer(&mut self, ui: &mut egui::Ui) {
        if let Some(error) = &self.error {
            ui.colored_label(RED, error);
        }
        for problem in &self.problems {
            ui.colored_label(AMBER, problem);
        }
        ui.horizontal(|ui| {
            self.mic_button(ui);
            ui.selectable_value(&mut self.as_streamer, true, "Streamer");
            ui.selectable_value(&mut self.as_streamer, false, "Chat");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Mensaje de prueba").clicked() {
                    self.send(chat("Ana", "¡Hola a todos! ¿Qué vamos a programar hoy?"));
                }
                let clicked = ui.button("Enviar").clicked();
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.input)
                        .hint_text("Escribe un mensaje")
                        .desired_width(f32::INFINITY),
                );
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if clicked || enter {
                    self.send_input();
                    edit.request_focus();
                }
            });
        });
    }
}

/// "Pedro a Aria": así se ve a quién contesta cada bot.
fn addressed(bot: &str, to: Option<&str>) -> String {
    match to {
        Some(to) => format!("{bot} a {to}"),
        None => bot.to_string(),
    }
}

fn chat(user: &str, content: &str) -> StreamEvent {
    StreamEvent::ChatMessage {
        user_name: user.to_string(),
        content: content.to_string(),
        timestamp: Utc::now(),
    }
}

impl eframe::App for Panel {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.read_bus();
        let margin = egui::Margin::symmetric(12, 10);
        let bar = egui::Frame::side_top_panel(&ctx.style()).inner_margin(margin);

        egui::TopBottomPanel::top("cabecera")
            .frame(bar)
            .show(ctx, |ui| self.header(ui));
        egui::TopBottomPanel::bottom("mensaje")
            .frame(bar)
            .show(ctx, |ui| self.composer(ui));
        egui::SidePanel::left("bots")
            .default_width(260.0)
            .width_range(220.0..=360.0)
            .show(ctx, |ui| self.bot_list(ui));
        egui::CentralPanel::default().show(ctx, |ui| {
            if self.show_connections {
                self.connections.show(ui);
            } else {
                self.conversation(ui);
            }
        });
    }
}
