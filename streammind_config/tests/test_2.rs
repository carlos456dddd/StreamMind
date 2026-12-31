use std::path::Path;

use streammind_config::loader;

#[test]
fn carga_todos_los_bots_del_directorio() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("config").join("bots");

    let mut nombres: Vec<String> = loader::load_all_bot_configs(&dir)
        .unwrap()
        .into_iter()
        .map(|b| b.bot.name)
        .collect();
    nombres.sort();

    assert_eq!(nombres, ["Aria", "Pedro"]);
}
