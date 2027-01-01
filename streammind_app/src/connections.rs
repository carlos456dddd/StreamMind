//! Sección «Conexiones»: claves, modelos y base de datos.

use std::{
    future::Future,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};

use eframe::egui::{self, Color32, RichText, TextEdit};
use streammind_config::models::model_con::ai::ClaudeWork;
use streammind_db::models::bots::Bot;

use crate::{
    hub::{Hub, check_mysql},
    panel::{AMBER, GREEN, RED},
    settings::Settings,
};

const CLAUDE_MODELS: [(&str, &str); 3] = [
    ("claude-haiku-5-5", "Haiku 5.5 (el más barato)"),
    ("claude-sonnet-5-6", "Sonnet 5.6 (20 veces más caro)"),
    ("claude-opus-5-6", "Opus 5.6 (40 veces más caro)"),
];
const FIELD: f32 = 340.0;

#[derive(Clone, Default)]
enum Check {
    #[default]
    None,
    Running,
    Done(Result<String, String>),
}

/// Resultado de una prueba que corre en segundo plano.
type Shared<T> = Arc<Mutex<T>>;

pub struct Connections {
    hub: Arc<Hub>,
    path: PathBuf,
    /// Modelos de Ollama que usan los bots por su cuenta
    bot_models: Vec<String>,
    first_bot: Option<Bot>,
    /// Lo que se ve en pantalla, guardado o no
    draft: Settings,
    saved: Settings,
    claude: Shared<Check>,
    ollama: Shared<Check>,
    mysql: Shared<Check>,
    local_models: Shared<Vec<String>>,
    opened: bool,
    show_secrets: bool,
    notice: Option<(Color32, String)>,
}

impl Connections {
    pub fn new(hub: Arc<Hub>, settings: Settings, path: PathBuf, bots: &[Bot]) -> Self {
        let mut bot_models: Vec<String> = bots.iter().map(|b| b.model_name.clone()).collect();
        bot_models.sort();
        bot_models.dedup();
        Self {
            hub,
            path,
            bot_models,
            first_bot: bots.first().cloned(),
            draft: settings.clone(),
            saved: settings,
            claude: Arc::default(),
            ollama: Arc::default(),
            mysql: Arc::default(),
            local_models: Arc::default(),
            opened: false,
            show_secrets: false,
            notice: None,
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        // La primera vez, para llenar la lista de modelos: es local y no gasta
        if !self.opened {
            self.opened = true;
            if self.draft.use_local {
                self.test_ollama(ui.ctx());
            }
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.heading("Conexiones");
                ui.weak("Las claves se guardan solo en tu PC, en el archivo .env del proyecto.");
                ui.add_space(8.0);
                self.claude_section(ui);
                self.ollama_section(ui);
                self.mysql_section(ui);
                self.footer(ui);
            });
    }

    fn claude_section(&mut self, ui: &mut egui::Ui) {
        let before = (
            self.draft.claude_key.clone(),
            self.draft.claude_model.clone(),
        );
        let mut enabled = self.draft.use_claude;
        let mut test = false;
        section(ui, "Claude", &mut enabled, &self.claude, |ui| {
            let d = &mut self.draft;
            row(ui, "Clave", |ui| {
                ui.add(
                    TextEdit::singleline(&mut d.claude_key)
                        .password(!self.show_secrets)
                        .hint_text("sk-ant-...")
                        .desired_width(FIELD),
                );
                ui.checkbox(&mut self.show_secrets, "Mostrar");
                ui.hyperlink_to(
                    "Crear una clave",
                    "https://platform.claude.com/settings/keys",
                );
            });
            row(ui, "Modelo", |ui| {
                let name = CLAUDE_MODELS.iter().find(|(id, _)| *id == d.claude_model);
                egui::ComboBox::from_id_salt("modelo de claude")
                    .width(FIELD)
                    .selected_text(name.map_or(d.claude_model.as_str(), |(_, name)| name))
                    .show_ui(ui, |ui| {
                        for (id, name) in CLAUDE_MODELS {
                            ui.selectable_value(&mut d.claude_model, id.to_string(), name);
                        }
                    });
            });
            row(ui, "Tope de gasto", |ui| {
                ui.add(
                    egui::DragValue::new(&mut d.max_usd)
                        .range(0.0..=50.0)
                        .speed(0.01)
                        .fixed_decimals(2)
                        .prefix("$"),
                );
                ui.weak("cada vez que abres la aplicación");
            });
            row(ui, "Contesta", |ui| {
                for (work, text) in [
                    (ClaudeWork::Streamer, "A ti"),
                    (ClaudeWork::Mentions, "Si el chat nombra a un bot"),
                    (ClaudeWork::Chat, "Resto del chat"),
                    (ClaudeWork::Bots, "Entre bots"),
                ] {
                    let mut on = d.claude_for.contains(&work);
                    if ui.checkbox(&mut on, text).changed() {
                        d.claude_for.retain(|w| *w != work);
                        if on {
                            d.claude_for.push(work);
                        }
                    }
                }
            });
            row(ui, "", |ui| {
                ui.weak("De lo demás se encarga Ollama. Si uno falla, lo cubre el otro.");
            });
            row(ui, "", |ui| test = ui.button("Probar Claude").clicked());
        });
        self.draft.use_claude = enabled;
        if before
            != (
                self.draft.claude_key.clone(),
                self.draft.claude_model.clone(),
            )
        {
            self.claude = Arc::default();
        }
        if test {
            self.test_claude(ui.ctx());
        }
    }

    fn ollama_section(&mut self, ui: &mut egui::Ui) {
        let before = (
            self.draft.ollama_host.clone(),
            self.draft.local_model.clone(),
        );
        let models = lock(&self.local_models).clone();
        let mut enabled = self.draft.use_local;
        let mut test = false;
        section(
            ui,
            "Ollama (en tu PC, gratis)",
            &mut enabled,
            &self.ollama,
            |ui| {
                let d = &mut self.draft;
                row(ui, "Dirección", |ui| {
                    ui.add(TextEdit::singleline(&mut d.ollama_host).desired_width(FIELD));
                    ui.hyperlink_to("Descargar Ollama", "https://ollama.com/download");
                });
                row(ui, "Modelo", |ui| {
                    let own = format!("El de cada bot ({})", self.bot_models.join(", "));
                    let selected = if d.local_model.is_empty() {
                        own.clone()
                    } else {
                        d.local_model.clone()
                    };
                    egui::ComboBox::from_id_salt("modelo de ollama")
                        .width(FIELD)
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut d.local_model, String::new(), own);
                            for model in &models {
                                ui.selectable_value(&mut d.local_model, model.clone(), model);
                            }
                        });
                });
                row(ui, "", |ui| test = ui.button("Probar Ollama").clicked());
            },
        );
        self.draft.use_local = enabled;
        if before
            != (
                self.draft.ollama_host.clone(),
                self.draft.local_model.clone(),
            )
        {
            self.ollama = Arc::default();
        }
        if test {
            self.test_ollama(ui.ctx());
        }
    }

    fn mysql_section(&mut self, ui: &mut egui::Ui) {
        let before = self.draft.mysql.clone();
        let mut enabled = self.draft.mysql.enabled;
        let mut test = false;
        section(
            ui,
            "MySQL (recuerdos entre streams)",
            &mut enabled,
            &self.mysql,
            |ui| {
                let m = &mut self.draft.mysql;
                row(ui, "Servidor", |ui| {
                    ui.add(TextEdit::singleline(&mut m.host).desired_width(FIELD - 110.0));
                    ui.label("Puerto");
                    ui.add(egui::DragValue::new(&mut m.port).range(1..=65535));
                });
                row(ui, "Usuario", |ui| {
                    ui.add(TextEdit::singleline(&mut m.user).desired_width(FIELD));
                });
                row(ui, "Contraseña", |ui| {
                    ui.add(
                        TextEdit::singleline(&mut m.password)
                            .password(!self.show_secrets)
                            .hint_text("vacía si no tiene")
                            .desired_width(FIELD),
                    );
                });
                row(ui, "Base de datos", |ui| {
                    ui.add(TextEdit::singleline(&mut m.database).desired_width(FIELD));
                });
                row(ui, "", |ui| test = ui.button("Probar MySQL").clicked());
            },
        );
        self.draft.mysql.enabled = enabled;
        if before != self.draft.mysql {
            self.mysql = Arc::default();
        }
        if test {
            self.test_mysql(ui.ctx());
        }
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let changed = self.draft != self.saved || self.hub.is_demo();
            let button = egui::Button::new(RichText::new("Guardar y conectar").strong());
            if ui.add_enabled(changed, button).clicked() {
                self.save(ui.ctx());
            }
            if self.draft != self.saved {
                ui.colored_label(AMBER, "Hay cambios sin guardar");
            } else if let Some((color, text)) = &self.notice {
                ui.colored_label(*color, text);
            }
        });
        ui.add_space(8.0);
    }

    fn save(&mut self, ctx: &egui::Context) {
        let result = self
            .draft
            .clean()
            .and_then(|()| self.hub.apply(&self.draft))
            .and_then(|()| self.draft.save(&self.hub.config, &self.path));
        if let Err(e) = result {
            self.notice = Some((RED, format!("{e:#}")));
            // Sin esto, el aviso de cambios sin guardar taparía el error
            self.saved = self.draft.clone();
            return;
        }
        self.notice = Some(if !self.hub.is_connected() {
            (
                AMBER,
                "Guardado, pero no hay ningún modelo conectado".into(),
            )
        } else if self.saved.mysql != self.draft.mysql {
            (
                AMBER,
                "Guardado. Cierra y abre la aplicación para usar los cambios de MySQL".into(),
            )
        } else {
            (GREEN, "Guardado. Ya se está usando".into())
        });
        self.saved = self.draft.clone();
        self.hub.load_local(&self.draft, self.first_bot.as_ref());
        if self.draft.use_claude {
            self.test_claude(ctx);
        }
        if self.draft.use_local {
            self.test_ollama(ctx);
        }
        if self.draft.mysql.enabled {
            self.test_mysql(ctx);
        }
    }

    /// Lo escrito hasta ahora, o el error si no se puede usar.
    fn cleaned(&self) -> Result<Settings, anyhow::Error> {
        let mut settings = self.draft.clone();
        settings.clean()?;
        Ok(settings)
    }

    fn test_claude(&mut self, ctx: &egui::Context) {
        let (hub, settings) = (self.hub.clone(), self.cleaned());
        self.claude = run(ctx, async move { hub.check_claude(&settings?).await });
    }

    fn test_ollama(&mut self, ctx: &egui::Context) {
        let (hub, settings) = (self.hub.clone(), self.cleaned());
        let (needed, list) = (self.bot_models.clone(), self.local_models.clone());
        self.ollama = run(ctx, async move {
            let (models, result) = hub.check_ollama(&settings?, &needed).await?;
            *lock(&list) = models;
            result
        });
    }

    fn test_mysql(&mut self, ctx: &egui::Context) {
        let settings = self.cleaned();
        self.mysql = run(ctx, async move { check_mysql(&settings?.mysql).await });
    }
}

fn lock<T>(shared: &Shared<T>) -> std::sync::MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn run(
    ctx: &egui::Context,
    test: impl Future<Output = Result<String, anyhow::Error>> + Send + 'static,
) -> Shared<Check> {
    let check = Arc::new(Mutex::new(Check::Running));
    let (shared, ctx) = (check.clone(), ctx.clone());
    tokio::spawn(async move {
        let result = test.await.map_err(|e| {
            let text = format!("{e:#}");
            let mut chars = text.chars();
            let first = chars.next().map(|c| c.to_uppercase().to_string());
            first.unwrap_or_default() + chars.as_str()
        });
        *lock(&shared) = Check::Done(result);
        ctx.request_repaint();
    });
    check
}

fn section(
    ui: &mut egui::Ui,
    title: &str,
    enabled: &mut bool,
    check: &Shared<Check>,
    content: impl FnOnce(&mut egui::Ui),
) {
    egui::Frame::group(ui.style())
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.checkbox(enabled, RichText::new(title).strong().size(16.0));
            if !*enabled {
                return;
            }
            ui.add_space(4.0);
            content(ui);
            let (color, text) = match lock(check).clone() {
                Check::None => return,
                Check::Running => (AMBER, "Probando...".to_string()),
                Check::Done(Ok(text)) => (GREEN, text),
                Check::Done(Err(text)) => (RED, text),
            };
            row(ui, "", |ui| {
                ui.colored_label(color, text);
            });
        });
    ui.add_space(8.0);
}

fn row(ui: &mut egui::Ui, label: &str, content: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal_wrapped(|ui| {
        let size = egui::vec2(110.0, ui.spacing().interact_size.y);
        ui.allocate_ui_with_layout(
            size,
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_min_width(size.x);
                ui.label(label);
            },
        );
        content(ui);
    });
}
