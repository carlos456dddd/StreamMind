//! Necesita MySQL y DATABASE_URL, como las pruebas de streammind_db.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use streammind_core::{
    EngineConfig,
    bot::responder::{Reply, ReplyRequest, Responder, ResponseFuture},
    manager::bot_manager::BotManager,
    memory::MemoryStore,
};
use streammind_db::{
    models::bots::{Bot, PersonalityStats},
    pool::create_pool,
};
use streammind_events::StreamEvent;

/// Contesta siempre lo mismo y guarda los recuerdos que recibió.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<Vec<String>>>>);

impl Responder for Recorder {
    fn respond(&self, request: ReplyRequest) -> ResponseFuture {
        let memories = request.memories.into_iter().map(|m| m.content).collect();
        self.0.lock().unwrap().push(memories);
        Box::pin(async {
            Ok(Reply {
                text: "anotado".to_string(),
                model: "prueba".to_string(),
            })
        })
    }
}

fn bot(name: &str) -> Bot {
    Bot {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.to_string(),
        voice_id: None,
        model_name: "prueba".to_string(),
        system_prompt: "prueba".to_string(),
        personality_stats: PersonalityStats {
            openness: Some(0.5),
            sociability: Some(0.0),
            retention: Some(1.0),
            agreeableness: Some(0.5),
            volatility: Some(0.5),
            loyalty: Some(0.0),
        },
        max_ctx_tokens: Some(4096),
        is_active: Some(true),
        created_at: None,
    }
}

/// Un stream entero: dice los mensajes, cierra la aplicación y devuelve los
/// recuerdos que recibió cada respuesta.
async fn stream(bots: &[Bot], messages: Vec<StreamEvent>) -> (String, Vec<Vec<String>>) {
    let pool = create_pool().await.unwrap();
    let store = Arc::new(MemoryStore::open(pool, "prueba").await.unwrap());
    let recorder = Recorder::default();
    let config = EngineConfig {
        bot_cooldown: Duration::ZERO,
        speaking_time: Duration::from_millis(10),
        ..Default::default()
    };
    let m = BotManager::new(config, Arc::new(recorder.clone())).with_memory(store.clone());
    for bot in bots {
        m.spawn_bot(bot.clone()).unwrap();
    }
    for message in messages {
        m.broadcast_event(message).await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    m.shutdown().await;
    store.finish().await.unwrap();
    let seen = recorder.0.lock().unwrap().clone();
    (store.session_id().to_string(), seen)
}

fn voice(content: &str) -> StreamEvent {
    StreamEvent::StreamerVoice {
        content: content.to_string(),
        timestamp: chrono::Utc::now(),
    }
}

fn chat(content: &str) -> StreamEvent {
    StreamEvent::ChatMessage {
        user_name: "ana".to_string(),
        content: content.to_string(),
        timestamp: chrono::Utc::now(),
    }
}

#[tokio::test]
async fn recuerda_de_un_stream_a_otro() {
    let bots = [bot("Aria"), bot("Pedro")];
    let (session, seen) = stream(
        &bots,
        vec![
            chat("Aria, soy de Cusco"),
            voice("mañana vamos a programar un juego"),
            chat("esto no lo contesta nadie"),
        ],
    )
    .await;
    assert_eq!(seen, [Vec::<String>::new()]);

    // Aria recuerda lo que contestó y lo que oyó al streamer; Pedro, solo lo que oyó
    let (_, seen) = stream(
        &bots,
        vec![chat("Aria, ¿de dónde soy?"), chat("Pedro, ¿qué hacemos?")],
    )
    .await;
    assert_eq!(seen.len(), 2);
    let heard = "mañana vamos a programar un juego".to_string();
    assert_eq!(seen[0].len(), 2, "{seen:?}");
    assert!(seen[0].contains(&"Aria, soy de Cusco | Respondí: anotado".to_string()));
    assert!(seen[0].contains(&heard));
    assert_eq!(seen[1], [heard]);

    let pool = create_pool().await.unwrap();
    let ended: Option<chrono::NaiveDateTime> =
        sqlx::query_scalar("SELECT ended_at FROM stream_sessions WHERE id = ?")
            .bind(&session)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(ended.is_some());
    let interactions: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM interactions WHERE session_id = ?")
            .bind(&session)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(interactions, 1);
}
