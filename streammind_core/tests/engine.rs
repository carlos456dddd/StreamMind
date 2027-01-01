use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use streammind_core::{
    EngineConfig,
    bot::{
        responder::{PlaceholderResponder, Reply, ReplyRequest, Responder, ResponseFuture},
        speaker::{Speaker, SpeechFuture},
    },
    manager::bot_manager::BotManager,
};
use streammind_db::models::bots::{Bot, PersonalityStats};
use streammind_events::{BotState, BotStatus, StreamEvent};
use tokio::time::sleep;

fn stats(sociability: f32) -> PersonalityStats {
    PersonalityStats {
        openness: Some(0.5),
        sociability: Some(sociability),
        retention: Some(0.5),
        agreeableness: Some(0.5),
        volatility: Some(0.5),
        loyalty: Some(0.5),
    }
}

fn bot(id: usize, sociability: f32) -> Bot {
    Bot {
        id: format!("id-{id}"),
        name: format!("Bot-{id}"),
        voice_id: None,
        model_name: "prueba".to_string(),
        system_prompt: "prueba".to_string(),
        personality_stats: stats(sociability),
        max_ctx_tokens: Some(4096),
        is_active: Some(true),
        created_at: None,
    }
}

fn chat(content: &str) -> StreamEvent {
    StreamEvent::ChatMessage {
        user_name: "ana".to_string(),
        content: content.to_string(),
        timestamp: chrono::Utc::now(),
    }
}

fn manager(config: EngineConfig, bots: usize, sociability: f32) -> BotManager {
    let responder = PlaceholderResponder {
        delay: Duration::from_millis(100),
    };
    let manager = BotManager::new(config, Arc::new(responder));
    for i in 0..bots {
        manager.spawn_bot(bot(i, sociability)).unwrap();
    }
    manager
}

fn total(statuses: &[BotStatus], f: impl Fn(&BotStatus) -> u64) -> u64 {
    statuses.iter().map(f).sum()
}

#[tokio::test(start_paused = true)]
async fn el_bot_pasa_por_todos_sus_estados() {
    let m = manager(EngineConfig::default(), 1, 1.0);
    assert_eq!(m.get_all_statuses().await[0].state, BotState::Idle);

    m.broadcast_event(chat("hola")).await.unwrap();
    sleep(Duration::from_millis(50)).await;
    assert_eq!(m.get_all_statuses().await[0].state, BotState::Thinking);
    sleep(Duration::from_millis(100)).await;
    assert_eq!(m.get_all_statuses().await[0].state, BotState::Speaking);
    sleep(Duration::from_millis(400)).await;

    let s = &m.get_all_statuses().await[0];
    assert_eq!(s.state, BotState::Idle);
    assert_eq!(
        (
            s.messages_received,
            s.messages_accepted,
            s.responses_generated
        ),
        (1, 1, 1)
    );
    m.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn un_evento_llega_a_los_diez_bots() {
    let m = manager(EngineConfig::default(), 10, 0.0);
    m.broadcast_event(chat("hola")).await.unwrap();
    sleep(Duration::from_millis(10)).await;

    let statuses = m.get_all_statuses().await;
    assert_eq!(statuses.len(), 10);
    assert!(
        statuses
            .iter()
            .all(|s| s.messages_received == 1 && s.messages_rejected == 1)
    );

    // El límite de bots y los repetidos se rechazan
    assert!(m.spawn_bot(bot(10, 0.0)).is_err());
    m.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn los_bots_conversan_hasta_el_limite_y_nadie_se_contesta_a_si_mismo() {
    let config = EngineConfig {
        bot_cooldown: Duration::ZERO,
        ..Default::default()
    };
    let m = manager(config, 3, 1.0);
    let mut bus = m.subscribe();
    m.broadcast_event(chat("hola")).await.unwrap();
    sleep(Duration::from_secs(60)).await;

    // 1 respuesta a la persona + 3 entre bots
    assert_eq!(
        total(&m.get_all_statuses().await, |s| s.responses_generated),
        4
    );

    let mut authors = vec![];
    while let Ok(event) = bus.try_recv() {
        if let StreamEvent::BotMessage { bot_id, .. } = event {
            authors.push(bot_id);
        }
    }
    assert_eq!(authors.len(), 4);
    assert!(authors.windows(2).all(|w| w[0] != w[1]));

    // Cuando vuelve a hablar una persona, se retoma la conversación
    m.broadcast_event(chat("¿seguís?")).await.unwrap();
    sleep(Duration::from_secs(60)).await;
    assert_eq!(
        total(&m.get_all_statuses().await, |s| s.responses_generated),
        8
    );
    m.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn los_mensajes_entre_bots_se_pueden_desactivar() {
    let config = EngineConfig {
        broadcast_bot_messages: false,
        ..Default::default()
    };
    let m = manager(config, 3, 1.0);
    m.broadcast_event(chat("hola")).await.unwrap();
    sleep(Duration::from_secs(60)).await;
    assert_eq!(
        total(&m.get_all_statuses().await, |s| s.responses_generated),
        1
    );
    m.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn la_personalidad_se_cambia_en_vivo() {
    let m = manager(EngineConfig::default(), 1, 0.0);
    m.update_stats("id-0", stats(1.0)).await.unwrap();
    m.broadcast_event(chat("hola")).await.unwrap();
    sleep(Duration::from_secs(1)).await;
    assert_eq!(m.get_all_statuses().await[0].responses_generated, 1);
    assert!(m.update_stats("no-existe", stats(1.0)).await.is_err());
    m.shutdown().await;
}

fn reply() -> Reply {
    Reply {
        text: "ok".to_string(),
        model: "prueba".to_string(),
    }
}

/// Cuenta cuántas respuestas se generan a la vez.
#[derive(Default)]
struct Counting {
    active: Arc<AtomicUsize>,
    max: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
}

impl Responder for Counting {
    fn respond(&self, _: ReplyRequest) -> ResponseFuture {
        let (active, max, total) = (self.active.clone(), self.max.clone(), self.total.clone());
        Box::pin(async move {
            max.fetch_max(active.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            sleep(Duration::from_millis(2)).await;
            active.fetch_sub(1, Ordering::SeqCst);
            total.fetch_add(1, Ordering::SeqCst);
            Ok(reply())
        })
    }
}

// Con varios hilos de verdad, para que los bots compitan por el turno
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn diez_bots_a_la_vez_nunca_responden_juntos() {
    let counting = Counting::default();
    let (max, answered) = (counting.max.clone(), counting.total.clone());
    let config = EngineConfig {
        bot_cooldown: Duration::ZERO,
        speaking_time: Duration::from_millis(1),
        ..Default::default()
    };
    let m = BotManager::new(config, Arc::new(counting));
    for i in 0..10 {
        m.spawn_bot(bot(i, 1.0)).unwrap();
    }
    for _ in 0..50 {
        m.broadcast_event(chat("hola")).await.unwrap();
        sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(m.get_all_statuses().await.len(), 10);
    m.shutdown().await;

    assert_eq!(max.load(Ordering::SeqCst), 1);
    assert!(answered.load(Ordering::SeqCst) > 10);
}

/// Falla de una forma distinta según el texto del mensaje.
struct Faulty;

impl Responder for Faulty {
    fn respond(&self, request: ReplyRequest) -> ResponseFuture {
        Box::pin(async move {
            match request.event {
                StreamEvent::ChatMessage { content, .. } if content == "panic" => {
                    panic!("fallo a propósito")
                }
                StreamEvent::ChatMessage { content, .. } if content == "colgado" => {
                    std::future::pending().await
                }
                _ => Ok(reply()),
            }
        })
    }
}

#[tokio::test(start_paused = true)]
async fn un_fallo_al_responder_no_tumba_al_bot_ni_retiene_el_turno() {
    let config = EngineConfig {
        bot_cooldown: Duration::ZERO,
        ..Default::default()
    };
    let m = BotManager::new(config, Arc::new(Faulty));
    m.spawn_bot(bot(0, 1.0)).unwrap();

    for content in ["panic", "colgado", "normal"] {
        m.broadcast_event(chat(content)).await.unwrap();
        sleep(Duration::from_secs(20)).await;
        let failed = m.get_all_statuses().await[0].last_error.is_some();
        assert_eq!(failed, content != "normal", "{content}");
    }

    let s = &m.get_all_statuses().await[0];
    assert_eq!((s.messages_accepted, s.responses_generated), (3, 1));
    assert_eq!(s.state, BotState::Idle);
    m.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn el_apagado_espera_a_todos_los_bots() {
    let m = BotManager::new(EngineConfig::default(), Arc::new(Faulty));
    for i in 0..10 {
        m.spawn_bot(bot(i, 1.0)).unwrap();
    }
    // Uno de los bots se queda generando para siempre
    m.broadcast_event(chat("colgado")).await.unwrap();
    sleep(Duration::from_millis(10)).await;

    tokio::time::timeout(Duration::from_secs(1), m.shutdown())
        .await
        .expect("el apagado se quedó colgado");
    assert!(m.get_all_statuses().await.is_empty());
    assert!(m.broadcast_event(chat("tarde")).await.is_err());
    assert!(m.spawn_bot(bot(0, 1.0)).is_err());
    m.shutdown().await;
}

/// Guarda lo que recibe cada respuesta.
#[derive(Default)]
struct Recording(Arc<Mutex<Vec<ReplyRequest>>>);

impl Responder for Recording {
    fn respond(&self, request: ReplyRequest) -> ResponseFuture {
        self.0.lock().unwrap().push(request);
        Box::pin(async { Ok(reply()) })
    }
}

#[tokio::test(start_paused = true)]
async fn si_nombran_a_un_bot_responde_ese_y_con_la_conversacion() {
    let recording = Recording::default();
    let requests = recording.0.clone();
    let m = BotManager::new(EngineConfig::default(), Arc::new(recording));
    // Nada sociables: solo contestan si les nombran
    for i in 0..3 {
        m.spawn_bot(bot(i, 0.0)).unwrap();
    }
    let info = StreamEvent::StreamInfo {
        key: "tema".to_string(),
        value: "Rust".to_string(),
    };
    for event in [info, chat("hola"), chat("¿Qué opinas, bot-1?")] {
        m.broadcast_event(event).await.unwrap();
    }
    sleep(Duration::from_secs(5)).await;
    m.shutdown().await;

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].bot.name, "Bot-1");
    assert!(requests[0].named);
    assert_eq!(requests[0].stream_info["tema"], "Rust");
    assert!(matches!(
        &requests[0].history[..],
        [StreamEvent::ChatMessage { content, .. }] if content == "hola"
    ));
}

#[tokio::test(start_paused = true)]
async fn un_bot_leal_acompana_al_streamer_aunque_sea_poco_sociable() {
    let m = manager(EngineConfig::default(), 0, 0.0);
    let mut loyal = bot(0, 0.0);
    loyal.personality_stats.loyalty = Some(1.0);
    m.spawn_bot(loyal).unwrap();

    m.broadcast_event(chat("hola")).await.unwrap();
    sleep(Duration::from_secs(5)).await;
    assert_eq!(m.get_all_statuses().await[0].responses_generated, 0);

    m.broadcast_event(StreamEvent::StreamerVoice {
        content: "hola".to_string(),
        timestamp: chrono::Utc::now(),
    })
    .await
    .unwrap();
    sleep(Duration::from_secs(5)).await;
    assert_eq!(m.get_all_statuses().await[0].responses_generated, 1);
    m.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn un_aviso_lo_dice_un_solo_bot_y_respeta_el_turno() {
    let m = manager(EngineConfig::default(), 2, 0.0);
    let mut bus = m.subscribe();
    assert!(m.announce("Aviso: prueba").await);
    // El primero tiene el turno hasta que termine de hablar
    assert!(!m.announce("Aviso: otro").await);
    sleep(Duration::from_secs(5)).await;

    let StreamEvent::BotMessage { content, .. } = bus.try_recv().unwrap() else {
        panic!("se esperaba un mensaje de un bot");
    };
    assert_eq!(content, "Aviso: prueba");
    assert!(bus.try_recv().is_err());
    m.shutdown().await;
}

/// Falla con el texto "mudo"; con lo demás tarda 5 segundos en hablar.
struct TestSpeaker;

impl Speaker for TestSpeaker {
    fn speak(&self, text: String, _voice: Option<String>) -> SpeechFuture {
        Box::pin(async move {
            if text == "mudo" {
                anyhow::bail!("no hay altavoz");
            }
            sleep(Duration::from_secs(5)).await;
            Ok(())
        })
    }
}

#[tokio::test(start_paused = true)]
async fn conserva_el_turno_mientras_habla_y_si_no_hay_voz_escribe() {
    let m = BotManager::new(EngineConfig::default(), Arc::new(Faulty))
        .with_speaker(Arc::new(TestSpeaker));
    m.spawn_bot(bot(0, 0.0)).unwrap();
    m.spawn_bot(bot(1, 0.0)).unwrap();
    let mut bus = m.subscribe();

    assert!(m.announce("hola").await);
    sleep(Duration::from_secs(4)).await;
    assert!(!m.announce("otro").await);
    assert!(bus.try_recv().is_err());
    let saying = m.get_all_statuses().await[0].saying.clone();
    assert_eq!(saying.unwrap().text, "hola");
    sleep(Duration::from_secs(2)).await;
    assert!(
        matches!(bus.try_recv(), Ok(StreamEvent::BotMessage { content, .. }) if content == "hola")
    );

    sleep(Duration::from_secs(5)).await;
    assert!(m.announce("mudo").await);
    sleep(Duration::from_millis(100)).await;
    assert!(
        matches!(bus.try_recv(), Ok(StreamEvent::BotMessage { content, .. }) if content == "mudo")
    );
    let error = m.get_all_statuses().await[0].last_error.clone().unwrap();
    assert!(error.contains("no hay altavoz"), "{error}");
    m.shutdown().await;
}
