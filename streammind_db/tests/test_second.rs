
use streammind_db::{models::{self, bot_memories::BotMemories}, pool, queries};
#[tokio::test]

async fn segundo() {

    //Conection
    let conex =  pool::create_pool().await.unwrap();
    
    //For the momento, I only use the fn ->

    let bot_memories = BotMemories{ id: uuid::Uuid::new_v4().to_string(),bot_id: Some(uuid::Uuid::new_v4().to_string()), session_id: Some("prueba6566_01_fd".to_string()), content: "Una_cosa_b311arbargga".to_string(), memory_type: models::bot_memories::MemoryType::StreamInfo, relevance_score: Some(0.0), memory_source: models::bot_memories::MemorySource::Bot, source_name: Some("Buenos_resultadogggs6556_v0".to_string()), created_at: Some(chrono::Utc::now().naive_utc())};
    
    queries::insert_memory(&conex, &bot_memories).await.unwrap();

    //Una memoria neutral del mismo bot no debe aparecer entre las de stream_info
    let neutral = BotMemories {
        id: uuid::Uuid::new_v4().to_string(),
        memory_type: models::bot_memories::MemoryType::Neutral,
        ..bot_memories.clone()
    };
    queries::insert_memory(&conex, &neutral).await.unwrap();

    let id_parseao = bot_memories.bot_id.clone().unwrap();
    let str_value = id_parseao.as_str();

    let query_info  = queries::get_stream_info_memories(&conex, str_value).await;

    assert_eq!(query_info.len(), 1);
    assert_eq!(bot_memories.id, query_info[0].id);
    
   
}

//      let fecha = NaiveDate::from_ymd_opt(2026, 4, 23).unwrap()
//         .and_hms_opt(22, 9, 5).unwrap();
//     assert_eq!(query_info, [models::bot_memories::BotMemories { id: "54bfbb1e-350b-4ab9-a5f2-69fc4a44512c".to_string(), bot_id: Some("2dcaa552-989e-42ec-b90c-4f52c5a122e1".to_string()), session_id: Some("dasd".to_string()), content: "Una_cosa_barbara".to_string(), memory_type: models::bot_memories::MemoryType::Neutral, relevance_score: Some(5.0), memory_source: models::bot_memories::MemorySource::Bot, source_name: Some("Buenos_resultados".to_string()), created_at: Some(fecha) }])





