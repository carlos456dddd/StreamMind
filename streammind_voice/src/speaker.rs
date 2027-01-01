//! Hace hablar a los bots por el altavoz.

use std::{io::Cursor, sync::Arc, thread, time::Duration};

use anyhow::{Context, anyhow};
use rodio::{Decoder, DeviceSinkBuilder, Player};
use streammind_core::bot::speaker::{Speaker, SpeechFuture};
use tokio::sync::oneshot;

use crate::{Speaking, piper::Piper};

pub struct PiperSpeaker {
    piper: Arc<Piper>,
    default_voice: String,
    speaking: Speaking,
}

impl PiperSpeaker {
    pub fn new(piper: Piper, default_voice: String, speaking: Speaking) -> Self {
        Self {
            piper: Arc::new(piper),
            default_voice,
            speaking,
        }
    }
}

impl Speaker for PiperSpeaker {
    fn speak(&self, text: String, voice: Option<String>) -> SpeechFuture {
        let (piper, speaking) = (self.piper.clone(), self.speaking.clone());
        let voice = voice.unwrap_or_else(|| self.default_voice.clone());
        Box::pin(async move {
            let Some(wav) = piper.synthesize(&text, &voice).await? else {
                return Ok(());
            };
            let (done, wait) = oneshot::channel();
            // El altavoz se abre cada vez, así que se puede cambiar de auriculares
            thread::spawn(move || {
                let _guard = speaking.start();
                let result = play(wav, &done);
                let _ = done.send(result);
            });
            wait.await.context("se cortó el audio")?
        })
    }
}

fn play(wav: Vec<u8>, done: &oneshot::Sender<Result<(), anyhow::Error>>) -> anyhow::Result<()> {
    let mut output = DeviceSinkBuilder::open_default_sink()
        .map_err(|e| anyhow!("no se pudo abrir el altavoz: {e}"))?;
    output.log_on_drop(false);
    let player = Player::connect_new(output.mixer());
    player.append(Decoder::try_from(Cursor::new(wav)).context("audio de Piper no válido")?);
    // Si nadie espera ya, es que la aplicación se cierra o se agotó el tiempo
    while !player.empty() && !done.is_closed() {
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}
