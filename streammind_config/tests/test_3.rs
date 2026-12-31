use std::env;

use streammind_config::{loader::load_app_config, models::config::ErrorPath};

// Todo va en una sola prueba porque cambia variables de entorno del proceso
#[test]
fn carga_y_valida_la_configuracion_general() {
    let variables = [
        "DATABASE_URL",
        "HOST_OLLAMA",
        "API_KEY",
        "LIVE_CHAT_ID",
        "CHANNEL_ID",
    ];
    for v in variables {
        // SAFETY: es la única prueba de este binario, ningún otro hilo lee el entorno
        unsafe { env::set_var(v, "valor_de_prueba") };
    }

    let config = load_app_config().unwrap();
    assert_eq!(config.bot_manager.bots_config_dir, "./config/bots");

    // SAFETY: igual que arriba
    unsafe { env::remove_var("HOST_OLLAMA") };
    let errores = load_app_config().unwrap_err();
    assert_eq!(errores.len(), 1);
    assert!(matches!(errores[0].0, ErrorPath::Ollama));
}
