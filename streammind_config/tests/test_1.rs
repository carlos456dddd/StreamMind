use streammind_config::models::bots::{
    BotConfig, BotMeta, Comprobations, PersonalityConfig, SystemPromptConfig,
};

fn cargar_cama() -> BotConfig {
    let ruta = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/cama.toml");
    let contenido = std::fs::read_to_string(ruta).expect("No se pudo leer el archivo");
    // En Windows git puede dejar el archivo con saltos \r\n
    toml::from_str(&contenido.replace("\r\n", "\n")).expect("Error al parsear el TOML")
}

#[test]
fn carga_todos_los_campos_del_toml() {
    let esperada = BotConfig {
        bot: BotMeta {
            name: "Aria".to_string(),
            model_name: "llama3.2:3b".to_string(),
            voice_id: "es_ES-sharvard-medium".to_string(),
            max_ctx_tokens: 4096,
        },
        personality: PersonalityConfig {
            openness: 0.00,
            sociability: 0.70,
            retention: 0.90,
            agreeableness: 0.60,
            volatility: 0.25,
            loyalty: 0.80,
        },
        system_prompt: SystemPromptConfig {
            text: "Eres Aria, una IA curiosa y entusiasta que sigue el stream de [STREAMER].\nTe encanta aprender cosas nuevas y compartir lo que sabes.\nHablas de forma amigable y directa, sin ser demasiado formal.\n".to_string(),
        },
    };

    assert_eq!(cargar_cama(), esperada);
}

#[test]
fn acepta_los_limites_del_rango() {
    let mut config = cargar_cama();
    config.personality.openness = 0.0;
    config.personality.loyalty = 1.0;
    config.bot.max_ctx_tokens = 32768;
    config.validate().unwrap();
}

#[test]
fn rechaza_valores_fuera_de_rango() {
    let mut config = cargar_cama();
    config.personality.loyalty = 1.1;
    config.bot.max_ctx_tokens = 100;

    let errores = config.validate().unwrap_err();
    assert_eq!(errores.len(), 2);
    assert!(errores[0].to_string().contains("personality.loyalty"));
    assert!(errores[1].to_string().contains("max_ctx_tokens"));
}
