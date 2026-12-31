use std::path::Path;

use streammind_config::{loader, models::bots::BotConfig, sync::sync_bots_to_db};
use streammind_db::{models::bots::Bot, pool};

fn buscar<'a>(bots: &'a [Bot], nombre: &str) -> &'a Bot {
    bots.iter().find(|b| b.name == nombre).unwrap()
}

// Una sola prueba en secuencia: sync_bots_to_db desactiva todo bot que no esté en la configuración
#[tokio::test]
async fn sincroniza_los_bots_con_la_base_de_datos() {
    let pool = pool::create_pool().await.unwrap();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("config").join("bots");

    // Nombres únicos para que la prueba se pueda repetir sobre la misma base
    let sufijo = sqlx::types::uuid::Uuid::new_v4().to_string();
    let mut configs: Vec<BotConfig> = loader::load_all_bot_configs(&dir).unwrap();
    for c in configs.iter_mut() {
        c.bot.name = format!("{}-{}", c.bot.name, sufijo);
    }
    let aria = format!("Aria-{sufijo}");
    let pedro = format!("Pedro-{sufijo}");
    configs.sort_by(|a, b| a.bot.name.cmp(&b.bot.name));

    // Bots nuevos: se insertan
    let nuevos = sync_bots_to_db(&pool, &configs).await.unwrap();
    assert_eq!(nuevos.len(), 2);
    let id_aria = buscar(&nuevos, &aria).id.clone();

    // Sin cambios: se devuelven igualmente, con el mismo id
    let iguales = sync_bots_to_db(&pool, &configs).await.unwrap();
    assert_eq!(iguales.len(), 2);
    assert_eq!(buscar(&iguales, &aria).id, id_aria);

    // Cambia solo el prompt
    configs[0].system_prompt.text = "Otro prompt".to_string();
    let bots = sync_bots_to_db(&pool, &configs).await.unwrap();
    assert_eq!(buscar(&bots, &aria).system_prompt, "Otro prompt");

    // Cambian un stat y el prompt a la vez
    configs[0].personality.sociability = 0.55;
    configs[0].system_prompt.text = "Tercer prompt".to_string();
    let bots = sync_bots_to_db(&pool, &configs).await.unwrap();
    assert_eq!(buscar(&bots, &aria).personality_stats.sociability, Some(0.55));
    assert_eq!(buscar(&bots, &aria).system_prompt, "Tercer prompt");

    // Se quita de la configuración: queda inactivo, no se borra
    let solo_pedro = vec![configs[1].clone()];
    let bots = sync_bots_to_db(&pool, &solo_pedro).await.unwrap();
    assert_eq!(bots.len(), 1);
    assert_eq!(bots[0].name, pedro);
    let guardada = streammind_db::queries::get_bot_by_id(&pool, &id_aria).await;
    assert_eq!(guardada.is_active, Some(false));

    // Vuelve a la configuración: se reactiva con el mismo id
    let bots = sync_bots_to_db(&pool, &configs).await.unwrap();
    assert_eq!(buscar(&bots, &aria).id, id_aria);
    assert_eq!(buscar(&bots, &aria).is_active, Some(true));
}
